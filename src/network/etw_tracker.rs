use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use windows::core::{GUID, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, FILETIME, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::System::Diagnostics::Etw::{
    CloseTrace, ControlTraceW, EnableTraceEx2, OpenTraceW, ProcessTrace, StartTraceW,
    CONTROLTRACE_HANDLE, EVENT_CONTROL_CODE_ENABLE_PROVIDER, EVENT_RECORD, EVENT_TRACE_CONTROL_STOP,
    EVENT_TRACE_LOGFILEW, EVENT_TRACE_PROPERTIES, EVENT_TRACE_REAL_TIME_MODE, PROCESSTRACE_HANDLE,
    PROCESS_TRACE_MODE_EVENT_RECORD, PROCESS_TRACE_MODE_REAL_TIME, WNODE_FLAG_TRACED_GUID,
};
use windows::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_ALL_ACCESS,
    FILE_MAP_READ, MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessTimes, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};

use crate::config::AppConfig;
use crate::db::network_db::local_hour_start_ts;
use crate::ipc::build_cross_integrity_mutex_security;

/// Microsoft-Windows-Kernel-Network provider GUID:
/// `{7DD42A49-5329-4832-8DFD-43D979153A88}`
const KERNEL_NETWORK_PROVIDER_GUID: GUID =
    GUID::from_u128(0x7dd42a49_5329_4832_8dfd_43d979153a88);
const KERNEL_NETWORK_KEYWORDS_IPV4_IPV6: u64 = 0x30;
const TRACE_LEVEL_INFORMATION: u8 = 4;
const SESSION_NAME: &str = "NetSpeedDash_NetEtwSession";
const INVALID_PROCESSTRACE: u64 = u64::MAX;
const BAR_STATUS_SHM_NAME: &str = "Local\\netspeeddash_bar_status_shm_v1";
const BAR_STATUS_SHM_SIZE: usize = 16_384;
const BAR_STATUS_HEADER_SIZE: usize = 16;
const STILL_ACTIVE_CODE: u32 = 259;

/// Lightweight per-PID liveness probe (`OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` + `GetExitCodeProcess`)
/// replacing expensive system-wide `CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS)` walks.
fn is_pid_still_running(pid: u32) -> bool {
    if pid == 0 || pid == 4 {
        return true;
    }
    let Ok(h) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return false;
    };
    let _guard = ProcessHandleGuard(h);
    let mut exit_code = 0u32;
    unsafe { GetExitCodeProcess(h, &mut exit_code) }.is_ok() && exit_code == STILL_ACTIVE_CODE
}

struct ShmWriterHolder {
    handle: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    seq: u64,
}
// SAFETY: Accessed exclusively through `SHM_WRITER` Mutex inside the single widget process.
unsafe impl Send for ShmWriterHolder {}

impl Drop for ShmWriterHolder {
    fn drop(&mut self) {
        unsafe {
            if !self.view.Value.is_null() {
                let _ = UnmapViewOfFile(self.view);
            }
            if !self.handle.is_invalid() {
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

static SHM_WRITER: OnceLock<Mutex<Option<ShmWriterHolder>>> = OnceLock::new();

fn get_or_init_shm_writer() -> &'static Mutex<Option<ShmWriterHolder>> {
    SHM_WRITER.get_or_init(|| {
        // Remove any legacy bar_status.json disk file once so zero disk clutter remains
        let _ = fs::remove_file(BarRuntimeStatus::file_path());

        let wide = HSTRING::from(BAR_STATUS_SHM_NAME);
        let sec = build_cross_integrity_mutex_security().ok();
        let sa_opt = sec.as_ref().map(|s| s.as_ptr());
        let handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                sa_opt,
                PAGE_READWRITE,
                0,
                BAR_STATUS_SHM_SIZE as u32,
                PCWSTR(wide.as_ptr()),
            )
        };
        let Ok(h) = handle else {
            return Mutex::new(None);
        };
        if h.is_invalid() {
            return Mutex::new(None);
        }
        let view = unsafe { MapViewOfFile(h, FILE_MAP_ALL_ACCESS, 0, 0, BAR_STATUS_SHM_SIZE) };
        if view.Value.is_null() {
            let _ = unsafe { CloseHandle(h) };
            return Mutex::new(None);
        }
        Mutex::new(Some(ShmWriterHolder {
            handle: h,
            view,
            seq: 0,
        }))
    })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LiveAppSpeed {
    pub exe_name: String,
    pub display_name: String,
    pub rx_bps: f64,
    pub tx_bps: f64,
    #[serde(default)]
    pub active_ssid: String,
    #[serde(default)]
    pub session_rx_bytes: u64,
    #[serde(default)]
    pub session_tx_bytes: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BarRuntimeStatus {
    pub bar_pid: u32,
    pub is_elevated: bool,
    pub etw_enabled_in_config: bool,
    pub etw_active: bool,
    pub etw_error: String,
    pub tracked_app_count: usize,
    pub updated_at_ts: i64,
    pub live_top_apps: Vec<LiveAppSpeed>,
}

impl BarRuntimeStatus {
    pub fn file_path() -> PathBuf {
        AppConfig::data_dir().join("bar_status.json")
    }

    /// Publishes runtime status into RAM-backed Named Shared Memory (`0` disk I/O, `<0.005ms` seqlock).
    pub fn write_atomic(&self) {
        let Ok(json) = serde_json::to_vec(self) else {
            return;
        };
        let max_payload = BAR_STATUS_SHM_SIZE - BAR_STATUS_HEADER_SIZE;
        if json.len() > max_payload {
            return;
        }
        if let Ok(mut guard) = get_or_init_shm_writer().lock() {
            if let Some(ref mut holder) = *guard {
                let base = holder.view.Value as *mut u8;
                let seq_atom = unsafe { &*(base as *const AtomicU64) };
                let len_atom = unsafe { &*(base.add(8) as *const AtomicU32) };

                let odd_seq = holder.seq.wrapping_add(1) | 1;
                seq_atom.store(odd_seq, Ordering::Release);
                std::sync::atomic::fence(Ordering::AcqRel);

                unsafe {
                    std::ptr::copy_nonoverlapping(
                        json.as_ptr(),
                        base.add(BAR_STATUS_HEADER_SIZE),
                        json.len(),
                    );
                }
                len_atom.store(json.len() as u32, Ordering::Release);

                let even_seq = odd_seq.wrapping_add(1);
                holder.seq = even_seq;
                seq_atom.store(even_seq, Ordering::Release);
            }
        }
    }

    /// Reads the latest widget runtime status from Named Shared Memory (`0` disk reads),
    /// falling back to legacy disk JSON only if no shared memory mapping exists yet.
    pub fn read_latest() -> Option<Self> {
        let wide = HSTRING::from(BAR_STATUS_SHM_NAME);
        if let Ok(h) = unsafe { OpenFileMappingW(FILE_MAP_READ.0, false, PCWSTR(wide.as_ptr())) } {
            if !h.is_invalid() {
                struct MapHandleGuard(HANDLE);
                impl Drop for MapHandleGuard {
                    fn drop(&mut self) {
                        let _ = unsafe { CloseHandle(self.0) };
                    }
                }
                let _hg = MapHandleGuard(h);
                let view = unsafe { MapViewOfFile(h, FILE_MAP_READ, 0, 0, BAR_STATUS_SHM_SIZE) };
                if !view.Value.is_null() {
                    struct ViewGuard(MEMORY_MAPPED_VIEW_ADDRESS);
                    impl Drop for ViewGuard {
                        fn drop(&mut self) {
                            let _ = unsafe { UnmapViewOfFile(self.0) };
                        }
                    }
                    let _vg = ViewGuard(view);
                    let base = view.Value as *const u8;
                    let seq_atom = unsafe { &*(base as *const AtomicU64) };
                    let len_atom = unsafe { &*(base.add(8) as *const AtomicU32) };
                    let max_payload = BAR_STATUS_SHM_SIZE - BAR_STATUS_HEADER_SIZE;

                    let mut buf = Vec::new();
                    for _ in 0..4 {
                        let s1 = seq_atom.load(Ordering::Acquire);
                        if s1 == 0 || (s1 & 1) != 0 {
                            std::hint::spin_loop();
                            continue;
                        }
                        let len = (len_atom.load(Ordering::Acquire) as usize).min(max_payload);
                        if len == 0 {
                            break;
                        }
                        buf.resize(len, 0);
                        unsafe {
                            std::ptr::copy_nonoverlapping(
                                base.add(BAR_STATUS_HEADER_SIZE),
                                buf.as_mut_ptr(),
                                len,
                            );
                        }
                        std::sync::atomic::fence(Ordering::Acquire);
                        let s2 = seq_atom.load(Ordering::Acquire);
                        if s1 == s2 {
                            if let Ok(parsed) = serde_json::from_slice::<Self>(&buf) {
                                return Some(parsed);
                            }
                            break;
                        }
                    }
                }
            }
        }

        let content = fs::read(Self::file_path()).ok()?;
        serde_json::from_slice(&content).ok()
    }
}

#[repr(C)]
struct SessionPropertiesBuf {
    props: EVENT_TRACE_PROPERTIES,
    logger_name: [u16; 128],
}

impl SessionPropertiesBuf {
    fn new() -> Self {
        // SAFETY: zeroed C struct; offsets and BufferSize are populated below.
        let mut buf: Self = unsafe { std::mem::zeroed() };
        buf.props.Wnode.BufferSize = std::mem::size_of::<Self>() as u32;
        buf.props.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        buf.props.Wnode.ClientContext = 1; // QPC timestamps
        buf.props.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
        buf.props.BufferSize = 16; // Compact 16 KB ETW kernel buffers (saves ~800 KB RAM)
        buf.props.MinimumBuffers = 2;
        buf.props.MaximumBuffers = 6;
        buf.props.FlushTimer = 1; // flush every 1 second
        buf.props.LoggerNameOffset = std::mem::offset_of!(Self, logger_name) as u32;
        let wide: Vec<u16> = SESSION_NAME.encode_utf16().chain(Some(0)).collect();
        let copy_len = wide.len().min(buf.logger_name.len());
        buf.logger_name[..copy_len].copy_from_slice(&wide[..copy_len]);
        buf
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketDirection {
    Rx,
    Tx,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetworkPacketDelta {
    pub pid: u32,
    pub direction: PacketDirection,
    pub bytes: u64,
}

/// Checks if a PID/IPv4 pair belongs to loopback `127.0.0.0/8` and should be excluded.
#[inline]
pub fn is_pid_loopback_excluded_check(pid: u32, src_ipv4: [u8; 4], dst_ipv4: [u8; 4]) -> bool {
    pid == 0 || src_ipv4[0] == 127 || dst_ipv4[0] == 127
}

#[inline]
fn is_ipv6_loopback(addr: &[u8]) -> bool {
    addr.len() == 16 && addr[..15].iter().all(|&b| b == 0) && addr[15] == 1
}

/// Parses `Microsoft-Windows-Kernel-Network` TCP/UDP Send/Recv payloads (`UserData`)
/// and skips localhost loopback (`127.0.0.0/8` and `::1`).
pub fn parse_kernel_network_event(
    event_id: u16,
    header_pid: u32,
    payload: &[u8],
) -> Option<NetworkPacketDelta> {
    if payload.len() < 8 {
        return None;
    }
    let raw_pid = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]);
    let pid = if raw_pid != 0 { raw_pid } else { header_pid };
    let size = u32::from_le_bytes([payload[4], payload[5], payload[6], payload[7]]) as u64;
    if size == 0 {
        return None;
    }

    match event_id {
        // IPv4 TCP Send (10), IPv4 TCP Recv (11), IPv4 UDP Send (42), IPv4 UDP Recv (43)
        10 | 11 | 42 | 43 => {
            if payload.len() >= 16 {
                let daddr = [payload[8], payload[9], payload[10], payload[11]];
                let saddr = [payload[12], payload[13], payload[14], payload[15]];
                if is_pid_loopback_excluded_check(pid, saddr, daddr) {
                    return None;
                }
            } else if pid == 0 {
                return None;
            }
            let dir = if event_id == 10 || event_id == 42 {
                PacketDirection::Tx
            } else {
                PacketDirection::Rx
            };
            Some(NetworkPacketDelta {
                pid,
                direction: dir,
                bytes: size,
            })
        }
        // IPv6 TCP Send (26), IPv6 TCP Recv (27), IPv6 UDP Send (58), IPv6 UDP Recv (59)
        26 | 27 | 58 | 59 => {
            if payload.len() >= 40 {
                let daddr = &payload[8..24];
                let saddr = &payload[24..40];
                if pid == 0 || is_ipv6_loopback(daddr) || is_ipv6_loopback(saddr) {
                    return None;
                }
            } else if pid == 0 {
                return None;
            }
            let dir = if event_id == 26 || event_id == 58 {
                PacketDirection::Tx
            } else {
                PacketDirection::Rx
            };
            Some(NetworkPacketDelta {
                pid,
                direction: dir,
                bytes: size,
            })
        }
        _ => None,
    }
}

struct EtwCallbackState {
    stop_flag: Arc<AtomicBool>,
    shared_deltas: Arc<Mutex<HashMap<u32, (u64, u64)>>>,
    live_deltas: Arc<Mutex<HashMap<u32, (u64, u64)>>>,
    local_batch: HashMap<u32, (u64, u64)>,
    last_flush: Instant,
}

impl EtwCallbackState {
    fn flush_local(&mut self, blocking: bool) {
        if self.local_batch.is_empty() {
            self.last_flush = Instant::now();
            return;
        }
        let locked_shared = if blocking {
            self.shared_deltas.lock().ok()
        } else {
            self.shared_deltas.try_lock().ok()
        };
        if let Some(mut guard) = locked_shared {
            let mut live_guard = self.live_deltas.try_lock().ok();
            for (pid, (rx, tx)) in self.local_batch.drain() {
                let entry = guard.entry(pid).or_insert((0, 0));
                entry.0 = entry.0.saturating_add(rx);
                entry.1 = entry.1.saturating_add(tx);
                if let Some(ref mut lg) = live_guard {
                    let le = lg.entry(pid).or_insert((0, 0));
                    le.0 = le.0.saturating_add(rx);
                    le.1 = le.1.saturating_add(tx);
                }
            }
            self.last_flush = Instant::now();
        }
    }
}

unsafe extern "system" fn etw_event_record_callback(record: *mut EVENT_RECORD) {
    if record.is_null() {
        return;
    }
    let rec = unsafe { &*record };
    if rec.UserContext.is_null() || rec.UserData.is_null() || rec.UserDataLength == 0 {
        return;
    }
    let state = unsafe { &mut *(rec.UserContext as *mut EtwCallbackState) };
    if state.stop_flag.load(Ordering::Relaxed) {
        return;
    }

    let payload = unsafe {
        std::slice::from_raw_parts(rec.UserData as *const u8, rec.UserDataLength as usize)
    };
    let event_id = rec.EventHeader.EventDescriptor.Id;
    let header_pid = rec.EventHeader.ProcessId;
    if let Some(pkt) = parse_kernel_network_event(event_id, header_pid, payload) {
        let entry = state.local_batch.entry(pkt.pid).or_insert((0, 0));
        match pkt.direction {
            PacketDirection::Rx => entry.0 = entry.0.saturating_add(pkt.bytes),
            PacketDirection::Tx => entry.1 = entry.1.saturating_add(pkt.bytes),
        }
        if state.last_flush.elapsed() >= Duration::from_millis(450) {
            state.flush_local(false);
        }
    }
}

unsafe extern "system" fn etw_buffer_callback(logfile: *mut EVENT_TRACE_LOGFILEW) -> u32 {
    if logfile.is_null() {
        return 0;
    }
    let lf = unsafe { &*logfile };
    if !lf.Context.is_null() {
        let state = unsafe { &mut *(lf.Context as *mut EtwCallbackState) };
        state.flush_local(true);
        if state.stop_flag.load(Ordering::Acquire) {
            return 0; // FALSE: stop ProcessTrace
        }
    }
    1 // TRUE: continue processing
}

struct SendStatePtr(*mut EtwCallbackState);
// SAFETY: Used solely to move callback state ownership to the dedicated ProcessTrace thread
// where it is exclusively mutated sequentially by Windows ETW callbacks and freed after return.
unsafe impl Send for SendStatePtr {}

#[derive(Clone)]
struct CachedProcess {
    exe_name: String,
    exe_path: String,
    display_name: String,
    cached_at: Instant,
}

struct ProcessHandleGuard(HANDLE);
impl Drop for ProcessHandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: Valid owned process handle from OpenProcess.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

pub struct EtwAppTracker {
    session_handle: u64,
    trace_handle: u64,
    stop_flag: Arc<AtomicBool>,
    shared_deltas: Arc<Mutex<HashMap<u32, (u64, u64)>>>,
    live_deltas: Arc<Mutex<HashMap<u32, (u64, u64)>>>,
    /// PID-reuse-safe process cache keyed by `(pid, creation_filetime_100ns)`.
    pid_cache: Mutex<HashMap<(u32, u64), CachedProcess>>,
    /// Per-exe-path PE version friendly name cache to avoid repeated disk reads.
    pe_name_cache: Mutex<HashMap<String, String>>,
    /// Unique exe names tracked during this session.
    seen_apps: Mutex<HashSet<String>>,
    /// Per-app cumulative session bytes: `exe_name -> (display_name, last_ssid, rx_bytes, tx_bytes, last_pid)`.
    session_totals: Mutex<HashMap<String, (String, String, u64, u64, u32)>>,
    last_liveness_prune: Mutex<Instant>,
    worker: Option<JoinHandle<()>>,
}

impl EtwAppTracker {
    pub fn try_start() -> Result<Self, String> {
        let session_w: Vec<u16> = SESSION_NAME.encode_utf16().chain(Some(0)).collect();

        // Loophole 4 fix: stop any stale orphaned ETW session left by an unclean exit/crash.
        let mut stale_buf = SessionPropertiesBuf::new();
        let _ = unsafe {
            ControlTraceW(
                CONTROLTRACE_HANDLE::default(),
                PCWSTR(session_w.as_ptr()),
                &mut stale_buf.props,
                EVENT_TRACE_CONTROL_STOP,
            )
        };

        let mut start_buf = SessionPropertiesBuf::new();
        let mut session_handle = CONTROLTRACE_HANDLE::default();
        let err = unsafe {
            StartTraceW(
                &mut session_handle,
                PCWSTR(session_w.as_ptr()),
                &mut start_buf.props,
            )
        };
        if err != ERROR_SUCCESS && err != ERROR_ALREADY_EXISTS {
            if err == ERROR_ACCESS_DENIED {
                return Err(
                    "Administrator privileges required (ERROR_ACCESS_DENIED) — click Enable Elevated Task"
                        .to_string(),
                );
            }
            return Err(format!("StartTraceW failed with Win32 error {}", err.0));
        }

        let enable_err = unsafe {
            EnableTraceEx2(
                session_handle,
                &KERNEL_NETWORK_PROVIDER_GUID,
                EVENT_CONTROL_CODE_ENABLE_PROVIDER.0,
                TRACE_LEVEL_INFORMATION,
                KERNEL_NETWORK_KEYWORDS_IPV4_IPV6,
                0,
                0,
                None,
            )
        };
        if enable_err != ERROR_SUCCESS {
            let mut stop_buf = SessionPropertiesBuf::new();
            let _ = unsafe {
                ControlTraceW(
                    session_handle,
                    PCWSTR(session_w.as_ptr()),
                    &mut stop_buf.props,
                    EVENT_TRACE_CONTROL_STOP,
                )
            };
            return Err(format!(
                "EnableTraceEx2 failed with Win32 error {}",
                enable_err.0
            ));
        }

        let stop_flag = Arc::new(AtomicBool::new(false));
        let shared_deltas = Arc::new(Mutex::new(HashMap::new()));
        let live_deltas = Arc::new(Mutex::new(HashMap::new()));

        let state_box = Box::new(EtwCallbackState {
            stop_flag: stop_flag.clone(),
            shared_deltas: shared_deltas.clone(),
            live_deltas: live_deltas.clone(),
            local_batch: HashMap::with_capacity(64),
            last_flush: Instant::now(),
        });
        let state_ptr = Box::into_raw(state_box);

        let mut logger_name_w = session_w.clone();
        let mut logfile: EVENT_TRACE_LOGFILEW = unsafe { std::mem::zeroed() };
        logfile.LoggerName = PWSTR(logger_name_w.as_mut_ptr());
        logfile.Anonymous1.ProcessTraceMode =
            PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
        logfile.Anonymous2.EventRecordCallback = Some(etw_event_record_callback);
        logfile.BufferCallback = Some(etw_buffer_callback);
        logfile.Context = state_ptr as *mut c_void;

        let trace_handle = unsafe { OpenTraceW(&mut logfile) };
        if trace_handle.Value == INVALID_PROCESSTRACE || trace_handle.Value == 0 {
            let mut stop_buf = SessionPropertiesBuf::new();
            let _ = unsafe {
                ControlTraceW(
                    session_handle,
                    PCWSTR(session_w.as_ptr()),
                    &mut stop_buf.props,
                    EVENT_TRACE_CONTROL_STOP,
                )
            };
            // SAFETY: ProcessTrace was never started, reclaim state_ptr immediately.
            unsafe { drop(Box::from_raw(state_ptr)) };
            return Err("OpenTraceW returned an invalid trace handle".to_string());
        }

        let raw_trace_val = trace_handle.Value;
        let send_state = SendStatePtr(state_ptr);
        let worker = thread::Builder::new()
            .name("NetSpeedDash_ETW".to_string())
            .spawn(move || {
                let handles = [PROCESSTRACE_HANDLE {
                    Value: raw_trace_val,
                }];
                let _ = unsafe { ProcessTrace(&handles, None, None) };
                // Reclaim callback state strictly after ProcessTrace exits.
                let send_state = send_state;
                unsafe {
                    drop(Box::from_raw(send_state.0));
                }
            })
            .map_err(|e| format!("Failed spawning ETW consumer thread: {e}"))?;

        Ok(Self {
            session_handle: session_handle.Value,
            trace_handle: trace_handle.Value,
            stop_flag,
            shared_deltas,
            live_deltas,
            pid_cache: Mutex::new(HashMap::with_capacity(64)),
            pe_name_cache: Mutex::new(HashMap::with_capacity(64)),
            seen_apps: Mutex::new(HashSet::with_capacity(32)),
            session_totals: Mutex::new(HashMap::with_capacity(64)),
            last_liveness_prune: Mutex::new(Instant::now()),
            worker: Some(worker),
        })
    }

    fn resolve_cached(&self, pid: u32) -> CachedProcess {
        let now_inst = Instant::now();
        let start_time = query_process_start_time(pid).unwrap_or(0);
        let key = (pid, start_time);

        if let Ok(cache) = self.pid_cache.lock() {
            if let Some(hit) = cache.get(&key) {
                if now_inst.duration_since(hit.cached_at) < Duration::from_secs(300) {
                    return hit.clone();
                }
            }
        }

        let (exe_name, exe_path, mut display_name) = resolve_process_info(pid);
        if !exe_path.is_empty() {
            let path_key = exe_path.to_ascii_lowercase();
            let pe_name = {
                let cached = self
                    .pe_name_cache
                    .lock()
                    .ok()
                    .and_then(|m| m.get(&path_key).cloned());
                match cached {
                    Some(v) => v,
                    None => {
                        let resolved = curated_app_name(&exe_name)
                            .map(ToOwned::to_owned)
                            .or_else(|| query_pe_friendly_name(&exe_path))
                            .unwrap_or_else(|| friendly_app_name(&exe_name));
                        if let Ok(mut m) = self.pe_name_cache.lock() {
                            if m.len() > 512 {
                                m.clear();
                            }
                            m.insert(path_key, resolved.clone());
                        }
                        resolved
                    }
                }
            };
            if !pe_name.trim().is_empty() {
                display_name = pe_name;
            }
        }

        let item = CachedProcess {
            exe_name: exe_name.clone(),
            exe_path,
            display_name,
            cached_at: now_inst,
        };

        if let Ok(mut seen) = self.seen_apps.lock() {
            seen.insert(exe_name);
        }
        if let Ok(mut cache) = self.pid_cache.lock() {
            if cache.len() > 512 {
                cache.retain(|_, v| now_inst.duration_since(v.cached_at) < Duration::from_secs(600));
            }
            cache.insert(key, item.clone());
        }
        item
    }

    pub fn tracked_app_count(&self) -> usize {
        self.seen_apps.lock().map(|s| s.len()).unwrap_or(0)
    }

    /// Drains the short-interval live delta map to compute real-time per-app throughput
    /// ranked by total (`rx_bps + tx_bps`), plus previously-active idle session apps (0 B/s).
    pub fn sample_live_top_apps(
        &self,
        elapsed_secs: f64,
        current_ssid: &str,
        limit: usize,
    ) -> Vec<LiveAppSpeed> {
        let drained: HashMap<u32, (u64, u64)> = {
            let Ok(mut guard) = self.live_deltas.lock() else {
                return Vec::new();
            };
            std::mem::take(&mut *guard)
        };
        let secs = elapsed_secs.max(0.25);
        let ssid_clean = current_ssid.trim();
        let mut merged: HashMap<String, (String, u64, u64, u32)> =
            HashMap::with_capacity(drained.len());
        for (pid, (rx, tx)) in drained {
            if rx == 0 && tx == 0 {
                continue;
            }
            let info = self.resolve_cached(pid);
            let entry = merged
                .entry(info.exe_name.clone())
                .or_insert_with(|| (info.display_name, 0, 0, pid));
            entry.1 = entry.1.saturating_add(rx);
            entry.2 = entry.2.saturating_add(tx);
            entry.3 = pid;
        }

        if let Ok(mut totals) = self.session_totals.lock() {
            let should_prune = self
                .last_liveness_prune
                .lock()
                .ok()
                .is_some_and(|mut t| {
                    if t.elapsed() >= Duration::from_secs(5) {
                        *t = Instant::now();
                        true
                    } else {
                        false
                    }
                });
            if should_prune {
                totals.retain(|exe_name, (_, _, _, _, last_pid)| {
                    merged.contains_key(exe_name) || is_pid_still_running(*last_pid)
                });
            }
            if totals.len() > 256 {
                totals.clear();
            }
            for (exe_name, (disp, rx, tx, pid)) in &merged {
                let entry = totals.entry(exe_name.clone()).or_insert_with(|| {
                    (disp.clone(), ssid_clean.to_string(), 0, 0, *pid)
                });
                if !disp.trim().is_empty() {
                    entry.0 = disp.clone();
                }
                if !ssid_clean.is_empty() {
                    entry.1 = ssid_clean.to_string();
                }
                entry.2 = entry.2.saturating_add(*rx);
                entry.3 = entry.3.saturating_add(*tx);
                entry.4 = *pid;
            }

            let mut list: Vec<LiveAppSpeed> = totals
                .iter()
                .map(|(exe_name, (disp, last_ssid, sess_rx, sess_tx, _))| {
                    let (rx, tx) = merged
                        .get(exe_name)
                        .map(|m| (m.1, m.2))
                        .unwrap_or((0, 0));
                    LiveAppSpeed {
                        exe_name: exe_name.clone(),
                        display_name: disp.clone(),
                        rx_bps: rx as f64 / secs,
                        tx_bps: tx as f64 / secs,
                        active_ssid: last_ssid.clone(),
                        session_rx_bytes: *sess_rx,
                        session_tx_bytes: *sess_tx,
                    }
                })
                .collect();

            list.sort_by(|a, b| {
                let a_rate = a.rx_bps + a.tx_bps;
                let b_rate = b.rx_bps + b.tx_bps;
                b_rate
                    .partial_cmp(&a_rate)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| {
                        (b.session_rx_bytes + b.session_tx_bytes)
                            .cmp(&(a.session_rx_bytes + a.session_tx_bytes))
                    })
            });
            list.truncate(limit);
            return list;
        }

        let mut list: Vec<LiveAppSpeed> = merged
            .into_iter()
            .map(|(exe_name, (display_name, rx, tx, _))| LiveAppSpeed {
                exe_name,
                display_name,
                rx_bps: rx as f64 / secs,
                tx_bps: tx as f64 / secs,
                active_ssid: ssid_clean.to_string(),
                session_rx_bytes: rx,
                session_tx_bytes: tx,
            })
            .collect();
        list.sort_by(|a, b| {
            (b.rx_bps + b.tx_bps)
                .partial_cmp(&(a.rx_bps + a.tx_bps))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        list.truncate(limit);
        list
    }

    pub fn drain_hourly_deltas(
        &self,
        now: DateTime<Local>,
        ssid: &str,
    ) -> Vec<(i64, String, String, String, String, u64, u64)> {
        let drained: HashMap<u32, (u64, u64)> = {
            let Ok(mut guard) = self.shared_deltas.lock() else {
                return Vec::new();
            };
            std::mem::take(&mut *guard)
        };
        if drained.is_empty() {
            return Vec::new();
        }

        let hour_ts = local_hour_start_ts(now);
        let clean_ssid = ssid.trim().to_string();

        let mut merged: HashMap<(String, String, String), (u64, u64)> =
            HashMap::with_capacity(drained.len());

        for (pid, (rx, tx)) in drained {
            if rx == 0 && tx == 0 {
                continue;
            }
            let proc_info = self.resolve_cached(pid);
            let agg = merged
                .entry((
                    proc_info.exe_name,
                    proc_info.exe_path,
                    proc_info.display_name,
                ))
                .or_insert((0, 0));
            agg.0 = agg.0.saturating_add(rx);
            agg.1 = agg.1.saturating_add(tx);
        }

        merged
            .into_iter()
            .map(|((exe_name, exe_path, display_name), (rx, tx))| {
                (
                    hour_ts,
                    exe_name,
                    exe_path,
                    display_name,
                    clean_ssid.clone(),
                    rx,
                    tx,
                )
            })
            .collect()
    }
}

impl Drop for EtwAppTracker {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        let session_w: Vec<u16> = SESSION_NAME.encode_utf16().chain(Some(0)).collect();
        let mut stop_buf = SessionPropertiesBuf::new();
        let _ = unsafe {
            ControlTraceW(
                CONTROLTRACE_HANDLE {
                    Value: self.session_handle,
                },
                PCWSTR(session_w.as_ptr()),
                &mut stop_buf.props,
                EVENT_TRACE_CONTROL_STOP,
            )
        };
        if self.trace_handle != 0 && self.trace_handle != INVALID_PROCESSTRACE {
            let _ = unsafe {
                CloseTrace(PROCESSTRACE_HANDLE {
                    Value: self.trace_handle,
                })
            };
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn query_process_start_time(pid: u32) -> Option<u64> {
    if pid == 4 {
        return Some(1);
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let _guard = ProcessHandleGuard(handle);
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) }.ok()?;
    Some(((creation.dwHighDateTime as u64) << 32) | (creation.dwLowDateTime as u64))
}

fn resolve_process_info(pid: u32) -> (String, String, String) {
    if pid == 4 {
        return (
            "System".to_string(),
            String::new(),
            "Windows System".to_string(),
        );
    }

    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) };
    if let Ok(h) = handle {
        let _guard = ProcessHandleGuard(h);
        let mut buf = vec![0u16; 512];
        let mut len = buf.len() as u32;
        if unsafe {
            QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
        }
        .is_ok()
            && len > 0
        {
            let path = String::from_utf16_lossy(&buf[..len as usize]);
            let exe_name = Path::new(&path)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("unknown.exe")
                .to_ascii_lowercase();
            let display = friendly_app_name(&exe_name);
            return (exe_name, path, display);
        }
    }

    (
        format!("pid_{pid}"),
        String::new(),
        format!("Process {pid}"),
    )
}

/// Reads Win32 PE Version Info `FileDescription` or `ProductName` directly from an executable.
fn query_pe_friendly_name(exe_path: &str) -> Option<String> {
    let path_w: Vec<u16> = exe_path.encode_utf16().chain(Some(0)).collect();
    let mut dummy = 0u32;
    let size = unsafe { GetFileVersionInfoSizeW(PCWSTR(path_w.as_ptr()), Some(&mut dummy)) };
    if size == 0 || size > 4 * 1024 * 1024 {
        return None;
    }
    let mut data = vec![0u8; size as usize];
    unsafe {
        GetFileVersionInfoW(
            PCWSTR(path_w.as_ptr()),
            None,
            size,
            data.as_mut_ptr() as *mut c_void,
        )
    }
    .ok()?;

    // Query language/codepage translation array first
    let mut trans_ptr: *mut c_void = std::ptr::null_mut();
    let mut trans_len: u32 = 0;
    let trans_sub: Vec<u16> = "\\VarFileInfo\\Translation\0".encode_utf16().collect();
    let (lang_id, code_page) = if unsafe {
        VerQueryValueW(
            data.as_ptr() as *const c_void,
            PCWSTR(trans_sub.as_ptr()),
            &mut trans_ptr,
            &mut trans_len,
        )
    }
    .as_bool()
        && !trans_ptr.is_null()
        && trans_len >= 4
    {
        let pair = unsafe { *(trans_ptr as *const [u16; 2]) };
        (pair[0], pair[1])
    } else {
        (0x0409u16, 0x04B0u16)
    };

    for field in ["FileDescription", "ProductName"] {
        for (l, cp) in [(lang_id, code_page), (0x0409, 0x04B0)] {
            let sub = format!("\\StringFileInfo\\{l:04x}{cp:04x}\\{field}\0");
            let sub_w: Vec<u16> = sub.encode_utf16().collect();
            let mut val_ptr: *mut c_void = std::ptr::null_mut();
            let mut val_len: u32 = 0;
            if unsafe {
                VerQueryValueW(
                    data.as_ptr() as *const c_void,
                    PCWSTR(sub_w.as_ptr()),
                    &mut val_ptr,
                    &mut val_len,
                )
            }
            .as_bool()
                && !val_ptr.is_null()
                && val_len > 1
            {
                let slice = unsafe {
                    std::slice::from_raw_parts(val_ptr as *const u16, val_len as usize)
                };
                let nul_end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
                let text = String::from_utf16_lossy(&slice[..nul_end]).trim().to_string();
                if !text.is_empty() && text.len() <= 64 {
                    return Some(text);
                }
            }
        }
    }
    None
}

fn curated_app_name(exe_name: &str) -> Option<&'static str> {
    match exe_name.trim().to_ascii_lowercase().as_str() {
        "chrome.exe" => Some("Google Chrome"),
        "msedge.exe" | "msedgewebview2.exe" => Some("Microsoft Edge"),
        "firefox.exe" => Some("Mozilla Firefox"),
        "brave.exe" => Some("Brave Browser"),
        "opera.exe" => Some("Opera"),
        "vivaldi.exe" => Some("Vivaldi"),
        "code.exe" => Some("Visual Studio Code"),
        "devenv.exe" => Some("Visual Studio"),
        "svchost.exe" => Some("Windows Service Host"),
        "system" => Some("Windows System"),
        "discord.exe" => Some("Discord"),
        "slack.exe" => Some("Slack"),
        "teams.exe" | "ms-teams.exe" => Some("Microsoft Teams"),
        "spotify.exe" => Some("Spotify"),
        "steam.exe" | "steamwebhelper.exe" => Some("Steam"),
        "qbittorrent.exe" => Some("qBittorrent"),
        "onedrive.exe" => Some("OneDrive"),
        "dropbox.exe" => Some("Dropbox"),
        "netspeeddash.exe" | "netspeed.exe" => Some("NetSpeedDash"),
        "netspeeddash-widget.exe" => Some("NetSpeedDash Widget"),
        "cargo.exe" | "rustc.exe" => Some("Rust Toolchain"),
        "winget.exe" => Some("Windows Package Manager"),
        "curl.exe" | "powershell.exe" | "pwsh.exe" => Some("Shell / CLI"),
        _ => None,
    }
}

pub fn friendly_app_name(exe_name: &str) -> String {
    let lower = exe_name.trim().to_ascii_lowercase();
    if let Some(known) = curated_app_name(&lower) {
        return known.to_string();
    }
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    stem.split(['_', '-', '.'])
        .filter(|p| !p.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kernel_network_parser_extracts_tcp_udp_and_skips_loopback() {
        let mut payload = vec![0u8; 20];
        payload[0..4].copy_from_slice(&4242u32.to_le_bytes()); // pid
        payload[4..8].copy_from_slice(&1500u32.to_le_bytes()); // bytes
        payload[8..12].copy_from_slice(&[93, 184, 216, 34]); // dst
        payload[12..16].copy_from_slice(&[192, 168, 1, 10]); // src

        let rx = parse_kernel_network_event(11, 0, &payload).unwrap();
        assert_eq!(rx.pid, 4242);
        assert_eq!(rx.direction, PacketDirection::Rx);
        assert_eq!(rx.bytes, 1500);

        let tx = parse_kernel_network_event(42, 0, &payload).unwrap();
        assert_eq!(tx.direction, PacketDirection::Tx);
        assert_eq!(tx.bytes, 1500);

        // Localhost 127.0.0.1 must be filtered out
        payload[8..12].copy_from_slice(&[127, 0, 0, 1]);
        assert!(parse_kernel_network_event(10, 0, &payload).is_none());

        // IPv6 loopback ::1 must be filtered out
        let mut v6 = vec![0u8; 40];
        v6[0..4].copy_from_slice(&999u32.to_le_bytes());
        v6[4..8].copy_from_slice(&800u32.to_le_bytes());
        v6[23] = 1; // daddr = ::1
        assert!(parse_kernel_network_event(27, 0, &v6).is_none());

        // Public IPv6 succeeds
        v6[8] = 0x26;
        let rx6 = parse_kernel_network_event(27, 0, &v6).unwrap();
        assert_eq!(rx6.pid, 999);
        assert_eq!(rx6.bytes, 800);
    }

    #[test]
    fn friendly_app_names_map_cleanly() {
        assert_eq!(friendly_app_name("Chrome.EXE"), "Google Chrome");
        assert_eq!(friendly_app_name("my_custom_tool.exe"), "My Custom Tool");
    }
}
