use crate::config::{DateFormat, RgbaColor, TaskbarAppearance, TimeFormat, UnitMode};
use chrono::{Datelike, Local, NaiveDate, TimeZone, Timelike, Weekday};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormattedSpeed {
    pub value: String,
    pub unit: String,
}

impl FormattedSpeed {
    pub fn compact(&self) -> String {
        if self.unit.is_empty() {
            self.value.clone()
        } else {
            format!("{} {}", self.value, self.unit)
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SpeedFormatOptions {
    pub mode: UnitMode,
    pub decimals: u8,
    pub show_idle_lt_point_one: bool,
    pub hide_kbps: bool,
    pub show_raw_bytes: bool,
    pub hide_kbytes: bool,
    pub short_unit_labels: bool,
    pub hide_unit_suffix: bool,
}

impl Default for SpeedFormatOptions {
    fn default() -> Self {
        Self {
            mode: UnitMode::AutoBits,
            decimals: 1,
            show_idle_lt_point_one: false,
            hide_kbps: false,
            show_raw_bytes: false,
            hide_kbytes: false,
            short_unit_labels: false,
            hide_unit_suffix: false,
        }
    }
}

impl SpeedFormatOptions {
    pub fn from_config(cfg: &crate::config::AppConfig) -> Self {
        Self {
            mode: cfg.unit_mode,
            decimals: cfg.decimal_precision,
            show_idle_lt_point_one: cfg.show_idle_lt_point_one,
            hide_kbps: cfg.taskbar.hide_kbps,
            show_raw_bytes: cfg.taskbar.show_raw_bytes && !cfg.taskbar.hide_kbytes,
            hide_kbytes: cfg.taskbar.hide_kbytes,
            short_unit_labels: cfg.taskbar.short_unit_labels,
            hide_unit_suffix: cfg.taskbar.hide_unit_suffix,
        }
    }
}

/// Single source of truth for speed-based color coding across both `--bar` Direct2D rendering
/// and the Appearance sticky Preview widget.
pub fn speed_color_for_bps(bps: f64, tb: &TaskbarAppearance, fallback: RgbaColor) -> RgbaColor {
    if !tb.enable_color_coding {
        return fallback;
    }
    let mbps = (bps.max(0.0) * 8.0) / 1_000_000.0;
    let low = tb.speed_low_mbps.max(0.05);
    let high = tb.speed_high_mbps.max(low + 0.1);
    if mbps >= high {
        tb.color_high
    } else if mbps >= low {
        tb.color_medium
    } else {
        tb.color_low
    }
}

pub fn format_speed(
    bytes_per_sec: f64,
    mode: UnitMode,
    decimals: u8,
    show_idle_lt_point_one: bool,
) -> FormattedSpeed {
    format_speed_with_options(
        bytes_per_sec,
        SpeedFormatOptions {
            mode,
            decimals,
            show_idle_lt_point_one,
            ..Default::default()
        },
    )
}

pub fn format_speed_with_options(bytes_per_sec: f64, opts: SpeedFormatOptions) -> FormattedSpeed {
    let bps = bytes_per_sec.max(0.0);
    let prec = (opts.decimals as usize).min(2);

    let (raw_val, long_unit) = match opts.mode {
        UnitMode::AutoBits => {
            // NEVER display raw `bps`; floor at Kbps and promote cleanly to Mbps at 100+ Kbps
            // (or 1000+ Kbps when `prec == 0` so integer rounding never shows `0 Mbps` at 200 Kbps).
            let bits = bps * 8.0;
            let kbps = bits / 1_000.0;
            let mbps = bits / 1_000_000.0;
            let gbps = bits / 1_000_000_000.0;
            let kbps_promo = if prec == 0 { 1_000.0 } else { 100.0 };
            if opts.hide_kbps {
                if gbps >= 1.0 {
                    (gbps, "Gbps")
                } else {
                    (mbps, "Mbps")
                }
            } else if gbps >= 1.0 {
                (gbps, "Gbps")
            } else if kbps >= kbps_promo {
                (mbps, "Mbps")
            } else {
                (kbps, "Kbps")
            }
        }
        UnitMode::AutoBytes => {
            const KB: f64 = 1024.0;
            const MB: f64 = 1024.0 * 1024.0;
            const GB: f64 = 1024.0 * 1024.0 * 1024.0;
            // Symmetrical with AutoBits: promote KB/s -> MB/s at 100+ KB/s (~0.1 MB/s) when
            // decimal places >= 1 so AutoBytes stays <= 2 integer digits (0.0..99.9) without jitter!
            let mb_promo = if prec == 0 { MB } else { 100.0 * KB };
            if opts.hide_kbytes {
                if bps >= GB {
                    (bps / GB, "GB/s")
                } else {
                    (bps / MB, "MB/s")
                }
            } else if opts.show_raw_bytes {
                if bps >= GB {
                    (bps / GB, "GB/s")
                } else if bps >= mb_promo {
                    (bps / MB, "MB/s")
                } else if bps >= KB {
                    (bps / KB, "KB/s")
                } else {
                    (bps, "B/s")
                }
            } else if bps >= GB {
                (bps / GB, "GB/s")
            } else if bps >= mb_promo {
                (bps / MB, "MB/s")
            } else {
                (bps / KB, "KB/s")
            }
        }
        UnitMode::FixedKbps => ((bps * 8.0) / 1_000.0, "Kbps"),
        UnitMode::FixedMbps => ((bps * 8.0) / 1_000_000.0, "Mbps"),
        UnitMode::FixedKBps => (bps / 1024.0, "KB/s"),
        UnitMode::FixedMBps => (bps / (1024.0 * 1024.0), "MB/s"),
    };

    // Exact 0 B/s ALWAYS formats cleanly as `0.0`; `<0.1` appears ONLY for tiny non-zero traffic.
    let is_tiny_nonzero =
        opts.show_idle_lt_point_one && long_unit != "B/s" && bps > 0.0 && raw_val < 0.1;

    let value = if is_tiny_nonzero {
        "<0.1".to_string()
    } else if long_unit == "bps" || long_unit == "B/s" {
        format!("{:.0}", raw_val)
    } else {
        format!("{:.*}", prec, raw_val)
    };

    let unit = if opts.hide_unit_suffix {
        String::new()
    } else if opts.short_unit_labels {
        short_unit_label(long_unit).to_string()
    } else {
        long_unit.to_string()
    };

    FormattedSpeed { value, unit }
}

fn short_unit_label(unit: &str) -> &str {
    match unit {
        "Gbps" => "Gb",
        "Mbps" => "Mb",
        "Kbps" => "Kb",
        "bps" => "b",
        "GB/s" => "GB",
        "MB/s" => "MB",
        "KB/s" => "KB",
        "B/s" => "B",
        other => other,
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    const TB: f64 = 1024.0 * 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= TB {
        format!("{:.2} TB", b / TB)
    } else if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

pub fn format_bytes_split(bytes: u64) -> (String, String) {
    let s = format_bytes(bytes);
    match s.split_once(' ') {
        Some((v, u)) => (v.to_string(), u.to_string()),
        None => (s, String::new()),
    }
}

/// Computes a clean, human-rounded Y-axis ceiling divisible cleanly into 3 equal intervals:
/// `[0, step, 2*step, 3*step]` (e.g. `["0", "5 GB", "10 GB", "15 GB"]`).
pub fn nice_byte_ticks(max_bytes: u64) -> (f64, [String; 4]) {
    if max_bytes == 0 {
        return (
            3.0 * 1024.0 * 1024.0,
            [
                "0".to_string(),
                "1 MB".to_string(),
                "2 MB".to_string(),
                "3 MB".to_string(),
            ],
        );
    }

    const UNITS: &[(f64, &str)] = &[
        (1024.0 * 1024.0 * 1024.0 * 1024.0, "TB"),
        (1024.0 * 1024.0 * 1024.0, "GB"),
        (1024.0 * 1024.0, "MB"),
        (1024.0, "KB"),
        (1.0, "B"),
    ];
    const UNIT_STEPS: &[f64] = &[
        0.5, 1.0, 2.0, 2.5, 3.0, 4.0, 5.0, 6.0, 8.0, 10.0, 15.0, 20.0, 25.0, 30.0, 40.0, 50.0,
        60.0, 75.0, 100.0, 125.0, 150.0, 200.0, 250.0, 300.0, 400.0, 500.0, 750.0,
    ];
    const BYTE_STEPS: &[f64] = &[
        1.0, 2.0, 5.0, 10.0, 20.0, 50.0, 100.0, 200.0, 250.0, 500.0,
    ];

    let max_f = max_bytes as f64;
    let mut chosen_unit = (1.0, "B");
    for &(u, suffix) in UNITS {
        if max_f >= 1.2 * u || suffix == "B" {
            chosen_unit = (u, suffix);
            break;
        }
    }

    let (unit_scale, suffix) = chosen_unit;
    let needed_step = max_f / (3.0 * unit_scale);
    let step_table = if suffix == "B" { BYTE_STEPS } else { UNIT_STEPS };
    let step = step_table
        .iter()
        .copied()
        .find(|&s| s >= needed_step)
        .unwrap_or_else(|| (needed_step / 100.0).ceil() * 100.0);

    let format_tick = |mult: f64| -> String {
        if mult == 0.0 {
            return "0".to_string();
        }
        let val = mult * step;
        if (val - val.round()).abs() < 1e-6 {
            format!("{} {suffix}", val.round() as u64)
        } else {
            format!("{val:.1} {suffix}")
        }
    };

    let ceiling = (3.0 * step * unit_scale).max(max_f);
    (
        ceiling,
        [
            "0".to_string(),
            format_tick(1.0),
            format_tick(2.0),
            format_tick(3.0),
        ],
    )
}

pub fn format_time_hm(hour: u32, minute: u32, fmt: TimeFormat) -> String {
    let h = hour % 24;
    let m = minute % 60;
    match fmt {
        TimeFormat::Hour24 => format!("{h:02}:{m:02}"),
        TimeFormat::Hour12 => {
            let ampm = if h < 12 { "AM" } else { "PM" };
            let h12 = match h % 12 {
                0 => 12,
                x => x,
            };
            format!("{h12}:{m:02} {ampm}")
        }
    }
}

pub fn format_hour_short(hour: u32, fmt: TimeFormat) -> String {
    let h = hour % 24;
    match fmt {
        TimeFormat::Hour24 => format!("{h:02}"),
        TimeFormat::Hour12 => match h {
            0 => "12a".to_string(),
            1..=11 => format!("{h}a"),
            12 => "12p".to_string(),
            _ => format!("{}p", h - 12),
        },
    }
}

pub fn format_hour_range(hour: u32, fmt: TimeFormat) -> String {
    let start_h = hour % 24;
    let end_h = (hour + 1) % 24;
    format!(
        "{}–{}",
        format_time_hm(start_h, 0, fmt),
        format_time_hm(end_h, 0, fmt)
    )
}

fn read_windows_short_date_pattern() -> Option<String> {
    use windows::core::w;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE,
        REG_SZ, REG_VALUE_TYPE,
    };
    let mut hkey = HKEY::default();
    if unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Control Panel\\International"),
            Some(0),
            KEY_QUERY_VALUE,
            &mut hkey,
        )
    }
    .is_err()
        || hkey.is_invalid()
    {
        return None;
    }
    struct KeyGuard(HKEY);
    impl Drop for KeyGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                let _ = unsafe { RegCloseKey(self.0) };
            }
        }
    }
    let _guard = KeyGuard(hkey);
    let mut buf = [0u16; 64];
    let mut size = (buf.len() * 2) as u32;
    let mut kind = REG_VALUE_TYPE::default();
    if unsafe {
        RegQueryValueExW(
            hkey,
            w!("sShortDate"),
            None,
            Some(&mut kind),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut size),
        )
    }
    .is_ok()
        && kind == REG_SZ
    {
        let u16_len = (size as usize / 2).min(buf.len());
        let end = buf[..u16_len]
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(u16_len);
        let pat = String::from_utf16_lossy(&buf[..end]).trim().to_string();
        if !pat.is_empty() {
            return Some(pat);
        }
    }
    None
}

fn short_weekday_name(wd: Weekday) -> &'static str {
    match wd {
        Weekday::Mon => "Mon",
        Weekday::Tue => "Tue",
        Weekday::Wed => "Wed",
        Weekday::Thu => "Thu",
        Weekday::Fri => "Fri",
        Weekday::Sat => "Sat",
        Weekday::Sun => "Sun",
    }
}

fn full_weekday_name(wd: Weekday) -> &'static str {
    match wd {
        Weekday::Mon => "Monday",
        Weekday::Tue => "Tuesday",
        Weekday::Wed => "Wednesday",
        Weekday::Thu => "Thursday",
        Weekday::Fri => "Friday",
        Weekday::Sat => "Saturday",
        Weekday::Sun => "Sunday",
    }
}

fn short_month_name(month: u32) -> &'static str {
    match month {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        _ => "Dec",
    }
}

fn full_month_name(month: u32) -> &'static str {
    match month {
        1 => "January",
        2 => "February",
        3 => "March",
        4 => "April",
        5 => "May",
        6 => "June",
        7 => "July",
        8 => "August",
        9 => "September",
        10 => "October",
        11 => "November",
        _ => "December",
    }
}

/// Crash-proof single-pass lexer for Windows `Control Panel\International\sShortDate` patterns.
/// Supports quoted literals (`'de'`, escaped `''`), `d`/`dd`/`ddd`/`dddd`, `M`/`MM`/`MMM`/`MMMM`,
/// `y`/`yy`/`yyyy`, skips era tokens (`g`/`gg`), and preserves arbitrary ASCII & Unicode/CJK
/// separators (`年`, `月`, `日`, `.`, `/`, `-`, `%`) without ever calling `chrono::format` on user strings.
pub fn format_date_by_win_pattern(date: NaiveDate, pat: &str) -> String {
    let mut out = String::with_capacity(pat.len() + 16);
    let chars: Vec<char> = pat.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        let ch = chars[i];
        if ch == '\'' {
            // Quoted literal; consecutive '' emits a literal apostrophe
            i += 1;
            if i < chars.len() && chars[i] == '\'' {
                out.push('\'');
                i += 1;
                continue;
            }
            while i < chars.len() {
                if chars[i] == '\'' {
                    if i + 1 < chars.len() && chars[i + 1] == '\'' {
                        out.push('\'');
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    out.push(chars[i]);
                    i += 1;
                }
            }
            continue;
        }

        if matches!(ch, 'd' | 'M' | 'y' | 'g') {
            let mut count = 1usize;
            while i + count < chars.len() && chars[i + count] == ch {
                count += 1;
            }
            match ch {
                'd' => match count {
                    1 => out.push_str(&date.day().to_string()),
                    2 => out.push_str(&format!("{:02}", date.day())),
                    3 => out.push_str(short_weekday_name(date.weekday())),
                    _ => out.push_str(full_weekday_name(date.weekday())),
                },
                'M' => match count {
                    1 => out.push_str(&date.month().to_string()),
                    2 => out.push_str(&format!("{:02}", date.month())),
                    3 => out.push_str(short_month_name(date.month())),
                    _ => out.push_str(full_month_name(date.month())),
                },
                'y' => match count {
                    1 => out.push_str(&(date.year().rem_euclid(100)).to_string()),
                    2 => out.push_str(&format!("{:02}", date.year().rem_euclid(100))),
                    _ => out.push_str(&format!("{:04}", date.year())),
                },
                'g' => {
                    // Skip Windows era designator (g / gg) safely so raw tokens never leak
                }
                _ => {}
            }
            i += count;
        } else {
            out.push(ch);
            i += 1;
        }
    }

    let trimmed = out.trim();
    if trimmed.is_empty() {
        format!("{:02}-{:02}-{:04}", date.day(), date.month(), date.year())
    } else {
        trimmed.to_string()
    }
}

pub fn format_date(date: NaiveDate, fmt: DateFormat) -> String {
    match fmt {
        DateFormat::DmyDash => format!("{:02}-{:02}-{:04}", date.day(), date.month(), date.year()),
        DateFormat::MdyDash => format!("{:02}-{:02}-{:04}", date.month(), date.day(), date.year()),
        DateFormat::YmdDash => format!("{:04}-{:02}-{:02}", date.year(), date.month(), date.day()),
        DateFormat::DmySlash => format!("{:02}/{:02}/{:04}", date.day(), date.month(), date.year()),
        DateFormat::MdySlash => format!("{:02}/{:02}/{:04}", date.month(), date.day(), date.year()),
        DateFormat::DmyDot => format!("{:02}.{:02}.{:04}", date.day(), date.month(), date.year()),
        DateFormat::SystemRegional => {
            if let Some(pat) = read_windows_short_date_pattern() {
                format_date_by_win_pattern(date, &pat)
            } else {
                format!("{:02}-{:02}-{:04}", date.day(), date.month(), date.year())
            }
        }
    }
}

pub fn format_timestamp(ts: i64, date_fmt: DateFormat, time_fmt: TimeFormat) -> String {
    let dt = Local
        .timestamp_opt(ts, 0)
        .single()
        .unwrap_or_else(Local::now);
    format!(
        "{} {}",
        format_date(dt.date_naive(), date_fmt),
        format_time_hm(dt.hour(), dt.minute(), time_fmt)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_six_unit_modes_convert_accurately() {
        let bps = 125_000.0;

        let auto_bits = format_speed(bps, UnitMode::AutoBits, 1, false);
        assert_eq!(auto_bits.compact(), "1.0 Mbps");

        let auto_bytes = format_speed(5.0 * 1024.0 * 1024.0, UnitMode::AutoBytes, 1, false);
        assert_eq!(auto_bytes.compact(), "5.0 MB/s");

        let auto_bytes_512 = format_speed(512.0, UnitMode::AutoBytes, 1, false);
        assert_eq!(auto_bytes_512.compact(), "0.5 KB/s");

        let fixed_kbps = format_speed(bps, UnitMode::FixedKbps, 0, false);
        assert_eq!(fixed_kbps.compact(), "1000 Kbps");

        let fixed_mbps = format_speed(bps, UnitMode::FixedMbps, 1, false);
        assert_eq!(fixed_mbps.compact(), "1.0 Mbps");

        let fixed_kbs = format_speed(1024.0 * 10.0, UnitMode::FixedKBps, 1, false);
        assert_eq!(fixed_kbs.compact(), "10.0 KB/s");

        let fixed_mbs = format_speed(2.5 * 1024.0 * 1024.0, UnitMode::FixedMBps, 2, false);
        assert_eq!(fixed_mbs.compact(), "2.50 MB/s");
    }

    #[test]
    fn auto_bits_rules_never_show_raw_bps_and_respect_hide_kbps() {
        let default_bits = SpeedFormatOptions {
            mode: UnitMode::AutoBits,
            decimals: 1,
            ..Default::default()
        };
        // Exact zero displays 0.0 Kbps (never bps!)
        assert_eq!(format_speed_with_options(0.0, default_bits).compact(), "0.0 Kbps");
        // Tiny traffic under 100 Kbps displays Kbps (never bps!)
        assert_eq!(format_speed_with_options(75.0, default_bits).compact(), "0.6 Kbps");
        assert_eq!(format_speed_with_options(5_000.0, default_bits).compact(), "40.0 Kbps");
        // >= 100 Kbps promotes to Mbps
        assert_eq!(format_speed_with_options(25_000.0, default_bits).compact(), "0.2 Mbps");
        assert_eq!(format_speed_with_options(1_550_000.0, default_bits).compact(), "12.4 Mbps");
        // >= 1000 Mbps promotes to Gbps
        assert_eq!(format_speed_with_options(150_000_000.0, default_bits).compact(), "1.2 Gbps");

        // Hide Kbps ON -> always Mbps (or Gbps >= 1000 Mbps)
        let hide_kbps = SpeedFormatOptions {
            hide_kbps: true,
            ..default_bits
        };
        assert_eq!(format_speed_with_options(0.0, hide_kbps).compact(), "0.0 Mbps");
        assert_eq!(format_speed_with_options(50_000.0, hide_kbps).compact(), "0.4 Mbps");
        assert_eq!(format_speed_with_options(1_550_000.0, hide_kbps).compact(), "12.4 Mbps");
        assert_eq!(format_speed_with_options(150_000_000.0, hide_kbps).compact(), "1.2 Gbps");
    }

    #[test]
    fn auto_bytes_rules_default_floor_show_raw_bytes_and_hide_kbytes() {
        let default_bytes = SpeedFormatOptions {
            mode: UnitMode::AutoBytes,
            decimals: 1,
            ..Default::default()
        };
        // Default floors at KB/s (never raw B/s) and promotes cleanly to MB/s at >= 100 KB/s (~0.1 MB/s)
        assert_eq!(format_speed_with_options(0.0, default_bytes).compact(), "0.0 KB/s");
        assert_eq!(format_speed_with_options(512.0, default_bytes).compact(), "0.5 KB/s");
        assert_eq!(format_speed_with_options(99.0 * 1024.0, default_bytes).compact(), "99.0 KB/s");
        assert_eq!(format_speed_with_options(256.0 * 1024.0, default_bytes).compact(), "0.2 MB/s");
        assert_eq!(
            format_speed_with_options(3.0 * 1024.0 * 1024.0, default_bytes).compact(),
            "3.0 MB/s"
        );
        // With 0 decimal places, 256 KB/s stays in KB/s instead of rounding to 0 MB/s!
        let zero_dec_bytes = SpeedFormatOptions {
            decimals: 0,
            ..default_bytes
        };
        assert_eq!(
            format_speed_with_options(256.0 * 1024.0, zero_dec_bytes).compact(),
            "256 KB/s"
        );
        assert_eq!(
            format_speed_with_options(2.0 * 1024.0 * 1024.0 * 1024.0, default_bytes).compact(),
            "2.0 GB/s"
        );

        // Show raw bytes (B/s) ON -> shows B/s below 1 KB/s
        let with_raw = SpeedFormatOptions {
            show_raw_bytes: true,
            ..default_bytes
        };
        assert_eq!(format_speed_with_options(0.0, with_raw).compact(), "0 B/s");
        assert_eq!(format_speed_with_options(512.0, with_raw).compact(), "512 B/s");
        assert_eq!(format_speed_with_options(2048.0, with_raw).compact(), "2.0 KB/s");

        // Hide KB/s ON -> always MB/s (or GB/s)
        let hide_kb = SpeedFormatOptions {
            hide_kbytes: true,
            decimals: 2,
            ..default_bytes
        };
        assert_eq!(format_speed_with_options(0.0, hide_kb).compact(), "0.00 MB/s");
        assert_eq!(
            format_speed_with_options(512.0 * 1024.0, hide_kb).compact(),
            "0.50 MB/s"
        );
    }

    #[test]
    fn idle_lt_point_one_only_applies_to_tiny_nonzero_traffic() {
        let bits_lt01 = SpeedFormatOptions {
            mode: UnitMode::AutoBits,
            decimals: 1,
            show_idle_lt_point_one: true,
            hide_kbps: true,
            ..Default::default()
        };
        // Exact 0 B/s MUST show 0.0 even when <0.1 idle threshold is ON
        assert_eq!(format_speed_with_options(0.0, bits_lt01).compact(), "0.0 Mbps");
        // Tiny non-zero traffic (< 0.1 Mbps) MUST show <0.1 Mbps
        assert_eq!(format_speed_with_options(1_000.0, bits_lt01).compact(), "<0.1 Mbps");

        // When OFF, shows numeric 0.0 for both 0 and 0.008 Mbps
        let bits_off = SpeedFormatOptions {
            show_idle_lt_point_one: false,
            ..bits_lt01
        };
        assert_eq!(format_speed_with_options(0.0, bits_off).compact(), "0.0 Mbps");
        assert_eq!(format_speed_with_options(1_000.0, bits_off).compact(), "0.0 Mbps");

        // Same exact 0.0 invariant for AutoBytes and Fixed modes
        let bytes_lt01 = SpeedFormatOptions {
            mode: UnitMode::AutoBytes,
            decimals: 1,
            show_idle_lt_point_one: true,
            ..Default::default()
        };
        assert_eq!(format_speed_with_options(0.0, bytes_lt01).compact(), "0.0 KB/s");
        assert_eq!(format_speed_with_options(50.0, bytes_lt01).compact(), "<0.1 KB/s");
    }

    #[test]
    fn speed_color_tiers_select_low_medium_and_high_accurately() {
        let mut tb = TaskbarAppearance::default();
        tb.speed_low_mbps = 1.0;
        tb.speed_high_mbps = 20.0;
        let fallback = RgbaColor::rgb(200, 200, 200);

        // Disabled -> always returns fallback
        tb.enable_color_coding = false;
        assert_eq!(speed_color_for_bps(50_000_000.0, &tb, fallback), fallback);

        // Enabled -> checks Low (< 1 Mbps), Medium (1..20 Mbps), High (>= 20 Mbps)
        tb.enable_color_coding = true;
        assert_eq!(speed_color_for_bps(50_000.0, &tb, fallback), tb.color_low); // 0.4 Mbps
        assert_eq!(speed_color_for_bps(1_250_000.0, &tb, fallback), tb.color_medium); // 10 Mbps
        assert_eq!(speed_color_for_bps(3_000_000.0, &tb, fallback), tb.color_high); // 24 Mbps
    }

    #[test]
    fn short_labels_and_hide_unit_suffix_work() {
        let opts = SpeedFormatOptions {
            mode: UnitMode::AutoBits,
            decimals: 1,
            show_idle_lt_point_one: true,
            hide_kbps: true,
            short_unit_labels: true,
            hide_unit_suffix: false,
            ..Default::default()
        };
        assert_eq!(format_speed_with_options(1_550_000.0, opts).compact(), "12.4 Mb");
        assert_eq!(format_speed_with_options(1_000.0, opts).compact(), "<0.1 Mb");

        let no_idle_mega = SpeedFormatOptions {
            show_idle_lt_point_one: false,
            decimals: 2,
            ..opts
        };
        assert_eq!(format_speed_with_options(50_000.0, no_idle_mega).compact(), "0.40 Mb");

        let hidden_suffix = SpeedFormatOptions {
            hide_unit_suffix: true,
            ..opts
        };
        assert_eq!(format_speed_with_options(1_550_000.0, hidden_suffix).compact(), "12.4");

        let bytes_short = SpeedFormatOptions {
            mode: UnitMode::FixedMBps,
            decimals: 1,
            short_unit_labels: true,
            ..Default::default()
        };
        assert_eq!(
            format_speed_with_options(2.0 * 1024.0 * 1024.0, bytes_short).compact(),
            "2.0 MB"
        );
    }

    #[test]
    fn bytes_and_nice_ticks_formatting() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MB");
        assert_eq!(format_bytes(10 * 1024 * 1024 * 1024), "10.00 GB");

        let (_ceil, ticks) = nice_byte_ticks(13_820_000_000);
        assert_eq!(ticks, ["0", "5 GB", "10 GB", "15 GB"]);
    }

    #[test]
    fn date_and_time_formats_render_correctly() {
        let d = NaiveDate::from_ymd_opt(2026, 11, 25).unwrap();
        assert_eq!(format_date(d, DateFormat::DmyDash), "25-11-2026");
        assert_eq!(format_date(d, DateFormat::MdyDash), "11-25-2026");
        assert_eq!(format_date(d, DateFormat::YmdDash), "2026-11-25");
        assert_eq!(format_date(d, DateFormat::DmySlash), "25/11/2026");
        assert_eq!(format_date(d, DateFormat::MdySlash), "11/25/2026");
        assert_eq!(format_date(d, DateFormat::DmyDot), "25.11.2026");

        assert_eq!(format_time_hm(0, 5, TimeFormat::Hour24), "00:05");
        assert_eq!(format_time_hm(0, 5, TimeFormat::Hour12), "12:05 AM");
        assert_eq!(format_time_hm(17, 42, TimeFormat::Hour24), "17:42");
        assert_eq!(format_time_hm(17, 42, TimeFormat::Hour12), "5:42 PM");

        assert_eq!(format_hour_short(0, TimeFormat::Hour24), "00");
        assert_eq!(format_hour_short(0, TimeFormat::Hour12), "12a");
        assert_eq!(format_hour_short(13, TimeFormat::Hour12), "1p");
        assert_eq!(format_hour_short(23, TimeFormat::Hour24), "23");
    }

    #[test]
    fn windows_regional_short_date_patterns_never_panic_across_locales() {
        let d = NaiveDate::from_ymd_opt(2026, 3, 5).unwrap(); // Thursday, March 5, 2026
        // en-US
        assert_eq!(format_date_by_win_pattern(d, "M/d/yyyy"), "3/5/2026");
        // en-IN
        assert_eq!(format_date_by_win_pattern(d, "dd-MM-yyyy"), "05-03-2026");
        // de-DE
        assert_eq!(format_date_by_win_pattern(d, "dd.MM.yyyy"), "05.03.2026");
        // es-ES (quoted literals like 'de' that previously broke naive .replace("d", ...))
        assert_eq!(
            format_date_by_win_pattern(d, "dd 'de' MMMM 'de' yyyy"),
            "05 de March de 2026"
        );
        assert_eq!(format_date_by_win_pattern(d, "dd/MM/yyyy"), "05/03/2026");
        // ja-JP (slash and non-ASCII CJK separators + era token)
        assert_eq!(format_date_by_win_pattern(d, "yyyy/MM/dd"), "2026/03/05");
        assert_eq!(format_date_by_win_pattern(d, "yyyy年M月d日"), "2026年3月5日");
        assert_eq!(format_date_by_win_pattern(d, "gg yyyy/MM/dd"), "2026/03/05");
        // Weekdays, short year, escaped apostrophes, and literal percent signs
        assert_eq!(
            format_date_by_win_pattern(d, "ddd, MMM d, ''yy"),
            "Thu, Mar 5, '26"
        );
        assert_eq!(
            format_date_by_win_pattern(d, "dddd dd%MM%yyyy"),
            "Thursday 05%03%2026"
        );
    }
}
