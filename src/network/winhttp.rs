use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
    WinHttpWriteData, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE,
    WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE,
};

struct WinHttpHandle(*mut c_void);

impl WinHttpHandle {
    fn from_raw(ptr: *mut c_void) -> Option<Self> {
        if ptr.is_null() {
            None
        } else {
            Some(Self(ptr))
        }
    }
}

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            let _ = unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

/// Thread-safe handle registry so aborting a test closes active `HINTERNET` request handles
/// immediately (unblocking `WinHttpReadData`/`WinHttpWriteData`/`WinHttpReceiveResponse`)
/// without ever double-closing on `Drop`.
#[derive(Default)]
pub struct WinHttpCancelHub {
    aborted: AtomicBool,
    handles: Mutex<Vec<usize>>,
}

impl WinHttpCancelHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_aborted(&self) -> bool {
        self.aborted.load(Ordering::Acquire)
    }

    pub fn abort_all(&self) {
        self.aborted.store(true, Ordering::Release);
        let to_close = if let Ok(mut g) = self.handles.lock() {
            std::mem::take(&mut *g)
        } else {
            Vec::new()
        };
        for raw in to_close {
            if raw != 0 {
                let _ = unsafe { WinHttpCloseHandle(raw as *mut c_void) };
            }
        }
    }

    fn register(&self, ptr: *mut c_void) -> bool {
        if ptr.is_null() {
            return false;
        }
        if self.aborted.load(Ordering::Acquire) {
            let _ = unsafe { WinHttpCloseHandle(ptr) };
            return false;
        }
        if let Ok(mut g) = self.handles.lock() {
            if self.aborted.load(Ordering::Acquire) {
                drop(g);
                let _ = unsafe { WinHttpCloseHandle(ptr) };
                return false;
            }
            g.push(ptr as usize);
            true
        } else {
            let _ = unsafe { WinHttpCloseHandle(ptr) };
            false
        }
    }

    fn unregister_and_close(&self, ptr: *mut c_void) {
        if ptr.is_null() {
            return;
        }
        let raw = ptr as usize;
        let still_owned = if let Ok(mut g) = self.handles.lock() {
            if let Some(pos) = g.iter().position(|&x| x == raw) {
                g.swap_remove(pos);
                true
            } else {
                false
            }
        } else {
            false
        };
        if still_owned {
            let _ = unsafe { WinHttpCloseHandle(ptr) };
        }
    }
}

struct RegisteredReq<'a> {
    raw: *mut c_void,
    hub: Option<&'a WinHttpCancelHub>,
}

impl<'a> RegisteredReq<'a> {
    fn new(raw: *mut c_void, hub: Option<&'a WinHttpCancelHub>) -> Option<Self> {
        if raw.is_null() {
            return None;
        }
        if let Some(h) = hub {
            if !h.register(raw) {
                return None;
            }
        }
        Some(Self { raw, hub })
    }
}

impl<'a> Drop for RegisteredReq<'a> {
    fn drop(&mut self) {
        if let Some(h) = self.hub {
            h.unregister_and_close(self.raw);
        } else if !self.raw.is_null() {
            let _ = unsafe { WinHttpCloseHandle(self.raw) };
        }
    }
}

#[derive(Debug, Clone)]
pub struct ParsedUrl {
    pub is_https: bool,
    pub host: String,
    pub port: u16,
    pub path_and_query: String,
}

pub fn parse_url(url: &str) -> Result<ParsedUrl, String> {
    let trimmed = url.trim();
    let (is_https, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        (false, r)
    } else {
        return Err(format!("Unsupported URL scheme: {trimmed}"));
    };

    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].to_string()),
        None => (rest, "/".to_string()),
    };

    let default_port = if is_https { 443 } else { 80 };
    let (host, port) = if let Some(colon) = authority.rfind(':') {
        if !authority.contains(']') || colon > authority.rfind(']').unwrap_or(0) {
            let p = authority[colon + 1..]
                .parse::<u16>()
                .unwrap_or(default_port);
            (authority[..colon].to_string(), p)
        } else {
            (authority.to_string(), default_port)
        }
    } else {
        (authority.to_string(), default_port)
    };

    if host.is_empty() {
        return Err("Empty URL host".to_string());
    }

    Ok(ParsedUrl {
        is_https,
        host,
        port,
        path_and_query,
    })
}

fn header_slice(headers: &str) -> Vec<u16> {
    headers.encode_utf16().collect()
}

pub fn https_get_bytes(
    url: &str,
    user_agent: &str,
    extra_headers: Option<&str>,
    timeout_ms: i32,
) -> Result<(u16, Vec<u8>), String> {
    let parsed = parse_url(url)?;
    let agent_h = HSTRING::from(user_agent);
    let host_h = HSTRING::from(parsed.host.as_str());
    let path_h = HSTRING::from(parsed.path_and_query.as_str());
    let verb_h = HSTRING::from("GET");

    let session = WinHttpHandle::from_raw(unsafe {
        WinHttpOpen(
            &agent_h,
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    })
    .ok_or_else(|| "WinHttpOpen failed".to_string())?;

    let _ = unsafe { WinHttpSetTimeouts(session.0, timeout_ms, timeout_ms, timeout_ms, timeout_ms) };

    let connect = WinHttpHandle::from_raw(unsafe {
        WinHttpConnect(session.0, &host_h, parsed.port, 0)
    })
    .ok_or_else(|| "WinHttpConnect failed".to_string())?;

    let flags = if parsed.is_https {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    let req = WinHttpHandle::from_raw(unsafe {
        WinHttpOpenRequest(
            connect.0,
            &verb_h,
            &path_h,
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        )
    })
    .ok_or_else(|| "WinHttpOpenRequest failed".to_string())?;

    let hdr_utf16 = extra_headers.map(header_slice);
    unsafe {
        WinHttpSendRequest(
            req.0,
            hdr_utf16.as_deref(),
            None,
            0,
            0,
            0,
        )
        .map_err(|e| format!("WinHttpSendRequest failed: {e}"))?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut())
            .map_err(|e| format!("WinHttpReceiveResponse failed: {e}"))?;
    }

    let mut status_code = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    unsafe {
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status_code as *mut u32 as *mut c_void),
            &mut size,
            std::ptr::null_mut(),
        )
        .map_err(|e| format!("WinHttpQueryHeaders failed: {e}"))?;
    }

    let mut body = Vec::new();
    let mut buf = vec![0u8; 32 * 1024];
    loop {
        let mut read_bytes = 0u32;
        unsafe {
            WinHttpReadData(
                req.0,
                buf.as_mut_ptr() as *mut c_void,
                buf.len() as u32,
                &mut read_bytes,
            )
            .map_err(|e| format!("WinHttpReadData failed: {e}"))?;
        }
        if read_bytes == 0 {
            break;
        }
        body.extend_from_slice(&buf[..read_bytes as usize]);
    }

    Ok((status_code as u16, body))
}

pub fn stream_download_chunks<F>(
    url: &str,
    user_agent: &str,
    timeout_ms: i32,
    cancel: &AtomicBool,
    mut on_chunk: F,
) -> Result<u16, String>
where
    F: FnMut(&[u8]) -> Result<(), String>,
{
    stream_download_with_progress(url, user_agent, timeout_ms, cancel, |chunk, _, _| {
        on_chunk(chunk)
    })
}

pub fn stream_download_chunks_abortable<F>(
    url: &str,
    user_agent: &str,
    timeout_ms: i32,
    cancel: &AtomicBool,
    hub: Option<&WinHttpCancelHub>,
    mut on_chunk: F,
) -> Result<u16, String>
where
    F: FnMut(&[u8]) -> Result<(), String>,
{
    stream_download_with_progress_inner(url, user_agent, timeout_ms, cancel, hub, |chunk, _, _| {
        on_chunk(chunk)
    })
}

pub fn stream_download_with_progress<F>(
    url: &str,
    user_agent: &str,
    timeout_ms: i32,
    cancel: &AtomicBool,
    on_chunk: F,
) -> Result<u16, String>
where
    F: FnMut(&[u8], u64, Option<u64>) -> Result<(), String>,
{
    stream_download_with_progress_inner(url, user_agent, timeout_ms, cancel, None, on_chunk)
}

fn stream_download_with_progress_inner<F>(
    url: &str,
    user_agent: &str,
    timeout_ms: i32,
    cancel: &AtomicBool,
    hub: Option<&WinHttpCancelHub>,
    mut on_chunk: F,
) -> Result<u16, String>
where
    F: FnMut(&[u8], u64, Option<u64>) -> Result<(), String>,
{
    if cancel.load(Ordering::Acquire) || hub.is_some_and(|h| h.is_aborted()) {
        return Err("Cancelled".to_string());
    }
    let parsed = parse_url(url)?;
    let agent_h = HSTRING::from(user_agent);
    let host_h = HSTRING::from(parsed.host.as_str());
    let path_h = HSTRING::from(parsed.path_and_query.as_str());
    let verb_h = HSTRING::from("GET");

    let session = WinHttpHandle::from_raw(unsafe {
        WinHttpOpen(
            &agent_h,
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    })
    .ok_or_else(|| "WinHttpOpen failed".to_string())?;
    let _ = unsafe { WinHttpSetTimeouts(session.0, timeout_ms, timeout_ms, timeout_ms, timeout_ms) };

    let connect = WinHttpHandle::from_raw(unsafe {
        WinHttpConnect(session.0, &host_h, parsed.port, 0)
    })
    .ok_or_else(|| "WinHttpConnect failed".to_string())?;

    let flags = if parsed.is_https {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    let req = RegisteredReq::new(
        unsafe {
            WinHttpOpenRequest(
                connect.0,
                &verb_h,
                &path_h,
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                flags,
            )
        },
        hub,
    )
    .ok_or_else(|| "WinHttpOpenRequest failed or cancelled".to_string())?;

    if cancel.load(Ordering::Acquire) || hub.is_some_and(|h| h.is_aborted()) {
        return Err("Cancelled".to_string());
    }
    unsafe {
        WinHttpSendRequest(req.raw, None, None, 0, 0, 0)
            .map_err(|e| format!("WinHttpSendRequest failed: {e}"))?;
        if cancel.load(Ordering::Acquire) || hub.is_some_and(|h| h.is_aborted()) {
            return Err("Cancelled".to_string());
        }
        WinHttpReceiveResponse(req.raw, std::ptr::null_mut())
            .map_err(|e| format!("WinHttpReceiveResponse failed: {e}"))?;
    }

    let mut status_code = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    unsafe {
        WinHttpQueryHeaders(
            req.raw,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status_code as *mut u32 as *mut c_void),
            &mut size,
            std::ptr::null_mut(),
        )
        .map_err(|e| format!("WinHttpQueryHeaders failed: {e}"))?;
    }

    if !(200..300).contains(&status_code) {
        return Err(format!("HTTP error status {status_code}"));
    }

    let mut len_buf = [0u16; 32];
    let mut len_bytes = (len_buf.len() * std::mem::size_of::<u16>()) as u32;
    let content_length: Option<u64> = unsafe {
        WinHttpQueryHeaders(
            req.raw,
            WINHTTP_QUERY_CONTENT_LENGTH,
            PCWSTR::null(),
            Some(len_buf.as_mut_ptr() as *mut c_void),
            &mut len_bytes,
            std::ptr::null_mut(),
        )
        .ok()
        .and_then(|_| {
            let chars = (len_bytes as usize) / std::mem::size_of::<u16>();
            String::from_utf16_lossy(&len_buf[..chars.min(len_buf.len())])
                .trim_matches('\0')
                .trim()
                .parse::<u64>()
                .ok()
                .filter(|&v| v > 0)
        })
    };

    let mut buf = vec![0u8; 64 * 1024];
    let mut downloaded = 0u64;
    loop {
        if cancel.load(Ordering::Acquire) || hub.is_some_and(|h| h.is_aborted()) {
            return Err("Cancelled".to_string());
        }
        let mut read_bytes = 0u32;
        unsafe {
            WinHttpReadData(
                req.raw,
                buf.as_mut_ptr() as *mut c_void,
                buf.len() as u32,
                &mut read_bytes,
            )
            .map_err(|e| format!("WinHttpReadData failed: {e}"))?;
        }
        if read_bytes == 0 {
            break;
        }
        downloaded = downloaded.saturating_add(read_bytes as u64);
        on_chunk(&buf[..read_bytes as usize], downloaded, content_length)?;
    }

    Ok(status_code as u16)
}

pub fn stream_upload_payload_abortable<F>(
    url: &str,
    user_agent: &str,
    total_bytes: u32,
    timeout_ms: i32,
    cancel: &AtomicBool,
    hub: Option<&WinHttpCancelHub>,
    mut on_sent: F,
) -> Result<(), String>
where
    F: FnMut(u64),
{
    if cancel.load(Ordering::Acquire) || hub.is_some_and(|h| h.is_aborted()) {
        return Err("Cancelled".to_string());
    }
    let parsed = parse_url(url)?;
    let agent_h = HSTRING::from(user_agent);
    let host_h = HSTRING::from(parsed.host.as_str());
    let path_h = HSTRING::from(parsed.path_and_query.as_str());
    let verb_h = HSTRING::from("POST");

    let session = WinHttpHandle::from_raw(unsafe {
        WinHttpOpen(
            &agent_h,
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        )
    })
    .ok_or_else(|| "WinHttpOpen failed".to_string())?;
    let _ = unsafe { WinHttpSetTimeouts(session.0, timeout_ms, timeout_ms, timeout_ms, timeout_ms) };

    let connect = WinHttpHandle::from_raw(unsafe {
        WinHttpConnect(session.0, &host_h, parsed.port, 0)
    })
    .ok_or_else(|| "WinHttpConnect failed".to_string())?;

    let flags = if parsed.is_https {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    let req = RegisteredReq::new(
        unsafe {
            WinHttpOpenRequest(
                connect.0,
                &verb_h,
                &path_h,
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                flags,
            )
        },
        hub,
    )
    .ok_or_else(|| "WinHttpOpenRequest failed or cancelled".to_string())?;

    let hdrs = header_slice("Content-Type: application/octet-stream\r\n");
    if cancel.load(Ordering::Acquire) || hub.is_some_and(|h| h.is_aborted()) {
        return Err("Cancelled".to_string());
    }
    unsafe {
        WinHttpSendRequest(
            req.raw,
            Some(&hdrs),
            None,
            0,
            total_bytes,
            0,
        )
        .map_err(|e| format!("WinHttpSendRequest POST failed: {e}"))?;
    }

    // Deterministic non-zero pseudo-random block to prevent transparent gzip skewing
    let mut chunk = vec![0u8; 64 * 1024];
    let mut state = 0x9E37_79B9u32;
    for b in &mut chunk {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        *b = (state >> 24) as u8;
    }

    let mut remaining = total_bytes;
    while remaining > 0 {
        if cancel.load(Ordering::Acquire) || hub.is_some_and(|h| h.is_aborted()) {
            return Err("Cancelled".to_string());
        }
        let to_send = remaining.min(chunk.len() as u32);
        let mut written = 0u32;
        unsafe {
            WinHttpWriteData(
                req.raw,
                Some(chunk.as_ptr() as *const c_void),
                to_send,
                &mut written,
            )
            .map_err(|e| format!("WinHttpWriteData failed: {e}"))?;
        }
        if written == 0 {
            break;
        }
        remaining = remaining.saturating_sub(written);
        on_sent(written as u64);
    }

    if !cancel.load(Ordering::Acquire) && !hub.is_some_and(|h| h.is_aborted()) {
        unsafe {
            let _ = WinHttpReceiveResponse(req.raw, std::ptr::null_mut());
        }
    }
    Ok(())
}

#[allow(dead_code)]
pub fn stream_upload_payload<F>(
    url: &str,
    user_agent: &str,
    total_bytes: u32,
    timeout_ms: i32,
    cancel: &AtomicBool,
    on_sent: F,
) -> Result<(), String>
where
    F: FnMut(u64),
{
    stream_upload_payload_abortable(url, user_agent, total_bytes, timeout_ms, cancel, None, on_sent)
}
