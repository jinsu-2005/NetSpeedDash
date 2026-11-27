use crate::ipc::{build_cross_integrity_mutex_security, ping_bar_liveness};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ,
};
use windows::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, OpenMutexW, OpenProcessToken, SYNCHRONIZATION_SYNCHRONIZE,
};

pub const BAR_MUTEX_NAME: &str = "Local\\netspeeddash_bar_single_instance_v1";
pub const DASHBOARD_MUTEX_NAME: &str = "Local\\netspeeddash_dashboard_single_instance_v1";
pub const WIDGET_EXE_NAME: &str = "netspeeddash-widget.exe";
pub const DASHBOARD_EXE_NAME: &str = "netspeeddash.exe";

const RUN_REG_PATH: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const RUN_VALUE_NAME: &str = "NetSpeedDash";
const LEGACY_RUN_VALUE_NAMES: &[&str] = &["NetSpeedMonitor", "NetMasterNetPulse"];

/// Resolves the dedicated ultra-lean widget binary (`netspeeddash-widget.exe`) adjacent to `base_exe`,
/// falling back to `base_exe` only in standalone unit-test environments.
pub fn resolve_widget_exe_path_from(base_exe: &Path) -> PathBuf {
    if let Some(dir) = base_exe.parent() {
        let cand = dir.join(WIDGET_EXE_NAME);
        if cand.is_file() {
            return cand;
        }
    }
    base_exe.to_path_buf()
}

/// Resolves `netspeeddash-widget.exe` adjacent to `std::env::current_exe()`.
pub fn resolve_widget_exe_path() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .map(|p| resolve_widget_exe_path_from(&p))
}

/// Resolves `netspeeddash.exe` (Dashboard & Customization App) adjacent to `std::env::current_exe()`.
pub fn resolve_dashboard_exe_path() -> Option<PathBuf> {
    let cur = std::env::current_exe().ok()?;
    if let Some(dir) = cur.parent() {
        let cand = dir.join(DASHBOARD_EXE_NAME);
        if cand.is_file() {
            return Some(cand);
        }
    }
    Some(cur)
}

pub struct SingleInstanceGuard {
    handle: HANDLE,
    already_running: bool,
}

impl SingleInstanceGuard {
    pub fn acquire(name: &str) -> Result<Self, String> {
        let wide_name = HSTRING::from(name);
        let sec_guard = build_cross_integrity_mutex_security().ok();
        let sa_opt = sec_guard.as_ref().map(|s| s.as_ptr());
        // SAFETY: CreateMutexW returns an owned Win32 HANDLE with cross-integrity `GA` DACL
        // (including SYNCHRONIZE) so Medium-IL Dashboard always sees High-IL `--bar` via OpenMutexW.
        let handle = unsafe { CreateMutexW(sa_opt, false, &wide_name) }
            .map_err(|e| format!("CreateMutexW failed: {e}"))?;
        let already_running = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        Ok(Self {
            handle,
            already_running,
        })
    }

    pub fn is_already_running(&self) -> bool {
        self.already_running
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            // SAFETY: handle is owned exclusively by this guard.
            let _ = unsafe { CloseHandle(self.handle) };
        }
    }
}

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: HKEY was opened by RegOpenKeyExW.
            let _ = unsafe { RegCloseKey(self.0) };
        }
    }
}

/// Checks whether the named `--bar` single-instance mutex currently exists in this session.
pub fn is_bar_mutex_present() -> bool {
    let wide_name = HSTRING::from(BAR_MUTEX_NAME);
    if let Ok(handle) = unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, &wide_name) } {
        if !handle.is_invalid() {
            let _guard = HandleGuard(handle);
            return true;
        }
    }
    false
}

/// Verifies via cross-integrity Named Pipe ping (default ~300 ms) that `--bar` is alive and responsive.
pub fn is_bar_responsive(timeout_ms: u32) -> bool {
    ping_bar_liveness(timeout_ms)
}

/// Checks whether a live, responsive `--bar` widget process is active.
/// If the mutex exists but `--bar` fails a tight liveness ping (dead/hung zombie), returns `false`
/// so Dashboard `Launch Widget` and Start Menu relaunch can recover automatically.
pub fn is_bar_running() -> bool {
    if !is_bar_mutex_present() {
        return ping_bar_liveness(80);
    }
    ping_bar_liveness(280)
}

/// Checks instantaneously (via Mutex only, zero IPC wake) whether Dashboard UI is open.
pub fn is_dashboard_running() -> bool {
    let wide_name = HSTRING::from(DASHBOARD_MUTEX_NAME);
    if let Ok(handle) = unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, &wide_name) } {
        if !handle.is_invalid() {
            let _guard = HandleGuard(handle);
            return true;
        }
    }
    false
}

/// Returns true when the current process token holds Administrator elevation.
pub fn is_process_elevated() -> bool {
    let mut token = HANDLE::default();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
        return false;
    }
    let _guard = HandleGuard(token);
    let mut elev = TOKEN_ELEVATION::default();
    let mut ret_len = 0u32;
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elev as *mut TOKEN_ELEVATION as *mut c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
    };
    ok.is_ok() && elev.TokenIsElevated != 0
}

/// Strict startup invariant: ALWAYS launches ONLY `"<exe>" --bar`, NEVER `--dashboard`.
pub fn set_start_with_windows(enabled: bool, exe_path: &Path) -> Result<(), String> {
    let subkey = HSTRING::from(RUN_REG_PATH);
    let value_name = HSTRING::from(RUN_VALUE_NAME);
    let mut hkey = HKEY::default();

    let open_res = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_SET_VALUE,
            &mut hkey,
        )
    };
    if open_res.is_err() {
        return Err(format!("RegOpenKeyExW failed: {:?}", open_res));
    }
    let _guard = RegKeyGuard(hkey);

    // Clean up legacy Run values regardless so duplicate widgets never launch at logon
    for &legacy in LEGACY_RUN_VALUE_NAMES {
        let legacy_name = HSTRING::from(legacy);
        let _ = unsafe { RegDeleteValueW(hkey, PCWSTR(legacy_name.as_ptr())) };
    }

    if enabled {
        let widget_exe = resolve_widget_exe_path_from(exe_path);
        let cmd = format!("\"{}\" --bar", widget_exe.display());
        let mut wide: Vec<u16> = cmd.encode_utf16().collect();
        wide.push(0);
        let byte_slice =
            unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };
        let res = unsafe {
            RegSetValueExW(
                hkey,
                PCWSTR(value_name.as_ptr()),
                Some(0),
                REG_SZ,
                Some(byte_slice),
            )
        };
        if res.is_err() {
            return Err(format!("RegSetValueExW failed: {:?}", res));
        }
    } else {
        let _ = unsafe { RegDeleteValueW(hkey, PCWSTR(value_name.as_ptr())) };
    }
    Ok(())
}

pub fn is_start_with_windows_enabled() -> bool {
    let subkey = HSTRING::from(RUN_REG_PATH);
    let value_name = HSTRING::from(RUN_VALUE_NAME);
    let mut hkey = HKEY::default();

    let open_res = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_QUERY_VALUE,
            &mut hkey,
        )
    };
    if open_res.is_err() {
        return false;
    }
    let _guard = RegKeyGuard(hkey);

    let mut data_len: u32 = 0;
    let res = unsafe {
        RegQueryValueExW(
            hkey,
            PCWSTR(value_name.as_ptr()),
            None,
            None,
            None,
            Some(&mut data_len),
        )
    };
    res.is_ok() && data_len > 2
}
