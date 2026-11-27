use crate::config::{DateFormat, TimeFormat};
use crate::db::UsageViewResult;
use crate::format::format_timestamp;
use chrono::Local;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;

fn csv_escape(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}

/// Exports the active Data Usage view (`App Tracker` or `Windows Tracker`) to a CSV file,
/// applying the user's configured `DateFormat` and `TimeFormat`.
pub fn export_usage_report_csv(
    title: &str,
    view: &UsageViewResult,
    date_fmt: DateFormat,
    time_fmt: TimeFormat,
    path: &Path,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut f = File::create(path).map_err(|e| e.to_string())?;
    let exported_at = format_timestamp(Local::now().timestamp(), date_fmt, time_fmt);

    writeln!(
        f,
        "NetSpeedDash Report,{},Exported,{}",
        csv_escape(title),
        csv_escape(&exported_at)
    )
    .map_err(|e| e.to_string())?;
    writeln!(
        f,
        "Total Download (Bytes),{},Total Upload (Bytes),{},Combined (Bytes),{}",
        view.total_received,
        view.total_sent,
        view.total_received.saturating_add(view.total_sent)
    )
    .map_err(|e| e.to_string())?;
    writeln!(f).map_err(|e| e.to_string())?;
    writeln!(f, "Period,Download (Bytes),Upload (Bytes),Total (Bytes)").map_err(|e| e.to_string())?;

    for b in &view.buckets {
        writeln!(
            f,
            "{},{},{},{}",
            csv_escape(&b.label),
            b.bytes_received,
            b.bytes_sent,
            b.bytes_received.saturating_add(b.bytes_sent)
        )
        .map_err(|e| e.to_string())?;
    }

    writeln!(f).map_err(|e| e.to_string())?;
    writeln!(
        f,
        "Wi-Fi Profile / Network,Connected,Signal Bars,Link Mbps,Download (Bytes),Upload (Bytes),Total (Bytes)"
    )
    .map_err(|e| e.to_string())?;

    for p in &view.profiles {
        writeln!(
            f,
            "{},{},{},{:.0},{},{},{}",
            csv_escape(&p.profile_name),
            p.is_connected,
            p.signal_bars,
            p.link_speed_mbps,
            p.bytes_received,
            p.bytes_sent,
            p.bytes_received.saturating_add(p.bytes_sent)
        )
        .map_err(|e| e.to_string())?;
    }

    Ok(())
}
