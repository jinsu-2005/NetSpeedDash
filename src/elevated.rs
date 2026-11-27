use crate::config::{log_debug, AppConfig};
use crate::ipc::{send_ipc_message_with_timeout, IpcMessage, BAR_PIPE_NAME};
#[cfg(not(feature = "msstore"))]
use crate::ipc::{send_ipc_message, DASHBOARD_PIPE_NAME};
use crate::network::etw_tracker::BarRuntimeStatus;
use crate::single_instance::{
    is_bar_mutex_present, is_bar_responsive, is_bar_running, resolve_widget_exe_path_from,
};
#[cfg(not(feature = "msstore"))]
use crate::single_instance::{is_process_elevated, resolve_widget_exe_path, set_start_with_windows};
#[cfg(not(feature = "msstore"))]
use chrono::Local;
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
#[cfg(not(feature = "msstore"))]
use std::os::windows::process::CommandExt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};
#[cfg(not(feature = "msstore"))]
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE};
#[cfg(not(feature = "msstore"))]
use windows::Win32::UI::Shell::ShellExecuteW;
#[cfg(not(feature = "msstore"))]
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

pub const ELEVATED_TASK_NAME: &str = "NetSpeedDashBar";
pub const LEGACY_ELEVATED_TASK_NAME: &str = "NetSpeedMonitorBar";
#[cfg(not(feature = "msstore"))]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Resolves the MSIX AppExecutionAlias path (`%LOCALAPPDATA%\Microsoft\WindowsApps\netspeeddash-widget.exe`)
/// declared via `uap5:AppExecutionAlias` in `AppxManifest.xml`.
pub fn resolve_msix_widget_alias_path_from(local_appdata: Option<&OsStr>) -> Option<PathBuf> {
    let base = local_appdata?;
    if base.is_empty() {
        return None;
    }
    Some(
        PathBuf::from(base)
            .join("Microsoft")
            .join("WindowsApps")
            .join(crate::single_instance::WIDGET_EXE_NAME),
    )
}

pub fn resolve_msix_widget_alias_path() -> Option<PathBuf> {
    resolve_msix_widget_alias_path_from(std::env::var_os("LOCALAPPDATA").as_deref())
}

struct ProcHandleGuard(HANDLE);
impl Drop for ProcHandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ElevatedTaskInfo {
    pub exists: bool,
    pub is_highest_available: bool,
    pub exe_matches_current: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElevatedServiceState {
    ActiveRunning,
    InstalledNeedsRestart,
    Standby,
    Disabled,
    StandardMode,
}

impl ElevatedServiceState {
    pub fn id(self) -> &'static str {
        match self {
            Self::ActiveRunning => "active",
            Self::InstalledNeedsRestart => "restart_required",
            Self::Standby => "standby",
            Self::Disabled => "off",
            Self::StandardMode => "standard",
        }
    }
}

pub fn resolve_elevated_service_state(
    bar_running: bool,
    bar_elevated: bool,
    etw_active: bool,
    per_app_enabled: bool,
    task_info: &ElevatedTaskInfo,
) -> ElevatedServiceState {
    if !per_app_enabled {
        return if task_info.exists {
            ElevatedServiceState::Standby
        } else {
            ElevatedServiceState::Disabled
        };
    }
    if bar_running && bar_elevated && etw_active {
        ElevatedServiceState::ActiveRunning
    } else if task_info.exists {
        ElevatedServiceState::InstalledNeedsRestart
    } else {
        ElevatedServiceState::StandardMode
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ElevatedSetupResult {
    pub success: bool,
    pub message: String,
    pub updated_at_ts: i64,
}

impl ElevatedSetupResult {
    pub fn file_path() -> PathBuf {
        AppConfig::data_dir().join("elevated_setup_status.json")
    }

    pub fn write(&self) {
        let path = Self::file_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
            if let Ok(bytes) = serde_json::to_vec(self) {
                if let Ok(mut f) = OpenOptions::new()
                    .create(true)
                    .write(true)
                    .truncate(true)
                    .open(&path)
                {
                    let _ = f.write_all(&bytes);
                }
            }
        }
    }

    pub fn read_latest() -> Option<Self> {
        let bytes = fs::read(Self::file_path()).ok()?;
        serde_json::from_slice(&bytes).ok()
    }
}

#[cfg(not(feature = "msstore"))]
fn decode_win32_cmd_output(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s).trim().to_string();
    }
    if bytes.len() >= 4 && bytes[1] == 0 && bytes[3] == 0 {
        let u16s: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s).trim().to_string();
    }
    String::from_utf8_lossy(bytes).trim().to_string()
}

#[cfg(not(feature = "msstore"))]
fn run_schtasks(args: &[&str]) -> Result<String, String> {
    let out = Command::new("schtasks.exe")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("Failed invoking schtasks.exe: {e}"))?;
    let stdout = decode_win32_cmd_output(&out.stdout);
    let stderr = decode_win32_cmd_output(&out.stderr);
    if out.status.success() {
        Ok(stdout)
    } else {
        Err(if !stderr.is_empty() {
            stderr
        } else if !stdout.is_empty() {
            stdout
        } else {
            format!("schtasks exited with status {}", out.status)
        })
    }
}

#[cfg(any(test, not(feature = "msstore")))]
fn extract_xml_tag_value(xml: &str, tag: &str) -> Option<String> {
    let lower = xml.to_ascii_lowercase();
    let open_pat = format!("<{}>", tag.to_ascii_lowercase());
    let close_pat = format!("</{}>", tag.to_ascii_lowercase());
    let start = lower.find(&open_pat)? + open_pat.len();
    let rel_end = lower[start..].find(&close_pat)?;
    Some(xml[start..start + rel_end].trim().to_string())
}

#[cfg(any(test, not(feature = "msstore")))]
pub fn parse_schtasks_xml(xml: &str, current_exe: &Path) -> ElevatedTaskInfo {
    let is_highest_available = extract_xml_tag_value(xml, "RunLevel")
        .is_some_and(|v| v.to_ascii_lowercase().contains("highestavailable"));

    let normalize_path = |s: &str| -> String {
        s.trim()
            .trim_matches('"')
            .replace('/', "\\")
            .to_ascii_lowercase()
    };
    let expected = normalize_path(&current_exe.to_string_lossy());
    let exe_matches_current = extract_xml_tag_value(xml, "Command").is_some_and(|cmd| {
        let clean = normalize_path(&cmd);
        !clean.is_empty() && clean == expected
    });

    ElevatedTaskInfo {
        exists: true,
        is_highest_available,
        exe_matches_current,
    }
}

/// Queries and parses `/Query /TN NetSpeedDashBar /XML` to verify HighestAvailable & widget exe path.
/// Always disabled in `--features msstore` builds (Store certification forbids schtasks/UAC tasks).
pub fn query_elevated_task_info() -> ElevatedTaskInfo {
    #[cfg(feature = "msstore")]
    {
        ElevatedTaskInfo::default()
    }
    #[cfg(not(feature = "msstore"))]
    {
        let Ok(xml) = run_schtasks(&["/Query", "/TN", ELEVATED_TASK_NAME, "/XML"]) else {
            return ElevatedTaskInfo::default();
        };
        let Some(widget_exe) = resolve_widget_exe_path() else {
            return ElevatedTaskInfo {
                exists: true,
                ..Default::default()
            };
        };
        parse_schtasks_xml(&xml, &widget_exe)
    }
}

/// Checks whether the `NetSpeedDashBar` elevated scheduled task exists.
pub fn is_elevated_task_registered() -> bool {
    #[cfg(feature = "msstore")]
    {
        false
    }
    #[cfg(not(feature = "msstore"))]
    {
        run_schtasks(&["/Query", "/TN", ELEVATED_TASK_NAME]).is_ok()
    }
}

#[cfg(any(test, not(feature = "msstore")))]
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Builds a Task Scheduler v1.2 XML definition that runs on AC AND battery without
/// 72-hour termination or `IgnoreNew` launch suppression.
#[cfg(any(test, not(feature = "msstore")))]
pub fn build_elevated_task_xml(exe_path: &Path) -> String {
    let exe_esc = xml_escape(&exe_path.display().to_string());
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>NetSpeedDash Elevated Taskbar &amp; Per-App Service</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe_esc}</Command>
      <Arguments>--bar</Arguments>
    </Exec>
  </Actions>
</Task>"#
    )
}

#[cfg(not(feature = "msstore"))]
fn create_task_from_xml(task_name: &str, exe_path: &Path) -> Result<(), String> {
    let xml = build_elevated_task_xml(exe_path);
    let tmp_path = std::env::temp_dir().join(format!(
        "netspeed_task_{}_{}.xml",
        std::process::id(),
        Local::now().timestamp_millis()
    ));
    // Encode UTF-16LE with BOM so schtasks /XML parses cleanly on every Windows locale
    let mut bytes = Vec::with_capacity(2 + xml.len() * 2);
    bytes.extend_from_slice(&[0xFF, 0xFE]);
    for u in xml.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    fs::write(&tmp_path, &bytes).map_err(|e| format!("Failed writing task XML: {e}"))?;
    let tmp_str = tmp_path.to_string_lossy().to_string();
    let res = run_schtasks(&["/Create", "/TN", task_name, "/XML", &tmp_str, "/F"]);
    let _ = fs::remove_file(&tmp_path);
    res.map(|_| ())
}

/// Cleans up a dead/hung/stale `--bar` process holding the single-instance mutex so a fresh
/// widget can always launch without requiring a reboot.
pub fn cleanup_stale_bar_processes() -> bool {
    let recorded_pid = BarRuntimeStatus::read_latest().map(|s| s.bar_pid).unwrap_or(0);
    let _ = send_ipc_message_with_timeout(BAR_PIPE_NAME, &IpcMessage::ShutdownBar, 300);

    let deadline = Instant::now() + Duration::from_millis(1200);
    while Instant::now() < deadline {
        if !is_bar_mutex_present() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(45));
    }

    // Best-effort end any elevated scheduled task instance (handles hung task scheduler state)
    #[cfg(not(feature = "msstore"))]
    {
        let _ = run_schtasks(&["/End", "/TN", ELEVATED_TASK_NAME]);
        std::thread::sleep(Duration::from_millis(120));
    }

    if is_bar_mutex_present() && recorded_pid != 0 && recorded_pid != std::process::id() {
        if let Ok(h) = unsafe { OpenProcess(PROCESS_TERMINATE, false, recorded_pid) } {
            let _guard = ProcHandleGuard(h);
            let _ = unsafe { TerminateProcess(h, 0) };
        }
        let kill_deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < kill_deadline && is_bar_mutex_present() {
            std::thread::sleep(Duration::from_millis(40));
        }
    }

    let released = !is_bar_mutex_present();
    if !released {
        log_debug("cleanup_stale_bar_processes: mutex still present after shutdown/terminate");
    }
    released
}

/// Stops any running `--bar` instance reliably: sends `ShutdownBar` over cross-integrity IPC,
/// waits for clean watchdog-protected exit, then falls back to `schtasks /End` and `TerminateProcess`.
pub fn stop_bar_widget_reliably() -> bool {
    cleanup_stale_bar_processes() || !is_bar_running()
}

/// Launches `--bar` smartly:
/// 1. Recovers automatically if an unresponsive zombie process holds the mutex.
/// 2. Wakes an already-live responsive bar cleanly.
/// 3. Uses `schtasks /Run` ONLY when the elevated task matches the current exe & Per-App is enabled,
///    falling back to direct `<exe> --bar` spawn if Task Scheduler fails to start a responsive bar.
pub fn launch_bar_widget_smart(exe_path: &Path) -> Result<bool, String> {
    if is_bar_mutex_present() {
        if is_bar_responsive(300) {
            let _ = send_ipc_message_with_timeout(BAR_PIPE_NAME, &IpcMessage::WakeBar, 300);
            return Ok(false);
        }
        log_debug("launch_bar_widget_smart: stale unresponsive bar detected; recovering");
        let _ = cleanup_stale_bar_processes();
    }

    #[cfg(feature = "msstore")]
    {
        let widget_exe = resolve_msix_widget_alias_path()
            .filter(|p| p.is_file())
            .unwrap_or_else(|| resolve_widget_exe_path_from(exe_path));
        Command::new(&widget_exe)
            .arg("--bar")
            .spawn()
            .map_err(|e| format!("Failed launching Store widget ({}): {e}", widget_exe.display()))?;
        return Ok(false);
    }

    #[cfg(not(feature = "msstore"))]
    {
        let cfg = AppConfig::load_or_default();
        let info = query_elevated_task_info();
        if cfg.enable_per_app_tracker
            && info.exists
            && info.exe_matches_current
            && info.is_highest_available
        {
            let _ = run_schtasks(&["/End", "/TN", ELEVATED_TASK_NAME]);
            std::thread::sleep(Duration::from_millis(80));
            if run_schtasks(&["/Run", "/TN", ELEVATED_TASK_NAME]).is_ok() {
                let wait_deadline = Instant::now() + Duration::from_millis(1400);
                while Instant::now() < wait_deadline {
                    if is_bar_responsive(250) {
                        return Ok(true);
                    }
                    std::thread::sleep(Duration::from_millis(120));
                }
                log_debug("launch_bar_widget_smart: elevated task did not become responsive in 1.4s; falling back to direct spawn");
            }
        }

        let widget_exe = resolve_widget_exe_path_from(exe_path);
        Command::new(&widget_exe)
            .arg("--bar")
            .spawn()
            .map_err(|e| format!("Failed launching widget ({}): {e}", widget_exe.display()))?;
        Ok(false)
    }
}

#[cfg(not(feature = "msstore"))]
fn wait_for_elevated_etw_health(since_ts: i64, timeout: Duration) -> Result<(bool, bool, String), String> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if is_bar_running() {
            if let Some(st) = BarRuntimeStatus::read_latest() {
                if st.updated_at_ts >= since_ts - 1 && st.is_elevated {
                    if st.etw_active {
                        return Ok((true, true, String::new()));
                    } else if !st.etw_error.is_empty() {
                        return Ok((true, false, st.etw_error));
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(180));
    }
    if let Some(st) = BarRuntimeStatus::read_latest() {
        Ok((is_bar_running() && st.is_elevated, st.etw_active, st.etw_error))
    } else {
        Err("Timed out waiting for elevated widget health confirmation".to_string())
    }
}

/// Restarts the already-registered `NetSpeedDashBar` scheduled task without a UAC prompt,
/// replacing any non-elevated bar and verifying High-IL + ETW health within 3.5 seconds.
pub fn run_restart_elevated_bar() -> Result<String, String> {
    #[cfg(feature = "msstore")]
    {
        Err("Scheduled elevation is disabled in Microsoft Store builds".to_string())
    }
    #[cfg(not(feature = "msstore"))]
    {
        let info = query_elevated_task_info();
        if !info.exists {
            return Err("Elevated scheduled task is not registered".to_string());
        }
        if !info.exe_matches_current || !info.is_highest_available {
            return Err("NEEDS_RE_REGISTER".to_string());
        }
        let mut cfg = AppConfig::load_or_default();
        cfg.enable_app_tracker = true;
        cfg.enable_per_app_tracker = true;
        let _ = cfg.save_atomic();

        let _ = stop_bar_widget_reliably();
        std::thread::sleep(Duration::from_millis(120));

        let started_ts = Local::now().timestamp();
        run_schtasks(&["/Run", "/TN", ELEVATED_TASK_NAME])?;

        let msg = match wait_for_elevated_etw_health(started_ts, Duration::from_millis(3500)) {
            Ok((true, true, _)) => "Active • Elevated Service Running".to_string(),
            Ok((true, false, err)) => {
                if err.is_empty() {
                    "Elevated widget started (initializing ETW)".to_string()
                } else {
                    format!("Elevated widget started, ETW notice: {err}")
                }
            }
            Ok((false, _, _)) => "Elevated task triggered; widget starting in background".to_string(),
            Err(e) => return Err(e),
        };

        let _ = send_ipc_message(DASHBOARD_PIPE_NAME, &IpcMessage::ReloadConfigFromDisk);
        Ok(msg)
    }
}

/// Prompts one-time UAC elevation (`runas`) to run `netspeeddash.exe --setup-elevated-task`.
pub fn trigger_setup_elevated_task_uac(exe_path: &Path) -> Result<(), String> {
    #[cfg(feature = "msstore")]
    {
        let _ = exe_path;
        Err("UAC elevation is disabled in Microsoft Store builds".to_string())
    }
    #[cfg(not(feature = "msstore"))]
    {
        let exe_w = HSTRING::from(exe_path.as_os_str());
        let ret = unsafe {
            ShellExecuteW(
                None,
                w!("runas"),
                PCWSTR(exe_w.as_ptr()),
                w!("--setup-elevated-task"),
                None,
                SW_HIDE,
            )
        };
        if (ret.0 as isize) <= 32 {
            return Err("UAC elevation was cancelled or denied".to_string());
        }
        Ok(())
    }
}

/// Prompts UAC elevation (`runas`) to run `netspeeddash.exe --remove-elevated-task`.
pub fn trigger_remove_elevated_task_uac(exe_path: &Path) -> Result<(), String> {
    #[cfg(feature = "msstore")]
    {
        let _ = exe_path;
        Err("UAC elevation is disabled in Microsoft Store builds".to_string())
    }
    #[cfg(not(feature = "msstore"))]
    {
        let exe_w = HSTRING::from(exe_path.as_os_str());
        let ret = unsafe {
            ShellExecuteW(
                None,
                w!("runas"),
                PCWSTR(exe_w.as_ptr()),
                w!("--remove-elevated-task"),
                None,
                SW_HIDE,
            )
        };
        if (ret.0 as isize) <= 32 {
            return Err("UAC elevation was cancelled or denied".to_string());
        }
        Ok(())
    }
}

/// Executes inside `netspeeddash.exe --setup-elevated-task` (running elevated via UAC):
/// 1. Registers `NetSpeedDashBar` with `/RL HIGHEST /SC ONLOGON /F` pointing to `netspeeddash-widget.exe`.
/// 2. Deletes duplicate non-elevated `HKCU\...\Run\NetSpeedDash` / legacy Run values.
/// 3. Persists `enable_app_tracker = true` & `enable_per_app_tracker = true`.
/// 4. Cleanly stops the running non-elevated `--bar`.
/// 5. Immediately starts the elevated `--bar` via `schtasks /Run` and verifies IPC + ETW health (3.5s).
pub fn run_setup_elevated_task() -> Result<(), String> {
    #[cfg(feature = "msstore")]
    {
        Err("Elevated scheduled task setup is disabled in Microsoft Store builds".to_string())
    }
    #[cfg(not(feature = "msstore"))]
    {
        if !is_process_elevated() {
            let msg =
                "Elevated administrator privileges required for --setup-elevated-task".to_string();
            ElevatedSetupResult {
                success: false,
                message: msg.clone(),
                updated_at_ts: Local::now().timestamp(),
            }
            .write();
            return Err(msg);
        }

        let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
        let widget_exe = resolve_widget_exe_path_from(&exe);

        // Stop any running legacy or current scheduled task before registering fresh widget task
        let _ = run_schtasks(&["/End", "/TN", LEGACY_ELEVATED_TASK_NAME]);
        let _ = run_schtasks(&["/Delete", "/TN", LEGACY_ELEVATED_TASK_NAME, "/F"]);
        let _ = run_schtasks(&["/End", "/TN", ELEVATED_TASK_NAME]);

        if let Err(e) = create_task_from_xml(ELEVATED_TASK_NAME, &widget_exe) {
            let msg = format!("Failed creating scheduled task: {e}");
            ElevatedSetupResult {
                success: false,
                message: msg.clone(),
                updated_at_ts: Local::now().timestamp(),
            }
            .write();
            return Err(msg);
        }

        // Remove duplicate non-elevated HKCU Run entry so two widgets never launch at logon
        let _ = set_start_with_windows(false, &widget_exe);

        // Ensure App Tracker + Per-App ETW are enabled in config.toml before launching elevated bar
        let mut cfg = AppConfig::load_or_default();
        cfg.enable_app_tracker = true;
        cfg.enable_per_app_tracker = true;
        let _ = cfg.save_atomic();

        // Stop non-elevated --bar cleanly and immediately launch elevated --bar via Task Scheduler
        let _ = stop_bar_widget_reliably();
        std::thread::sleep(Duration::from_millis(120));

        let started_ts = Local::now().timestamp();
        let run_res = run_schtasks(&["/Run", "/TN", ELEVATED_TASK_NAME]);
        let status = match run_res {
            Ok(_) => match wait_for_elevated_etw_health(started_ts, Duration::from_millis(3500)) {
                Ok((true, true, _)) => ElevatedSetupResult {
                    success: true,
                    message: "Active • Elevated Service Running".to_string(),
                    updated_at_ts: Local::now().timestamp(),
                },
                Ok((true, false, err)) => ElevatedSetupResult {
                    success: false,
                    message: if err.is_empty() {
                        "Elevated bar started, but ETW did not become active in 3.5s".to_string()
                    } else {
                        format!("Elevated bar started, ETW error: {err}")
                    },
                    updated_at_ts: Local::now().timestamp(),
                },
                Ok((false, _, _)) => ElevatedSetupResult {
                    success: true,
                    message: "Elevated task installed and starting in background".to_string(),
                    updated_at_ts: Local::now().timestamp(),
                },
                Err(_) => ElevatedSetupResult {
                    success: true,
                    message: "Elevated task installed; restart widget if ETW stays pending".to_string(),
                    updated_at_ts: Local::now().timestamp(),
                },
            },
            Err(e) => ElevatedSetupResult {
                success: false,
                message: format!("Task created, but immediate start failed: {e}"),
                updated_at_ts: Local::now().timestamp(),
            },
        };
        status.write();

        let _ = send_ipc_message(DASHBOARD_PIPE_NAME, &IpcMessage::ReloadConfigFromDisk);
        if status.success {
            Ok(())
        } else {
            Err(status.message)
        }
    }
}

/// Executes inside `netspeeddash.exe --remove-elevated-task` (running elevated via UAC).
pub fn run_remove_elevated_task() -> Result<(), String> {
    #[cfg(feature = "msstore")]
    {
        Err("Elevated scheduled task removal is disabled in Microsoft Store builds".to_string())
    }
    #[cfg(not(feature = "msstore"))]
    {
        if !is_process_elevated() {
            return Err("Administrator privileges required to remove elevated task".to_string());
        }
        let _ = run_schtasks(&["/End", "/TN", LEGACY_ELEVATED_TASK_NAME]);
        let _ = run_schtasks(&["/Delete", "/TN", LEGACY_ELEVATED_TASK_NAME, "/F"]);
        let del_res = run_schtasks(&["/Delete", "/TN", ELEVATED_TASK_NAME, "/F"]);
        let _ = stop_bar_widget_reliably();

        // Reset per-app elevated tracking flag so reinstalling requires explicit opt-in again.
        let mut cfg = AppConfig::load_or_default();
        if cfg.enable_per_app_tracker {
            cfg.enable_per_app_tracker = false;
            let _ = cfg.save_atomic();
        }

        let status = match del_res {
            Ok(_) => ElevatedSetupResult {
                success: true,
                message: "Elevated task removed".to_string(),
                updated_at_ts: Local::now().timestamp(),
            },
            Err(e) => ElevatedSetupResult {
                success: false,
                message: format!("Failed removing elevated task: {e}"),
                updated_at_ts: Local::now().timestamp(),
            },
        };
        status.write();

        let _ = send_ipc_message(DASHBOARD_PIPE_NAME, &IpcMessage::ReloadConfigFromDisk);
        if status.success {
            Ok(())
        } else {
            Err(status.message)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schtasks_xml_parser_verifies_highest_available_and_exe_match() {
        let exe = PathBuf::from(r"C:\Program Files\NetSpeedDash\netspeeddash.exe");
        let valid_xml = r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2">
  <Principals>
    <Principal id="Author">
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Actions Context="Author">
    <Exec>
      <Command>"C:\Program Files\NetSpeedDash\netspeeddash.exe"</Command>
      <Arguments>--bar</Arguments>
    </Exec>
  </Actions>
</Task>"#;
        let info = parse_schtasks_xml(valid_xml, &exe);
        assert_eq!(
            info,
            ElevatedTaskInfo {
                exists: true,
                is_highest_available: true,
                exe_matches_current: true,
            }
        );

        let mismatch_xml = valid_xml.replace("NetSpeedDash", "OtherFolder");
        let bad = parse_schtasks_xml(&mismatch_xml, &exe);
        assert!(bad.exists);
        assert!(bad.is_highest_available);
        assert!(!bad.exe_matches_current);

        let low_xml = valid_xml.replace("HighestAvailable", "LeastPrivilege");
        let low = parse_schtasks_xml(&low_xml, &exe);
        assert!(!low.is_highest_available);
        assert!(low.exe_matches_current);
    }

    #[test]
    fn elevated_service_state_machine_resolves_all_states() {
        let installed = ElevatedTaskInfo {
            exists: true,
            is_highest_available: true,
            exe_matches_current: true,
        };
        let absent = ElevatedTaskInfo::default();

        // Toggle ON states
        assert_eq!(
            resolve_elevated_service_state(true, true, true, true, &installed),
            ElevatedServiceState::ActiveRunning
        );
        assert_eq!(
            resolve_elevated_service_state(true, false, false, true, &installed),
            ElevatedServiceState::InstalledNeedsRestart
        );
        assert_eq!(
            resolve_elevated_service_state(false, false, false, true, &installed),
            ElevatedServiceState::InstalledNeedsRestart
        );
        assert_eq!(
            resolve_elevated_service_state(true, false, false, true, &absent),
            ElevatedServiceState::StandardMode
        );

        // Toggle OFF states (never RestartRequired)
        assert_eq!(
            resolve_elevated_service_state(true, true, false, false, &installed),
            ElevatedServiceState::Standby
        );
        assert_eq!(
            resolve_elevated_service_state(true, false, false, false, &absent),
            ElevatedServiceState::Disabled
        );
    }

    #[test]
    fn elevated_task_xml_allows_battery_and_roundtrips_parser() {
        let exe = PathBuf::from(r"C:\Users\jinsu\AppData\Local\Programs\NetSpeedDash\netspeeddash.exe");
        let xml = build_elevated_task_xml(&exe);
        assert!(xml.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"));
        assert!(xml.contains("<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>"));
        assert!(xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
        assert!(xml.contains("<MultipleInstancesPolicy>Parallel</MultipleInstancesPolicy>"));
        let info = parse_schtasks_xml(&xml, &exe);
        assert!(info.exists && info.is_highest_available && info.exe_matches_current);
    }

    #[test]
    fn msix_widget_alias_path_resolves_windows_apps_binary() {
        let p = resolve_msix_widget_alias_path_from(Some(OsStr::new(r"C:\Users\Test\AppData\Local")))
            .expect("alias path");
        assert_eq!(
            p,
            PathBuf::from(r"C:\Users\Test\AppData\Local\Microsoft\WindowsApps\netspeeddash-widget.exe")
        );
        assert!(resolve_msix_widget_alias_path_from(None).is_none());
        assert!(resolve_msix_widget_alias_path_from(Some(OsStr::new(""))).is_none());
    }
}
