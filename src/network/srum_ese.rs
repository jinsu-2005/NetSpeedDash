use std::collections::HashMap;
use std::ffi::c_void;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use chrono::{DateTime, Duration, Local, NaiveDate, Utc};
use windows::Win32::Storage::Jet::{
    JetAttachDatabaseW, JetBeginSessionW, JetCloseDatabase, JetCloseTable, JetCreateInstanceW,
    JetEndSession, JetGetTableColumnInfoW, JetInit, JetMove, JetOpenDatabaseW, JetOpenTableW,
    JetRetrieveColumn, JetSetSystemParameterW, JetTerm, JET_COLUMNDEF, JET_INSTANCE, JET_MoveFirst,
    JET_SESID, JET_bitDbReadOnly, JET_bitTableReadOnly, JET_coltypDateTime, JET_coltypLong,
    JET_coltypLongLong, JET_coltypUnsignedLong, JET_coltypUnsignedLongLong,
    JET_errNoCurrentRecord, JET_errSuccess, JET_paramDatabasePageSize, JET_paramRecovery,
    JET_wrnBufferTruncated, JET_wrnColumnNull,
};
use windows::Win32::Storage::StructuredStorage::{JET_API_PTR, JET_TABLEID};

use crate::db::WindowsUsageDb;
use crate::network::etw_tracker::friendly_app_name;
use crate::single_instance::is_process_elevated;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const SRUM_NET_DATA_TABLE: &str = "{973F5D5C-1D90-4944-BE8E-24B94231A174}";
const JET_MOVE_NEXT: i32 = 1;
const JET_COL_INFO: u32 = 0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SrumReadError {
    ElevationRequired,
    Unavailable(String),
}

struct TempDirGuard(PathBuf);
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct VssShadowGuard {
    shadow_id: String,
    device_object: String,
}

impl VssShadowGuard {
    fn create_for_system_drive() -> Result<Self, String> {
        let sys_drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
        let vol = format!("{}\\", sys_drive.trim_end_matches('\\'));
        let script = format!(
            "$r = Invoke-CimMethod -ClassName Win32_ShadowCopy -MethodName Create -Arguments @{{ Volume = '{}'; Context = 'ClientAccessible' }}; \
             if ($r.ReturnValue -ne 0 -or -not $r.ShadowID) {{ exit 2 }}; \
             $s = Get-CimInstance Win32_ShadowCopy -Filter \"ID='$($r.ShadowID)'\"; \
             Write-Output \"$($r.ShadowID)|$($s.DeviceObject)\"",
            vol.replace('\'', "''")
        );
        let out = Command::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                &script,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("Failed invoking VSS PowerShell helper: {e}"))?;

        if !out.status.success() {
            return Err("Could not create temporary VSS snapshot for SRUDB.dat".to_string());
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        let line = stdout.lines().rfind(|l| l.contains('|')).unwrap_or("").trim();
        let Some((id, dev)) = line.split_once('|') else {
            return Err("Unexpected VSS snapshot output".to_string());
        };
        Ok(Self {
            shadow_id: id.trim().to_string(),
            device_object: dev.trim().trim_end_matches('\\').to_string(),
        })
    }
}

impl Drop for VssShadowGuard {
    fn drop(&mut self) {
        if self.shadow_id.is_empty() {
            return;
        }
        let _ = Command::new("vssadmin")
            .args([
                "delete",
                "shadows",
                &format!("/shadow={}", self.shadow_id),
                "/quiet",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
}

struct JetInstanceGuard(JET_INSTANCE);
impl Drop for JetInstanceGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { JetTerm(self.0) };
        }
    }
}

struct JetSessionGuard(JET_SESID);
impl Drop for JetSessionGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { JetEndSession(self.0, 0) };
        }
    }
}

struct JetDbGuard(JET_SESID, u32);
impl Drop for JetDbGuard {
    fn drop(&mut self) {
        let _ = unsafe { JetCloseDatabase(self.0, self.1, 0) };
    }
}

struct JetTableGuard(JET_SESID, JET_TABLEID);
impl Drop for JetTableGuard {
    fn drop(&mut self) {
        let _ = unsafe { JetCloseTable(self.0, self.1) };
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn parse_srum_timestamp(coltyp: u32, raw: &[u8]) -> Option<NaiveDate> {
    if raw.len() < 8 {
        return None;
    }
    let arr: [u8; 8] = raw[..8].try_into().ok()?;
    if coltyp == JET_coltypDateTime {
        // OLE Automation date: days since 1899-12-30 UTC/local
        let days = f64::from_le_bytes(arr);
        if !days.is_finite() || days <= 0.0 || days > 200_000.0 {
            return None;
        }
        let secs = ((days - 25569.0) * 86_400.0).round() as i64;
        DateTime::from_timestamp(secs, 0).map(|dt| dt.with_timezone(&Local).date_naive())
    } else {
        // Windows FILETIME: 100ns ticks since 1601-01-01 UTC
        let filetime = u64::from_le_bytes(arr);
        const EPOCH_DIFF_100NS: u64 = 116_444_736_000_000_000;
        if filetime <= EPOCH_DIFF_100NS {
            return None;
        }
        let unix_secs = ((filetime - EPOCH_DIFF_100NS) / 10_000_000) as i64;
        DateTime::from_timestamp(unix_secs, 0).map(|dt| dt.with_timezone(&Local).date_naive())
    }
}

fn jet_col_def(sesid: JET_SESID, tableid: JET_TABLEID, name: &str) -> Result<JET_COLUMNDEF, String> {
    let w = to_wide(name);
    let mut def = JET_COLUMNDEF::default();
    let err = unsafe {
        JetGetTableColumnInfoW(
            sesid,
            tableid,
            Some(w.as_ptr()),
            &mut def as *mut JET_COLUMNDEF as *mut c_void,
            std::mem::size_of::<JET_COLUMNDEF>() as u32,
            JET_COL_INFO,
        )
    };
    if err < 0 {
        Err(format!("JetGetTableColumnInfoW({name}) failed: {err}"))
    } else {
        Ok(def)
    }
}

fn jet_get_i64(sesid: JET_SESID, tableid: JET_TABLEID, col: &JET_COLUMNDEF) -> Option<i64> {
    let mut buf = [0u8; 8];
    let mut actual = 0u32;
    let err = unsafe {
        JetRetrieveColumn(
            sesid,
            tableid,
            col.columnid,
            Some(buf.as_mut_ptr() as *mut c_void),
            buf.len() as u32,
            Some(&mut actual),
            0,
            None,
        )
    };
    if err < 0 || err == JET_wrnColumnNull as i32 || actual == 0 {
        return None;
    }
    if col.coltyp == JET_coltypLong {
        Some(i32::from_le_bytes(buf[..4].try_into().ok()?) as i64)
    } else if col.coltyp == JET_coltypUnsignedLong {
        Some(u32::from_le_bytes(buf[..4].try_into().ok()?) as i64)
    } else if col.coltyp == JET_coltypLongLong || col.coltyp == JET_coltypUnsignedLongLong {
        Some(i64::from_le_bytes(buf))
    } else if actual == 4 {
        Some(i32::from_le_bytes(buf[..4].try_into().ok()?) as i64)
    } else {
        Some(i64::from_le_bytes(buf))
    }
}

fn jet_get_bytes(sesid: JET_SESID, tableid: JET_TABLEID, columnid: u32) -> Option<Vec<u8>> {
    let mut actual = 0u32;
    let err = unsafe {
        JetRetrieveColumn(
            sesid,
            tableid,
            columnid,
            None,
            0,
            Some(&mut actual),
            0,
            None,
        )
    };
    if (err != JET_wrnBufferTruncated as i32 && err != JET_errSuccess) || actual == 0 {
        return None;
    }
    let mut buf = vec![0u8; actual as usize];
    let mut got = 0u32;
    let err2 = unsafe {
        JetRetrieveColumn(
            sesid,
            tableid,
            columnid,
            Some(buf.as_mut_ptr() as *mut c_void),
            buf.len() as u32,
            Some(&mut got),
            0,
            None,
        )
    };
    if err2 < 0 || err2 == JET_wrnColumnNull as i32 {
        None
    } else {
        buf.truncate(got as usize);
        Some(buf)
    }
}

fn decode_id_blob(blob: &[u8]) -> (String, String, String) {
    if blob.len() < 2 {
        return (String::new(), "Unknown App".to_string(), String::new());
    }
    let mut u16s = Vec::with_capacity(blob.len() / 2);
    for chunk in blob.chunks_exact(2) {
        let ch = u16::from_le_bytes([chunk[0], chunk[1]]);
        if ch == 0 {
            break;
        }
        u16s.push(ch);
    }
    let raw_key = String::from_utf16_lossy(&u16s).trim().to_string();
    let exe_name = Path::new(&raw_key)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| raw_key.clone());

    let display = if exe_name.to_ascii_lowercase().ends_with(".exe") {
        friendly_app_name(&exe_name)
    } else if raw_key.contains('!') {
        let pkg = raw_key.split('!').next().unwrap_or(&raw_key);
        pkg.split('_').next().unwrap_or(pkg).to_string()
    } else {
        exe_name.clone()
    };

    let clean_path = raw_key.clone();
    (raw_key, display, clean_path)
}

fn read_ese_page_size(db_path: &Path) -> u32 {
    if let Ok(bytes) = fs::read(db_path) {
        if bytes.len() >= 240 {
            let ps = u32::from_le_bytes([bytes[236], bytes[237], bytes[238], bytes[239]]);
            if matches!(ps, 2048 | 4096 | 8192 | 16384 | 32768) {
                return ps;
            }
        }
    }
    8192
}

/// Synchronizes Windows' built-in per-app network data usage from `SRUDB.dat`
/// (`{973F5D5C-1D90-4944-BE8E-24B94231A174}`) into `windows_usage.db`.
///
/// Requires Administrator privileges (`is_process_elevated()`) because `SRUDB.dat`
/// is protected and locked by the System Resource Usage Monitor service.
pub fn sync_srum_per_app_usage(db: &WindowsUsageDb) -> Result<usize, SrumReadError> {
    if !is_process_elevated() {
        return Err(SrumReadError::ElevationRequired);
    }

    let tmp_dir = std::env::temp_dir().join(format!(
        "NetSpeedDash_srum_{}_{}",
        std::process::id(),
        Utc::now().timestamp_millis()
    ));
    fs::create_dir_all(&tmp_dir)
        .map_err(|e| SrumReadError::Unavailable(format!("Temp dir failed: {e}")))?;
    let _tmp_guard = TempDirGuard(tmp_dir.clone());

    let shadow = VssShadowGuard::create_for_system_drive()
        .map_err(SrumReadError::Unavailable)?;

    let sru_src_dir = format!(r"\\?\GLOBALROOT{}\Windows\System32\sru", shadow.device_object);
    let src_entries = fs::read_dir(&sru_src_dir)
        .map_err(|e| SrumReadError::Unavailable(format!("Reading VSS SRU folder failed: {e}")))?;

    for entry in src_entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy().to_ascii_lowercase();
        if name_str == "srudb.dat"
            || name_str.starts_with("sru")
                && (name_str.ends_with(".log")
                    || name_str.ends_with(".chk")
                    || name_str.ends_with(".jrs"))
        {
            let _ = fs::copy(entry.path(), tmp_dir.join(name));
        }
    }

    let db_copy = tmp_dir.join("SRUDB.dat");
    if !db_copy.exists() {
        return Err(SrumReadError::Unavailable(
            "SRUDB.dat not found in VSS snapshot".to_string(),
        ));
    }

    // Soft-recover / replay uncommitted ESE logs strictly against the isolated temp copy (/d).
    let _ = Command::new("esentutl.exe")
        .args(["/r", "SRU", "/d", "/i"])
        .current_dir(&tmp_dir)
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    let rows = parse_srum_ese_file(&db_copy).map_err(SrumReadError::Unavailable)?;
    let count = rows.len();
    db.upsert_app_daily(&rows)
        .map_err(SrumReadError::Unavailable)?;
    Ok(count)
}

fn parse_srum_ese_file(db_path: &Path) -> Result<Vec<(String, String, String, String, u64, u64)>, String> {
    let page_size = read_ese_page_size(db_path);
    let inst_name = to_wide(&format!("NetSpeedSrum_{}", std::process::id()));
    let mut instance = JET_INSTANCE::default();
    let err = unsafe { JetCreateInstanceW(&mut instance, Some(inst_name.as_ptr())) };
    if err < 0 {
        return Err(format!("JetCreateInstanceW failed: {err}"));
    }
    let _inst_guard = JetInstanceGuard(instance);

    let err_ps = unsafe {
        JetSetSystemParameterW(
            Some(&mut instance),
            None,
            JET_paramDatabasePageSize,
            Some(JET_API_PTR(page_size as usize)),
            None,
        )
    };
    if err_ps < 0 {
        return Err(format!("JetSetSystemParameterW(PageSize) failed: {err_ps}"));
    }
    let off_w = to_wide("off");
    let _ = unsafe {
        JetSetSystemParameterW(
            Some(&mut instance),
            None,
            JET_paramRecovery,
            None,
            Some(off_w.as_ptr()),
        )
    };

    let err_init = unsafe { JetInit(Some(&mut instance)) };
    if err_init < 0 {
        return Err(format!("JetInit failed: {err_init}"));
    }

    let mut sesid = JET_SESID::default();
    let err_ses = unsafe { JetBeginSessionW(instance, &mut sesid, None, None) };
    if err_ses < 0 {
        return Err(format!("JetBeginSessionW failed: {err_ses}"));
    }
    let _ses_guard = JetSessionGuard(sesid);

    let db_w = to_wide(&db_path.to_string_lossy());
    let err_att = unsafe { JetAttachDatabaseW(sesid, db_w.as_ptr(), JET_bitDbReadOnly) };
    if err_att < 0 {
        return Err(format!("JetAttachDatabaseW failed: {err_att}"));
    }

    let mut dbid = 0u32;
    let err_open = unsafe { JetOpenDatabaseW(sesid, db_w.as_ptr(), None, &mut dbid, JET_bitDbReadOnly) };
    if err_open < 0 {
        return Err(format!("JetOpenDatabaseW failed: {err_open}"));
    }
    let _db_guard = JetDbGuard(sesid, dbid);

    // 1. Read SruDbIdMapTable: IdIndex -> (raw_key, display_name, exe_path)
    let mut id_map: HashMap<i64, (String, String, String)> = HashMap::new();
    let id_table_w = to_wide("SruDbIdMapTable");
    let mut id_table = JET_TABLEID::default();
    if unsafe {
        JetOpenTableW(
            sesid,
            dbid,
            id_table_w.as_ptr(),
            None,
            0,
            JET_bitTableReadOnly,
            &mut id_table,
        )
    } >= 0
    {
        let _id_guard = JetTableGuard(sesid, id_table);
        if let (Ok(col_idx), Ok(col_blob)) = (
            jet_col_def(sesid, id_table, "IdIndex"),
            jet_col_def(sesid, id_table, "IdBlob"),
        ) {
            let mut mv = unsafe { JetMove(sesid, id_table, JET_MoveFirst as i32, 0) };
            while mv >= 0 {
                if let Some(id_val) = jet_get_i64(sesid, id_table, &col_idx) {
                    if let Some(blob) = jet_get_bytes(sesid, id_table, col_blob.columnid) {
                        id_map.insert(id_val, decode_id_blob(&blob));
                    }
                }
                mv = unsafe { JetMove(sesid, id_table, JET_MOVE_NEXT, 0) };
            }
        }
    }

    // 2. Read Network Data Usage Monitor table {973F5D5C-1D90-4944-BE8E-24B94231A174}
    let data_table_w = to_wide(SRUM_NET_DATA_TABLE);
    let mut data_table = JET_TABLEID::default();
    let err_dt = unsafe {
        JetOpenTableW(
            sesid,
            dbid,
            data_table_w.as_ptr(),
            None,
            0,
            JET_bitTableReadOnly,
            &mut data_table,
        )
    };
    if err_dt < 0 {
        return Err(format!("JetOpenTableW({SRUM_NET_DATA_TABLE}) failed: {err_dt}"));
    }
    let _data_guard = JetTableGuard(sesid, data_table);

    let col_ts = jet_col_def(sesid, data_table, "TimeStamp")?;
    let col_app = jet_col_def(sesid, data_table, "AppId")?;
    let col_rx = jet_col_def(sesid, data_table, "BytesRecvd")?;
    let col_tx = jet_col_def(sesid, data_table, "BytesSent")?;

    let cutoff = Local::now().date_naive() - Duration::days(30);
    let mut agg: HashMap<(String, String), (String, String, u64, u64)> = HashMap::new();

    let mut mv = unsafe { JetMove(sesid, data_table, JET_MoveFirst as i32, 0) };
    while mv >= 0 {
        if let (Some(ts_raw), Some(app_id)) = (
            jet_get_bytes(sesid, data_table, col_ts.columnid),
            jet_get_i64(sesid, data_table, &col_app),
        ) {
            if let Some(day) = parse_srum_timestamp(col_ts.coltyp, &ts_raw) {
                if day >= cutoff {
                    let rx = jet_get_i64(sesid, data_table, &col_rx).unwrap_or(0).max(0) as u64;
                    let tx = jet_get_i64(sesid, data_table, &col_tx).unwrap_or(0).max(0) as u64;
                    if rx > 0 || tx > 0 {
                        let (app_key, disp, path) = id_map
                            .get(&app_id)
                            .cloned()
                            .unwrap_or_else(|| (format!("app_{app_id}"), format!("App {app_id}"), String::new()));
                        if !app_key.is_empty() {
                            let ds = day.format("%Y-%m-%d").to_string();
                            let entry = agg.entry((ds, app_key)).or_insert((disp, path, 0, 0));
                            entry.2 = entry.2.saturating_add(rx);
                            entry.3 = entry.3.saturating_add(tx);
                        }
                    }
                }
            }
        }
        mv = unsafe { JetMove(sesid, data_table, JET_MOVE_NEXT, 0) };
    }
    if mv != JET_errNoCurrentRecord && mv < 0 {
        return Err(format!("JetMove ended with error: {mv}"));
    }

    Ok(agg
        .into_iter()
        .map(|((date, app_id_key), (disp, path, rx, tx))| (date, app_id_key, disp, path, rx, tx))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_elevated_short_circuits_cleanly_without_error_if_standard_user() {
        if !is_process_elevated() {
            let tmp = std::env::temp_dir().join(format!(
                "netspeed_srum_test_{}.db",
                std::process::id()
            ));
            let db = WindowsUsageDb::open(&tmp).unwrap();
            let res = sync_srum_per_app_usage(&db);
            assert_eq!(res, Err(SrumReadError::ElevationRequired));
            drop(db);
            let _ = fs::remove_file(&tmp);
        }
    }

    #[test]
    fn decodes_utf16_srum_app_blob() {
        let wide: Vec<u8> = r"\Device\HarddiskVolume3\Program Files\Google\Chrome\Application\chrome.exe"
            .encode_utf16()
            .chain(Some(0))
            .flat_map(|u| u.to_le_bytes())
            .collect();
        let (key, disp, _) = decode_id_blob(&wide);
        assert!(key.ends_with("chrome.exe"));
        assert_eq!(disp, "Google Chrome");
    }
}
