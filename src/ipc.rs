use crate::config::AppConfig;
use serde::{Deserialize, Serialize};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_BROKEN_PIPE, ERROR_PIPE_CONNECTED, HANDLE, HLOCAL,
    INVALID_HANDLE_VALUE,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FlushFileBuffers, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL,
    FILE_GENERIC_WRITE, FILE_SHARE_NONE, OPEN_EXISTING, PIPE_ACCESS_INBOUND,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, WaitNamedPipeW, PIPE_READMODE_BYTE,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};

pub const BAR_PIPE_NAME: &str = r"\\.\pipe\netspeeddash_bar_ipc";
pub const DASHBOARD_PIPE_NAME: &str = r"\\.\pipe\netspeeddash_dashboard_ipc";

/// SDDL granting Authenticated Users Read/Write (`GRGW`) AND setting Medium Mandatory Integrity
/// Level (`ML;;NW;;;ME`) so a non-elevated Dashboard (Medium IL) can always communicate with an
/// elevated `--bar` (High IL) over Named Pipes without `ERROR_ACCESS_DENIED`.
const PIPE_CROSS_INTEGRITY_SDDL_FULL: &str = "D:(A;;GRGW;;;AU)S:(ML;;NW;;;ME)";
const PIPE_CROSS_INTEGRITY_SDDL_FALLBACK: &str = "D:(A;;GRGW;;;AU)";

/// SDDL granting Authenticated Users `GENERIC_ALL` (`GA`, which includes `SYNCHRONIZE` `0x00100000`)
/// AND Medium Mandatory Integrity Level (`ML;;NW;;;ME`) so Medium-IL `OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, ...)`
/// succeeds cleanly against an elevated High-IL `--bar` mutex (fixes the `GRGW` missing-SYNCHRONIZE loophole).
const MUTEX_CROSS_INTEGRITY_SDDL_FULL: &str = "D:(A;;GA;;;AU)S:(ML;;NW;;;ME)";
const MUTEX_CROSS_INTEGRITY_SDDL_FALLBACK: &str = "D:(A;;GA;;;AU)";

/// RAII wrapper around a Win32 `SECURITY_ATTRIBUTES` + heap-allocated `PSECURITY_DESCRIPTOR`
/// converted from SDDL and released via `LocalFree` in `Drop`.
pub struct CrossIntegritySecurity {
    sd: PSECURITY_DESCRIPTOR,
    sa: SECURITY_ATTRIBUTES,
}

impl CrossIntegritySecurity {
    pub fn as_ptr(&self) -> *const SECURITY_ATTRIBUTES {
        &self.sa as *const SECURITY_ATTRIBUTES
    }

    pub fn is_valid(&self) -> bool {
        !self.sd.0.is_null() && self.sa.nLength == std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32
    }
}

impl Drop for CrossIntegritySecurity {
    fn drop(&mut self) {
        if !self.sd.0.is_null() {
            // SAFETY: sd.0 was allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW
            // and must be freed via LocalFree.
            let _ = unsafe { LocalFree(Some(HLOCAL(self.sd.0))) };
            self.sd = PSECURITY_DESCRIPTOR(std::ptr::null_mut());
        }
    }
}

fn build_security_from_sddl_candidates(
    candidates: [&str; 2],
) -> Result<CrossIntegritySecurity, String> {
    for sddl in candidates {
        let wide = HSTRING::from(sddl);
        let mut sd = PSECURITY_DESCRIPTOR::default();
        let res = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(wide.as_ptr()),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
        };
        if res.is_ok() && !sd.0.is_null() {
            let sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd.0 as *mut c_void,
                bInheritHandle: false.into(),
            };
            return Ok(CrossIntegritySecurity { sd, sa });
        }
    }
    Err("ConvertStringSecurityDescriptorToSecurityDescriptorW failed".to_string())
}

pub fn build_cross_integrity_pipe_security() -> Result<CrossIntegritySecurity, String> {
    build_security_from_sddl_candidates([
        PIPE_CROSS_INTEGRITY_SDDL_FULL,
        PIPE_CROSS_INTEGRITY_SDDL_FALLBACK,
    ])
}

pub fn build_cross_integrity_mutex_security() -> Result<CrossIntegritySecurity, String> {
    build_security_from_sddl_candidates([
        MUTEX_CROSS_INTEGRITY_SDDL_FULL,
        MUTEX_CROSS_INTEGRITY_SDDL_FALLBACK,
    ])
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload")]
pub enum IpcMessage {
    ConfigUpdated(Box<AppConfig>),
    ReloadConfigFromDisk,
    StartEtw,
    StopEtw,
    #[serde(alias = "FocusDashboard")]
    ShowTab {
        tab: String,
    },
    Ping,
    WakeBar,
    FlushNow,
    SetLiveAppsWatch(bool),
    ShutdownBar,
}

struct PipeHandleGuard(HANDLE);

impl Drop for PipeHandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() && self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: Handle is owned exclusively by this guard.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

pub struct PipeServer {
    pipe_name: String,
    stop_flag: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl PipeServer {
    pub fn start<F>(pipe_name: &str, mut on_message: F) -> Self
    where
        F: FnMut(IpcMessage) + Send + 'static,
    {
        let name = pipe_name.to_string();
        let name_for_thread = name.clone();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);

        let join = thread::Builder::new()
            .name(format!("pipe-server-{}", name))
            .spawn(move || {
                let wide_name = HSTRING::from(name_for_thread.as_str());
                let sec_guard = build_cross_integrity_pipe_security().ok();
                while !stop_clone.load(Ordering::Acquire) {
                    let sa_opt = sec_guard.as_ref().map(|s| s.as_ptr());
                    // SAFETY: CreateNamedPipeW with bounded buffer sizes, inbound byte stream,
                    // and explicit cross-integrity DACL allowing Authenticated Users RW.
                    let pipe = unsafe {
                        CreateNamedPipeW(
                            PCWSTR(wide_name.as_ptr()),
                            PIPE_ACCESS_INBOUND,
                            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                            PIPE_UNLIMITED_INSTANCES,
                            0,
                            64 * 1024,
                            1000,
                            sa_opt,
                        )
                    };
                    if pipe.is_invalid() || pipe == INVALID_HANDLE_VALUE {
                        thread::sleep(std::time::Duration::from_millis(200));
                        continue;
                    }
                    let _pipe_guard = PipeHandleGuard(pipe);

                    let connected = unsafe { ConnectNamedPipe(pipe, None) };
                    let is_connected =
                        connected.is_ok() || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;

                    if !is_connected {
                        continue;
                    }

                    if stop_clone.load(Ordering::Acquire) {
                        let _ = unsafe { DisconnectNamedPipe(pipe) };
                        break;
                    }

                    let mut payload = Vec::with_capacity(4096);
                    let mut buf = [0u8; 4096];
                    loop {
                        let mut bytes_read: u32 = 0;
                        let ok = unsafe {
                            ReadFile(pipe, Some(&mut buf), Some(&mut bytes_read), None)
                        };
                        if ok.is_err() || bytes_read == 0 {
                            let err = unsafe { GetLastError() };
                            if err != ERROR_BROKEN_PIPE && bytes_read == 0 {
                                break;
                            }
                            break;
                        }
                        payload.extend_from_slice(&buf[..bytes_read as usize]);
                    }

                    let _ = unsafe { DisconnectNamedPipe(pipe) };

                    if !payload.is_empty() {
                        if let Ok(msg) = serde_json::from_slice::<IpcMessage>(&payload) {
                            if !stop_clone.load(Ordering::Acquire) {
                                on_message(msg);
                            }
                        }
                    }
                }
            })
            .ok();

        Self {
            pipe_name: name,
            stop_flag,
            handle: join,
        }
    }

    pub fn stop(&mut self) {
        if !self.stop_flag.swap(true, Ordering::AcqRel) {
            let _ = send_ipc_message_with_timeout(&self.pipe_name, &IpcMessage::Ping, 150);
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for PipeServer {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn send_ipc_message_with_timeout(
    pipe_name: &str,
    msg: &IpcMessage,
    timeout_ms: u32,
) -> Result<(), String> {
    let bytes = serde_json::to_vec(msg).map_err(|e| format!("Serialize IPC failed: {e}"))?;
    let wide = HSTRING::from(pipe_name);
    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(40) as u64);

    loop {
        let handle = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                FILE_GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
        };

        match handle {
            Ok(h) if !h.is_invalid() && h != INVALID_HANDLE_VALUE => {
                let _guard = PipeHandleGuard(h);
                let mut offset = 0;
                while offset < bytes.len() {
                    let mut written: u32 = 0;
                    unsafe {
                        WriteFile(h, Some(&bytes[offset..]), Some(&mut written), None)
                            .map_err(|e| format!("WriteFile pipe failed: {e}"))?;
                    }
                    if written == 0 {
                        return Err("Pipe WriteFile wrote 0 bytes".to_string());
                    }
                    offset += written as usize;
                }
                let _ = unsafe { FlushFileBuffers(h) };
                return Ok(());
            }
            _ => {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let rem_ms = deadline
                    .saturating_duration_since(now)
                    .as_millis()
                    .clamp(15, 90) as u32;
                let waited = unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), rem_ms) }.as_bool();
                if !waited {
                    thread::sleep(Duration::from_millis(20));
                }
            }
        }
    }

    Err(format!("Failed to connect to named pipe '{pipe_name}'"))
}

pub fn send_ipc_message(pipe_name: &str, msg: &IpcMessage) -> Result<(), String> {
    send_ipc_message_with_timeout(pipe_name, msg, 450)
}

/// Tight-timeout (~300 ms) cross-integrity liveness check against the `--bar` Named Pipe.
pub fn ping_bar_liveness(timeout_ms: u32) -> bool {
    send_ipc_message_with_timeout(BAR_PIPE_NAME, &IpcMessage::Ping, timeout_ms).is_ok()
}

/// Grants foreground activation rights and asks an already-running `--dashboard` instance to
/// focus immediately and navigate to `tab`.
pub fn send_show_tab_to_dashboard(tab: &str) -> Result<(), String> {
    // SAFETY: ASFW_ANY permits the receiving Dashboard process to bring itself to the foreground
    // even if the sender (--bar context menu or CLI launcher) currently holds foreground rights.
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    send_ipc_message(
        DASHBOARD_PIPE_NAME,
        &IpcMessage::ShowTab {
            tab: tab.to_string(),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn cross_integrity_dacl_helpers_create_valid_descriptors() {
        let pipe_sec =
            build_cross_integrity_pipe_security().expect("Pipe SDDL descriptor should build");
        assert!(pipe_sec.is_valid());
        assert!(!pipe_sec.as_ptr().is_null());

        let mutex_sec =
            build_cross_integrity_mutex_security().expect("Mutex SDDL descriptor should build");
        assert!(mutex_sec.is_valid());
        assert!(!mutex_sec.as_ptr().is_null());
    }

    #[test]
    fn named_pipe_roundtrip_including_show_tab_routes() {
        let pipe_name = format!(r"\\.\pipe\netspeed_ipc_test_{}", std::process::id());
        let (tx, rx) = mpsc::channel();
        let mut server = PipeServer::start(&pipe_name, move |msg| {
            let _ = tx.send(msg);
        });

        thread::sleep(Duration::from_millis(60));

        let mut cfg = AppConfig::default();
        cfg.decimal_precision = 2;
        cfg.active_theme_id = "deep-aurora".to_string();
        let sent = IpcMessage::ConfigUpdated(Box::new(cfg.clone()));

        send_ipc_message(&pipe_name, &sent).unwrap();
        let received = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(received, sent);

        for tab in ["overview", "usage", "speedtest", "taskbar"] {
            let msg = IpcMessage::ShowTab {
                tab: tab.to_string(),
            };
            send_ipc_message(&pipe_name, &msg).unwrap();
            let got = rx.recv_timeout(Duration::from_secs(2)).unwrap();
            assert_eq!(got, msg);
        }

        // Verify legacy FocusDashboard wire alias still deserializes cleanly
        let legacy_parsed: IpcMessage =
            serde_json::from_str(r#"{"type":"FocusDashboard","payload":{"tab":"usage"}}"#)
                .unwrap();
        assert_eq!(
            legacy_parsed,
            IpcMessage::ShowTab {
                tab: "usage".to_string()
            }
        );

        send_ipc_message(&pipe_name, &IpcMessage::Ping).unwrap();
        let ping_rx = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(ping_rx, IpcMessage::Ping);

        server.stop();
    }
}
