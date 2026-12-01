use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static RESOLVED_DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RgbaColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl RgbaColor {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    pub fn from_hex(hex: &str) -> Option<Self> {
        let s = hex.trim().trim_start_matches('#');
        match s.len() {
            6 => {
                let r = u8::from_str_radix(&s[0..2], 16).ok()?;
                let g = u8::from_str_radix(&s[2..4], 16).ok()?;
                let b = u8::from_str_radix(&s[4..6], 16).ok()?;
                Some(Self { r, g, b, a: 255 })
            }
            8 => {
                let r = u8::from_str_radix(&s[0..2], 16).ok()?;
                let g = u8::from_str_radix(&s[2..4], 16).ok()?;
                let b = u8::from_str_radix(&s[4..6], 16).ok()?;
                let a = u8::from_str_radix(&s[6..8], 16).ok()?;
                Some(Self { r, g, b, a })
            }
            _ => None,
        }
    }

    pub fn to_hex(self) -> String {
        if self.a == 255 {
            format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
        } else {
            format!("#{:02X}{:02X}{:02X}{:02X}", self.r, self.g, self.b, self.a)
        }
    }

    pub fn to_hex_rgba(self) -> String {
        format!("#{:02X}{:02X}{:02X}{:02X}", self.r, self.g, self.b, self.a)
    }

    pub fn with_alpha(mut self, a: u8) -> Self {
        self.a = a;
        self
    }

    pub fn scaled_alpha(self, factor: f32) -> Self {
        let a = ((self.a as f32) * factor.clamp(0.0, 1.0)).round() as u8;
        Self { a, ..self }
    }

    pub fn as_f32_tuple(self) -> (f32, f32, f32, f32) {
        (
            self.r as f32 / 255.0,
            self.g as f32 / 255.0,
            self.b as f32 / 255.0,
            self.a as f32 / 255.0,
        )
    }

    pub fn to_u32_rgba(self) -> u32 {
        ((self.r as u32) << 24)
            | ((self.g as u32) << 16)
            | ((self.b as u32) << 8)
            | (self.a as u32)
    }

    /// Relative WCAG luminance in [0.0, 1.0].
    pub fn relative_luminance(self) -> f32 {
        fn lin(c: u8) -> f32 {
            let v = c as f32 / 255.0;
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * lin(self.r) + 0.7152 * lin(self.g) + 0.0722 * lin(self.b)
    }

    pub fn contrast_ratio(self, other: Self) -> f32 {
        let l1 = self.relative_luminance();
        let l2 = other.relative_luminance();
        let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    /// Converts RGBA `(0..=255)` into HSVA `(hue 0..360, sat 0..1, val 0..1, alpha 0..1)`.
    pub fn to_hsva(self) -> (f32, f32, f32, f32) {
        let r = self.r as f32 / 255.0;
        let g = self.g as f32 / 255.0;
        let b = self.b as f32 / 255.0;
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let delta = max - min;

        let h = if delta <= 1e-6 {
            0.0
        } else if (max - r).abs() <= 1e-6 {
            60.0 * (((g - b) / delta).rem_euclid(6.0))
        } else if (max - g).abs() <= 1e-6 {
            60.0 * (((b - r) / delta) + 2.0)
        } else {
            60.0 * (((r - g) / delta) + 4.0)
        };
        let s = if max <= 1e-6 { 0.0 } else { delta / max };
        (h.rem_euclid(360.0), s, max, self.a as f32 / 255.0)
    }

    /// Builds RGBA from HSVA `(hue 0..360, sat 0..1, val 0..1, alpha 0..1)`.
    pub fn from_hsva(h: f32, s: f32, v: f32, a: f32) -> Self {
        let h = h.rem_euclid(360.0);
        let s = s.clamp(0.0, 1.0);
        let v = v.clamp(0.0, 1.0);
        let a = a.clamp(0.0, 1.0);

        let c = v * s;
        let sector = h / 60.0;
        let x = c * (1.0 - ((sector % 2.0) - 1.0).abs());
        let m = v - c;

        let (r1, g1, b1) = if sector < 1.0 {
            (c, x, 0.0)
        } else if sector < 2.0 {
            (x, c, 0.0)
        } else if sector < 3.0 {
            (0.0, c, x)
        } else if sector < 4.0 {
            (0.0, x, c)
        } else if sector < 5.0 {
            (x, 0.0, c)
        } else {
            (c, 0.0, x)
        };

        Self {
            r: ((r1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
            g: ((g1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
            b: ((b1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
            a: (a * 255.0).round().clamp(0.0, 255.0) as u8,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnitMode {
    AutoBits,
    AutoBytes,
    FixedKbps,
    FixedMbps,
    FixedKBps,
    FixedMBps,
}

impl UnitMode {
    pub fn id(self) -> &'static str {
        match self {
            Self::AutoBits => "auto_bits",
            Self::AutoBytes => "auto_bytes",
            Self::FixedKbps => "fixed_kbps",
            Self::FixedMbps => "fixed_mbps",
            Self::FixedKBps => "fixed_kbytes",
            Self::FixedMBps => "fixed_mbytes",
        }
    }

    pub fn from_id(s: &str) -> Self {
        match s {
            "auto_bytes" => Self::AutoBytes,
            "fixed_kbps" | "kbps" => Self::FixedKbps,
            "fixed_mbps" | "mbps" => Self::FixedMbps,
            "fixed_kbytes" | "kbs" => Self::FixedKBps,
            "fixed_mbytes" | "mbs" => Self::FixedMBps,
            _ => Self::AutoBits,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LayoutMode {
    TwoLineCompact,
    SingleLineHorizontal,
}

impl LayoutMode {
    pub fn id(self) -> &'static str {
        match self {
            Self::TwoLineCompact => "two_line",
            Self::SingleLineHorizontal => "single_line",
        }
    }

    pub fn from_id(s: &str) -> Self {
        match s {
            "single_line" | "one_line" => Self::SingleLineHorizontal,
            _ => Self::TwoLineCompact,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BackdropMode {
    #[serde(alias = "MicaTabbed")]
    Mica,
    Acrylic,
    VibrantSolid,
}

impl BackdropMode {
    pub fn id(self) -> &'static str {
        match self {
            Self::Mica => "mica",
            Self::Acrylic => "acrylic",
            Self::VibrantSolid => "solid",
        }
    }

    pub fn from_id(s: &str) -> Self {
        match s {
            "mica" | "mica_alt" => Self::Mica,
            "acrylic" => Self::Acrylic,
            "solid" => Self::VibrantSolid,
            _ => Self::VibrantSolid,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TimeFormat {
    Hour24,
    Hour12,
}

impl Default for TimeFormat {
    fn default() -> Self {
        Self::Hour24
    }
}

impl TimeFormat {
    pub fn id(self) -> &'static str {
        match self {
            Self::Hour24 => "24h",
            Self::Hour12 => "12h",
        }
    }

    pub fn from_id(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "12h" => Self::Hour12,
            _ => Self::Hour24,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DateFormat {
    DmyDash,
    MdyDash,
    YmdDash,
    DmySlash,
    MdySlash,
    DmyDot,
    SystemRegional,
}

impl Default for DateFormat {
    fn default() -> Self {
        Self::DmyDash
    }
}

impl DateFormat {
    pub fn id(self) -> &'static str {
        match self {
            Self::DmyDash => "dmy",
            Self::MdyDash => "mdy",
            Self::YmdDash => "ymd",
            Self::DmySlash => "dmy_slash",
            Self::MdySlash => "mdy_slash",
            Self::DmyDot => "dmy_dot",
            Self::SystemRegional => "system",
        }
    }

    pub fn from_id(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "mdy" => Self::MdyDash,
            "ymd" => Self::YmdDash,
            "dmy_slash" => Self::DmySlash,
            "mdy_slash" => Self::MdySlash,
            "dmy_dot" => Self::DmyDot,
            "system" => Self::SystemRegional,
            _ => Self::DmyDash,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WidgetMode {
    DockedTaskbar,
    Floating,
}

impl Default for WidgetMode {
    fn default() -> Self {
        Self::DockedTaskbar
    }
}

impl WidgetMode {
    pub fn id(self) -> &'static str {
        match self {
            Self::DockedTaskbar => "docked",
            Self::Floating => "floating",
        }
    }

    pub fn from_id(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "floating" | "float" => Self::Floating,
            _ => Self::DockedTaskbar,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FloatingStyle {
    CompactPill,
    HorizontalBar,
    GlassCard,
}

impl Default for FloatingStyle {
    fn default() -> Self {
        Self::CompactPill
    }
}

impl FloatingStyle {
    pub fn id(self) -> &'static str {
        match self {
            Self::CompactPill => "compact_pill",
            Self::HorizontalBar => "horizontal_bar",
            Self::GlassCard => "glass_card",
        }
    }

    pub fn from_id(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "horizontal_bar" | "bar" => Self::HorizontalBar,
            "glass_card" | "card" => Self::GlassCard,
            _ => Self::CompactPill,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FloatingConfig {
    pub style: FloatingStyle,
    pub always_on_top: bool,
    pub locked: bool,
    pub click_through_when_locked: bool,
    pub hide_in_fullscreen: bool,
    pub opacity: f32,
    pub corner_radius: f32,
    pub scale: f32,
    pub positions: HashMap<String, (i32, i32)>,
}

impl Default for FloatingConfig {
    fn default() -> Self {
        Self {
            style: FloatingStyle::CompactPill,
            always_on_top: true,
            locked: false,
            click_through_when_locked: false,
            hide_in_fullscreen: true,
            opacity: 0.88,
            corner_radius: 12.0,
            scale: 1.0,
            positions: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FontWeightOption {
    Light,
    Regular,
    Medium,
    SemiBold,
    Bold,
}

impl FontWeightOption {
    pub fn id(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Regular => "regular",
            Self::Medium => "medium",
            Self::SemiBold => "semibold",
            Self::Bold => "bold",
        }
    }

    pub fn display_label(self) -> &'static str {
        match self {
            Self::Light => "Light",
            Self::Regular => "Regular",
            Self::Medium => "Medium",
            Self::SemiBold => "SemiBold",
            Self::Bold => "Bold",
        }
    }

    pub fn from_id(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "light" => Self::Light,
            "regular" => Self::Regular,
            "medium" => Self::Medium,
            "bold" => Self::Bold,
            _ => Self::SemiBold,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AdapterFilterMode {
    VpnAwarePhysical,
    AllActive,
    Pinned(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ArrowPack {
    ClassicThin,
    BoldArrows,
    SleekTriangles,
    HollowTriangles,
    Chevrons,
    DoubleChevrons,
    RoundedPills,
    LightningBolt,
    MinimalDots,
    TextUlDl,
    TextTxRx,
    TextUpDn,
    StealthAngle,
    BarArrows,
    Diamonds,
    PlusMinus,
    SharpDarts,
    OrbitArrows,
    SignalBars,
    BracketArrows,
    SparkPulse,
    None,
    Custom,
}

impl ArrowPack {
    pub const BUILTINS: &'static [ArrowPack] = &[
        ArrowPack::ClassicThin,
        ArrowPack::BoldArrows,
        ArrowPack::SleekTriangles,
        ArrowPack::HollowTriangles,
        ArrowPack::Chevrons,
        ArrowPack::DoubleChevrons,
        ArrowPack::RoundedPills,
        ArrowPack::LightningBolt,
        ArrowPack::MinimalDots,
        ArrowPack::TextUlDl,
        ArrowPack::TextTxRx,
        ArrowPack::TextUpDn,
        ArrowPack::StealthAngle,
        ArrowPack::BarArrows,
        ArrowPack::Diamonds,
        ArrowPack::PlusMinus,
        ArrowPack::SharpDarts,
        ArrowPack::OrbitArrows,
        ArrowPack::SignalBars,
        ArrowPack::BracketArrows,
        ArrowPack::SparkPulse,
        ArrowPack::None,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::ClassicThin => "classic_thin",
            Self::BoldArrows => "bold_arrows",
            Self::SleekTriangles => "sleek_triangles",
            Self::HollowTriangles => "hollow_triangles",
            Self::Chevrons => "chevrons",
            Self::DoubleChevrons => "double_chevrons",
            Self::RoundedPills => "rounded_pills",
            Self::LightningBolt => "lightning_bolt",
            Self::MinimalDots => "minimal_dots",
            Self::TextUlDl => "text_ul_dl",
            Self::TextTxRx => "text_tx_rx",
            Self::TextUpDn => "text_up_dn",
            Self::StealthAngle => "stealth_angle",
            Self::BarArrows => "bar_arrows",
            Self::Diamonds => "diamonds",
            Self::PlusMinus => "plus_minus",
            Self::SharpDarts => "sharp_darts",
            Self::OrbitArrows => "orbit_arrows",
            Self::SignalBars => "signal_bars",
            Self::BracketArrows => "bracket_arrows",
            Self::SparkPulse => "spark_pulse",
            Self::None => "none",
            Self::Custom => "custom",
        }
    }

    pub fn from_id(s: &str) -> Self {
        match s {
            "classic_thin" => Self::ClassicThin,
            "bold_arrows" => Self::BoldArrows,
            "sleek_triangles" => Self::SleekTriangles,
            "hollow_triangles" => Self::HollowTriangles,
            "chevrons" => Self::Chevrons,
            "double_chevrons" => Self::DoubleChevrons,
            "rounded_pills" => Self::RoundedPills,
            "lightning_bolt" => Self::LightningBolt,
            "minimal_dots" => Self::MinimalDots,
            "text_ul_dl" => Self::TextUlDl,
            "text_tx_rx" => Self::TextTxRx,
            "text_up_dn" => Self::TextUpDn,
            "stealth_angle" => Self::StealthAngle,
            "bar_arrows" => Self::BarArrows,
            "diamonds" => Self::Diamonds,
            "plus_minus" => Self::PlusMinus,
            "sharp_darts" => Self::SharpDarts,
            "orbit_arrows" => Self::OrbitArrows,
            "signal_bars" => Self::SignalBars,
            "bracket_arrows" => Self::BracketArrows,
            "spark_pulse" => Self::SparkPulse,
            "none" => Self::None,
            "custom" => Self::Custom,
            _ => Self::ClassicThin,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ClassicThin => "Classic Thin",
            Self::BoldArrows => "Bold Arrows",
            Self::SleekTriangles => "Sleek Triangles",
            Self::HollowTriangles => "Hollow Triangles",
            Self::Chevrons => "Chevrons",
            Self::DoubleChevrons => "Double Chevrons",
            Self::RoundedPills => "Rounded Pills",
            Self::LightningBolt => "Lightning Bolt",
            Self::MinimalDots => "Minimal Dots",
            Self::TextUlDl => "UL / DL",
            Self::TextTxRx => "TX / RX",
            Self::TextUpDn => "UP / DN",
            Self::StealthAngle => "Stealth Angle",
            Self::BarArrows => "Bar Limits",
            Self::Diamonds => "Diamonds",
            Self::PlusMinus => "Plus / Minus",
            Self::SharpDarts => "Sharp Darts",
            Self::OrbitArrows => "Orbit Circles",
            Self::SignalBars => "Signal Bars",
            Self::BracketArrows => "Bracketed",
            Self::SparkPulse => "Spark Pulse",
            Self::None => "No Icon",
            Self::Custom => "Custom",
        }
    }

    pub fn glyph_pair(self) -> (&'static str, &'static str) {
        match self {
            Self::ClassicThin => ("↑", "↓"),
            Self::BoldArrows => ("⬆", "⬇"),
            Self::SleekTriangles => ("▲", "▼"),
            Self::HollowTriangles => ("△", "▽"),
            Self::Chevrons => ("⌃", "⌄"),
            Self::DoubleChevrons => ("⏫", "⏬"),
            Self::RoundedPills => ("⬆", "⬇"),
            Self::LightningBolt => ("⚡", "⚡"),
            Self::MinimalDots => ("●", "●"),
            Self::TextUlDl => ("UL", "DL"),
            Self::TextTxRx => ("TX", "RX"),
            Self::TextUpDn => ("UP", "DN"),
            Self::StealthAngle => ("‹", "›"),
            Self::BarArrows => ("⤒", "⤓"),
            Self::Diamonds => ("◆", "◇"),
            Self::PlusMinus => ("+", "−"),
            Self::SharpDarts => ("▴", "▾"),
            Self::OrbitArrows => ("⮉", "⮋"),
            Self::SignalBars => ("▅", "▂"),
            Self::BracketArrows => ("[↑]", "[↓]"),
            Self::SparkPulse => ("∧", "∨"),
            Self::None => ("", ""),
            Self::Custom => ("✦", "✦"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskbarColorPalette {
    pub upload_arrow_color: RgbaColor,
    pub upload_text_color: RgbaColor,
    pub download_arrow_color: RgbaColor,
    pub download_text_color: RgbaColor,
    pub pill_bg_color: RgbaColor,
    pub border_color: RgbaColor,
    pub glow_color: RgbaColor,
}

impl TaskbarColorPalette {
    pub fn default_dark() -> Self {
        Self {
            upload_arrow_color: RgbaColor::rgb(129, 140, 248),
            upload_text_color: RgbaColor::rgb(248, 250, 252),
            download_arrow_color: RgbaColor::rgb(56, 189, 248),
            download_text_color: RgbaColor::rgb(248, 250, 252),
            pill_bg_color: RgbaColor::new(11, 15, 25, 224),
            border_color: RgbaColor::new(255, 255, 255, 22),
            glow_color: RgbaColor::new(56, 189, 248, 68),
        }
    }

    pub fn default_light() -> Self {
        Self {
            upload_arrow_color: RgbaColor::rgb(14, 122, 95),
            upload_text_color: RgbaColor::rgb(15, 23, 42),
            download_arrow_color: RgbaColor::rgb(0, 103, 192),
            download_text_color: RgbaColor::rgb(15, 23, 42),
            pill_bg_color: RgbaColor::new(255, 255, 255, 242),
            border_color: RgbaColor::new(15, 23, 42, 22),
            glow_color: RgbaColor::new(0, 103, 192, 46),
        }
    }
}

const fn default_gap_four() -> i32 {
    4
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskbarAppearance {
    pub upload_arrow_color: RgbaColor,
    pub upload_text_color: RgbaColor,
    pub download_arrow_color: RgbaColor,
    pub download_text_color: RgbaColor,
    pub pill_bg_color: RgbaColor,
    pub border_color: RgbaColor,
    pub glow_color: RgbaColor,
    pub pill_opacity: f32,
    pub border_width: f32,
    pub corner_radius: f32,
    pub glow_intensity: f32,
    pub speed_reactive_glow: bool,
    pub font_family: String,
    pub font_weight: FontWeightOption,
    pub font_size_pt: f32,
    pub font_size_scale: f32,
    pub dpi_scale_override: f32,
    pub layout_mode: LayoutMode,
    pub arrow_pack: ArrowPack,
    pub custom_up_icon_path: Option<String>,
    pub custom_down_icon_path: Option<String>,
    pub offset_x: i32,
    pub offset_y: i32,
    #[serde(default)]
    pub hide_kbps: bool,
    #[serde(default)]
    pub show_raw_bytes: bool,
    #[serde(default)]
    pub hide_kbytes: bool,
    pub swap_order: bool,
    pub hide_arrows: bool,
    pub hide_unit_suffix: bool,
    pub short_unit_labels: bool,
    pub line_spacing_px: i32,
    pub dynamic_arrow_spacing: bool,
    #[serde(default = "default_gap_four", alias = "dynamic_arrow_speed_gap_px")]
    pub arrow_speed_gap_px: i32,
    #[serde(default = "default_gap_four")]
    pub static_arrow_speed_gap_px: i32,
    pub auto_dark_light_taskbar: bool,
    pub dark_palette: Option<TaskbarColorPalette>,
    pub light_palette: Option<TaskbarColorPalette>,
    pub enable_color_coding: bool,
    pub speed_low_mbps: f64,
    pub speed_high_mbps: f64,
    pub color_low: RgbaColor,
    pub color_medium: RgbaColor,
    pub color_high: RgbaColor,
}

impl Default for TaskbarAppearance {
    fn default() -> Self {
        let dark = TaskbarColorPalette::default_dark();
        let light = TaskbarColorPalette::default_light();
        Self {
            upload_arrow_color: dark.upload_arrow_color,
            upload_text_color: dark.upload_text_color,
            download_arrow_color: dark.download_arrow_color,
            download_text_color: dark.download_text_color,
            pill_bg_color: dark.pill_bg_color,
            border_color: dark.border_color,
            glow_color: dark.glow_color,
            pill_opacity: 0.80,
            border_width: 1.0,
            corner_radius: 8.0,
            glow_intensity: 0.30,
            speed_reactive_glow: true,
            font_family: "Segoe UI Variable".to_string(),
            font_weight: FontWeightOption::SemiBold,
            font_size_pt: 10.5,
            font_size_scale: 1.0,
            dpi_scale_override: 0.0,
            layout_mode: LayoutMode::TwoLineCompact,
            arrow_pack: ArrowPack::ClassicThin,
            custom_up_icon_path: None,
            custom_down_icon_path: None,
            offset_x: 0,
            offset_y: 0,
            hide_kbps: false,
            show_raw_bytes: false,
            hide_kbytes: false,
            swap_order: false,
            hide_arrows: false,
            hide_unit_suffix: false,
            short_unit_labels: false,
            line_spacing_px: 0,
            dynamic_arrow_spacing: false,
            arrow_speed_gap_px: 4,
            static_arrow_speed_gap_px: 4,
            auto_dark_light_taskbar: false,
            dark_palette: Some(dark),
            light_palette: Some(light),
            enable_color_coding: false,
            speed_low_mbps: 1.0,
            speed_high_mbps: 20.0,
            color_low: RgbaColor::rgb(248, 250, 252),
            color_medium: RgbaColor::rgb(56, 189, 248),
            color_high: RgbaColor::rgb(16, 185, 129),
        }
    }
}

impl TaskbarAppearance {
    /// Returns the active `[2..=10]` arrow-to-speed gap in logical pixels for the current spacing mode.
    pub fn active_arrow_speed_gap_px(&self) -> i32 {
        if self.dynamic_arrow_spacing {
            self.arrow_speed_gap_px.clamp(2, 10)
        } else {
            self.static_arrow_speed_gap_px.clamp(2, 10)
        }
    }

    /// Updates only the active mode's persisted `[2..=10]` arrow-to-speed gap (`dynamic` vs `static`).
    pub fn set_active_arrow_speed_gap_px(&mut self, val: i32) {
        let clamped = val.clamp(2, 10);
        if self.dynamic_arrow_spacing {
            self.arrow_speed_gap_px = clamped;
        } else {
            self.static_arrow_speed_gap_px = clamped;
        }
    }

    pub fn as_palette(&self) -> TaskbarColorPalette {
        TaskbarColorPalette {
            upload_arrow_color: self.upload_arrow_color,
            upload_text_color: self.upload_text_color,
            download_arrow_color: self.download_arrow_color,
            download_text_color: self.download_text_color,
            pill_bg_color: self.pill_bg_color,
            border_color: self.border_color,
            glow_color: self.glow_color,
        }
    }

    pub fn apply_palette(&mut self, p: &TaskbarColorPalette) {
        self.upload_arrow_color = p.upload_arrow_color;
        self.upload_text_color = p.upload_text_color;
        self.download_arrow_color = p.download_arrow_color;
        self.download_text_color = p.download_text_color;
        self.pill_bg_color = p.pill_bg_color;
        self.border_color = p.border_color;
        self.glow_color = p.glow_color;
    }

    pub fn effective_palette(&self, taskbar_is_light: bool) -> TaskbarColorPalette {
        if !self.auto_dark_light_taskbar {
            return self.as_palette();
        }
        if taskbar_is_light {
            self.light_palette
                .clone()
                .unwrap_or_else(TaskbarColorPalette::default_light)
        } else {
            self.dark_palette
                .clone()
                .unwrap_or_else(TaskbarColorPalette::default_dark)
        }
    }

    /// Ensures readable text contrast against the pill background when pill opacity >= 0.35.
    pub fn ensure_taskbar_contrast(&mut self) {
        if self.pill_opacity < 0.35 || self.pill_bg_color.a < 80 {
            return;
        }
        let bg = self.pill_bg_color;
        let light = RgbaColor::rgb(248, 250, 252);
        let dark = RgbaColor::rgb(15, 23, 42);

        if bg.contrast_ratio(self.upload_text_color) < 3.5 {
            self.upload_text_color = if bg.contrast_ratio(light) >= bg.contrast_ratio(dark) {
                light
            } else {
                dark
            };
        }
        if bg.contrast_ratio(self.download_text_color) < 3.5 {
            self.download_text_color = if bg.contrast_ratio(light) >= bg.contrast_ratio(dark) {
                light
            } else {
                dark
            };
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThemePreset {
    pub id: String,
    pub name: String,
    pub tagline: String,
    pub is_dark: bool,
    pub default_backdrop: BackdropMode,
    pub window_bg: RgbaColor,
    pub window_bg_secondary: RgbaColor,
    pub card_bg: RgbaColor,
    pub card_border: RgbaColor,
    pub sidebar_bg: RgbaColor,
    pub text_primary: RgbaColor,
    pub text_secondary: RgbaColor,
    pub accent_primary: RgbaColor,
    pub accent_secondary: RgbaColor,
    pub download_color: RgbaColor,
    pub upload_color: RgbaColor,
    pub success_color: RgbaColor,
    pub warning_color: RgbaColor,
    pub taskbar_palette: TaskbarColorPalette,
}

impl ThemePreset {
    /// Queries Windows Personalize `AppsUseLightTheme` (`0` = Dark mode, `1` or missing = Light mode).
    pub fn is_windows_apps_light() -> bool {
        use windows::core::w;
        use windows::Win32::System::Registry::{
            RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE,
            REG_DWORD, REG_VALUE_TYPE,
        };
        let mut hkey = HKEY::default();
        let opened = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                w!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
                Some(0),
                KEY_QUERY_VALUE,
                &mut hkey,
            )
        };
        if opened.is_err() || hkey.is_invalid() {
            return true;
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
        let mut val = 1u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        let mut kind = REG_VALUE_TYPE::default();
        if unsafe {
            RegQueryValueExW(
                hkey,
                w!("AppsUseLightTheme"),
                None,
                Some(&mut kind),
                Some(&mut val as *mut u32 as *mut u8),
                Some(&mut size),
            )
        }
        .is_ok()
            && kind == REG_DWORD
        {
            return val != 0;
        }
        true
    }

    pub fn canonical_id(id: &str) -> &str {
        match id {
            "mica-fluent-dark" | "cyber-neon" => "midnight-nebula",
            "aurora-borealis" => "deep-aurora",
            "stealth-oled" => "pure-oled",
            "prism-daylight" | "mica-fluent-light" => "daylight-frost",
            "solar-pop" => "warm-ivory",
            "candy-pastel" => "soft-lavender",
            other => other,
        }
    }

    pub fn flagship_light() -> ThemePreset {
        ThemePreset {
            id: "fluent-light".to_string(),
            name: "Fluent Light".to_string(),
            tagline: "Authentic Windows 11 Fluent 2 luminous daylight acrylic & mica".to_string(),
            is_dark: false,
            default_backdrop: BackdropMode::VibrantSolid,
            window_bg: RgbaColor::new(247, 249, 252, 236),
            window_bg_secondary: RgbaColor::new(241, 245, 250, 242),
            card_bg: RgbaColor::new(255, 255, 255, 246),
            card_border: RgbaColor::new(15, 23, 42, 16),
            sidebar_bg: RgbaColor::new(250, 251, 254, 240),
            text_primary: RgbaColor::rgb(20, 25, 36),
            text_secondary: RgbaColor::rgb(92, 102, 120),
            accent_primary: RgbaColor::rgb(0, 103, 192),
            accent_secondary: RgbaColor::rgb(79, 70, 229),
            download_color: RgbaColor::rgb(0, 103, 192),
            upload_color: RgbaColor::rgb(13, 148, 136),
            success_color: RgbaColor::rgb(14, 122, 95),
            warning_color: RgbaColor::rgb(194, 100, 12),
            taskbar_palette: TaskbarColorPalette::default_light(),
        }
    }

    pub fn flagship_dark() -> ThemePreset {
        ThemePreset {
            id: "fluent-dark".to_string(),
            name: "Fluent Dark".to_string(),
            tagline: "Calm Windows 11 Fluent 2 obsidian slate with crisp mica translucency".to_string(),
            is_dark: true,
            default_backdrop: BackdropMode::VibrantSolid,
            window_bg: RgbaColor::new(16, 20, 30, 234),
            window_bg_secondary: RgbaColor::new(20, 25, 38, 240),
            card_bg: RgbaColor::new(30, 36, 52, 224),
            card_border: RgbaColor::new(255, 255, 255, 18),
            sidebar_bg: RgbaColor::new(19, 24, 36, 230),
            text_primary: RgbaColor::rgb(245, 247, 251),
            text_secondary: RgbaColor::rgb(152, 162, 180),
            accent_primary: RgbaColor::rgb(76, 194, 255),
            accent_secondary: RgbaColor::rgb(129, 140, 248),
            download_color: RgbaColor::rgb(56, 189, 248),
            upload_color: RgbaColor::rgb(167, 139, 250),
            success_color: RgbaColor::rgb(52, 211, 153),
            warning_color: RgbaColor::rgb(251, 191, 36),
            taskbar_palette: TaskbarColorPalette {
                upload_arrow_color: RgbaColor::rgb(167, 139, 250),
                upload_text_color: RgbaColor::rgb(248, 250, 252),
                download_arrow_color: RgbaColor::rgb(56, 189, 248),
                download_text_color: RgbaColor::rgb(248, 250, 252),
                pill_bg_color: RgbaColor::new(13, 18, 30, 228),
                border_color: RgbaColor::new(255, 255, 255, 22),
                glow_color: RgbaColor::new(56, 189, 248, 96),
            },
        }
    }

    pub fn dark_taskbar_palette(&self) -> TaskbarColorPalette {
        if self.is_dark {
            self.taskbar_palette.clone()
        } else {
            TaskbarColorPalette {
                upload_arrow_color: self.upload_color.with_alpha(255),
                upload_text_color: RgbaColor::rgb(248, 250, 252),
                download_arrow_color: self.download_color.with_alpha(255),
                download_text_color: RgbaColor::rgb(248, 250, 252),
                pill_bg_color: RgbaColor::new(13, 18, 30, 228),
                border_color: RgbaColor::new(255, 255, 255, 22),
                glow_color: self.accent_primary.with_alpha(96),
            }
        }
    }

    pub fn light_taskbar_palette(&self) -> TaskbarColorPalette {
        if !self.is_dark {
            self.taskbar_palette.clone()
        } else {
            TaskbarColorPalette {
                upload_arrow_color: self.upload_color.with_alpha(255),
                upload_text_color: RgbaColor::rgb(15, 23, 42),
                download_arrow_color: self.download_color.with_alpha(255),
                download_text_color: RgbaColor::rgb(15, 23, 42),
                pill_bg_color: RgbaColor::new(255, 255, 255, 242),
                border_color: RgbaColor::new(15, 23, 42, 22),
                glow_color: self.accent_primary.with_alpha(64),
            }
        }
    }

    /// Returns the 16 curated presets shown in the collapsible `More Themes` section (8 Dark + 8 Light).
    pub fn more_themes_presets() -> Vec<ThemePreset> {
        vec![
            // === 8 DARK THEMES (4 Current + 4 Classic) ===
            ThemePreset {
                id: "midnight-glass".to_string(),
                name: "Midnight Glass".to_string(),
                tagline: "Deep slate sapphire, sky cyan & soft indigo".to_string(),
                is_dark: true,
                default_backdrop: BackdropMode::VibrantSolid,
                window_bg: RgbaColor::new(11, 15, 25, 246),
                window_bg_secondary: RgbaColor::new(15, 22, 37, 250),
                card_bg: RgbaColor::new(18, 25, 41, 224),
                card_border: RgbaColor::new(255, 255, 255, 18),
                sidebar_bg: RgbaColor::new(9, 13, 23, 238),
                text_primary: RgbaColor::rgb(248, 250, 252),
                text_secondary: RgbaColor::rgb(148, 163, 184),
                accent_primary: RgbaColor::rgb(56, 189, 248),
                accent_secondary: RgbaColor::rgb(129, 140, 248),
                download_color: RgbaColor::rgb(56, 189, 248),
                upload_color: RgbaColor::rgb(129, 140, 248),
                success_color: RgbaColor::rgb(16, 185, 129),
                warning_color: RgbaColor::rgb(245, 158, 11),
                taskbar_palette: TaskbarColorPalette {
                    upload_arrow_color: RgbaColor::rgb(129, 140, 248),
                    upload_text_color: RgbaColor::rgb(248, 250, 252),
                    download_arrow_color: RgbaColor::rgb(56, 189, 248),
                    download_text_color: RgbaColor::rgb(248, 250, 252),
                    pill_bg_color: RgbaColor::new(11, 15, 25, 224),
                    border_color: RgbaColor::new(255, 255, 255, 22),
                    glow_color: RgbaColor::new(56, 189, 248, 86),
                },
            },
            ThemePreset {
                id: "graphite-pro".to_string(),
                name: "Graphite Pro".to_string(),
                tagline: "Warm zinc charcoal, cobalt blue & warm amber".to_string(),
                is_dark: true,
                default_backdrop: BackdropMode::VibrantSolid,
                window_bg: RgbaColor::new(24, 24, 27, 246),
                window_bg_secondary: RgbaColor::new(28, 28, 32, 250),
                card_bg: RgbaColor::new(34, 34, 38, 228),
                card_border: RgbaColor::new(255, 255, 255, 18),
                sidebar_bg: RgbaColor::new(20, 20, 23, 240),
                text_primary: RgbaColor::rgb(250, 250, 250),
                text_secondary: RgbaColor::rgb(161, 161, 170),
                accent_primary: RgbaColor::rgb(96, 165, 250),
                accent_secondary: RgbaColor::rgb(245, 158, 11),
                download_color: RgbaColor::rgb(96, 165, 250),
                upload_color: RgbaColor::rgb(245, 158, 11),
                success_color: RgbaColor::rgb(34, 197, 94),
                warning_color: RgbaColor::rgb(245, 158, 11),
                taskbar_palette: TaskbarColorPalette {
                    upload_arrow_color: RgbaColor::rgb(245, 158, 11),
                    upload_text_color: RgbaColor::rgb(250, 250, 250),
                    download_arrow_color: RgbaColor::rgb(96, 165, 250),
                    download_text_color: RgbaColor::rgb(250, 250, 250),
                    pill_bg_color: RgbaColor::new(24, 24, 27, 228),
                    border_color: RgbaColor::new(255, 255, 255, 22),
                    glow_color: RgbaColor::new(96, 165, 250, 82),
                },
            },
            ThemePreset {
                id: "nordic-frost".to_string(),
                name: "Nordic Frost".to_string(),
                tagline: "Nordic slate, glacier ice & sage mint".to_string(),
                is_dark: true,
                default_backdrop: BackdropMode::VibrantSolid,
                window_bg: RgbaColor::new(26, 31, 41, 246),
                window_bg_secondary: RgbaColor::new(30, 36, 48, 250),
                card_bg: RgbaColor::new(36, 43, 56, 228),
                card_border: RgbaColor::new(216, 222, 233, 20),
                sidebar_bg: RgbaColor::new(22, 27, 36, 240),
                text_primary: RgbaColor::rgb(236, 239, 244),
                text_secondary: RgbaColor::rgb(159, 173, 193),
                accent_primary: RgbaColor::rgb(136, 192, 208),
                accent_secondary: RgbaColor::rgb(163, 190, 140),
                download_color: RgbaColor::rgb(136, 192, 208),
                upload_color: RgbaColor::rgb(163, 190, 140),
                success_color: RgbaColor::rgb(163, 190, 140),
                warning_color: RgbaColor::rgb(235, 203, 139),
                taskbar_palette: TaskbarColorPalette {
                    upload_arrow_color: RgbaColor::rgb(163, 190, 140),
                    upload_text_color: RgbaColor::rgb(236, 239, 244),
                    download_arrow_color: RgbaColor::rgb(136, 192, 208),
                    download_text_color: RgbaColor::rgb(236, 239, 244),
                    pill_bg_color: RgbaColor::new(26, 31, 41, 228),
                    border_color: RgbaColor::new(216, 222, 233, 24),
                    glow_color: RgbaColor::new(136, 192, 208, 82),
                },
            },
            ThemePreset {
                id: "obsidian-velvet".to_string(),
                name: "Obsidian Velvet".to_string(),
                tagline: "Deep velvety black, bright teal & soft rose".to_string(),
                is_dark: true,
                default_backdrop: BackdropMode::VibrantSolid,
                window_bg: RgbaColor::new(7, 8, 12, 255),
                window_bg_secondary: RgbaColor::new(11, 13, 19, 255),
                card_bg: RgbaColor::new(17, 19, 24, 244),
                card_border: RgbaColor::new(255, 255, 255, 18),
                sidebar_bg: RgbaColor::new(10, 11, 16, 252),
                text_primary: RgbaColor::rgb(255, 255, 255),
                text_secondary: RgbaColor::rgb(156, 163, 175),
                accent_primary: RgbaColor::rgb(45, 212, 191),
                accent_secondary: RgbaColor::rgb(244, 114, 182),
                download_color: RgbaColor::rgb(45, 212, 191),
                upload_color: RgbaColor::rgb(244, 114, 182),
                success_color: RgbaColor::rgb(52, 211, 153),
                warning_color: RgbaColor::rgb(251, 191, 36),
                taskbar_palette: TaskbarColorPalette {
                    upload_arrow_color: RgbaColor::rgb(244, 114, 182),
                    upload_text_color: RgbaColor::rgb(255, 255, 255),
                    download_arrow_color: RgbaColor::rgb(45, 212, 191),
                    download_text_color: RgbaColor::rgb(255, 255, 255),
                    pill_bg_color: RgbaColor::new(10, 11, 16, 238),
                    border_color: RgbaColor::new(255, 255, 255, 22),
                    glow_color: RgbaColor::new(45, 212, 191, 80),
                },
            },
            ThemePreset {
                id: "midnight-nebula".to_string(),
                name: "Midnight Nebula".to_string(),
                tagline: "Obsidian indigo, sky cyan & electric violet".to_string(),
                is_dark: true,
                default_backdrop: BackdropMode::VibrantSolid,
                window_bg: RgbaColor::new(9, 13, 26, 246),
                window_bg_secondary: RgbaColor::new(13, 19, 36, 250),
                card_bg: RgbaColor::new(17, 24, 44, 242),
                card_border: RgbaColor::new(255, 255, 255, 20),
                sidebar_bg: RgbaColor::new(7, 11, 22, 248),
                text_primary: RgbaColor::rgb(248, 250, 252),
                text_secondary: RgbaColor::rgb(148, 163, 184),
                accent_primary: RgbaColor::rgb(34, 211, 238),
                accent_secondary: RgbaColor::rgb(168, 85, 247),
                download_color: RgbaColor::rgb(34, 211, 238),
                upload_color: RgbaColor::rgb(168, 85, 247),
                success_color: RgbaColor::rgb(16, 185, 129),
                warning_color: RgbaColor::rgb(245, 158, 11),
                taskbar_palette: TaskbarColorPalette {
                    upload_arrow_color: RgbaColor::rgb(168, 85, 247),
                    upload_text_color: RgbaColor::rgb(248, 250, 252),
                    download_arrow_color: RgbaColor::rgb(34, 211, 238),
                    download_text_color: RgbaColor::rgb(248, 250, 252),
                    pill_bg_color: RgbaColor::new(11, 17, 32, 224),
                    border_color: RgbaColor::new(255, 255, 255, 24),
                    glow_color: RgbaColor::new(34, 211, 238, 86),
                },
            },
            ThemePreset {
                id: "obsidian-carbon".to_string(),
                name: "Obsidian Carbon".to_string(),
                tagline: "Refined slate dark, crisp blue & amber".to_string(),
                is_dark: true,
                default_backdrop: BackdropMode::VibrantSolid,
                window_bg: RgbaColor::new(14, 17, 22, 246),
                window_bg_secondary: RgbaColor::new(18, 22, 29, 250),
                card_bg: RgbaColor::new(22, 27, 34, 244),
                card_border: RgbaColor::new(255, 255, 255, 20),
                sidebar_bg: RgbaColor::new(11, 14, 19, 248),
                text_primary: RgbaColor::rgb(240, 246, 252),
                text_secondary: RgbaColor::rgb(139, 148, 158),
                accent_primary: RgbaColor::rgb(59, 130, 246),
                accent_secondary: RgbaColor::rgb(245, 158, 11),
                download_color: RgbaColor::rgb(59, 130, 246),
                upload_color: RgbaColor::rgb(245, 158, 11),
                success_color: RgbaColor::rgb(34, 197, 94),
                warning_color: RgbaColor::rgb(245, 158, 11),
                taskbar_palette: TaskbarColorPalette {
                    upload_arrow_color: RgbaColor::rgb(245, 158, 11),
                    upload_text_color: RgbaColor::rgb(240, 246, 252),
                    download_arrow_color: RgbaColor::rgb(59, 130, 246),
                    download_text_color: RgbaColor::rgb(240, 246, 252),
                    pill_bg_color: RgbaColor::new(16, 20, 26, 228),
                    border_color: RgbaColor::new(255, 255, 255, 24),
                    glow_color: RgbaColor::new(59, 130, 246, 82),
                },
            },
            ThemePreset {
                id: "deep-aurora".to_string(),
                name: "Deep Aurora".to_string(),
                tagline: "Slate teal, mint & coral".to_string(),
                is_dark: true,
                default_backdrop: BackdropMode::VibrantSolid,
                window_bg: RgbaColor::new(10, 21, 27, 246),
                window_bg_secondary: RgbaColor::new(13, 27, 35, 250),
                card_bg: RgbaColor::new(17, 34, 43, 244),
                card_border: RgbaColor::new(255, 255, 255, 20),
                sidebar_bg: RgbaColor::new(8, 17, 22, 248),
                text_primary: RgbaColor::rgb(240, 253, 250),
                text_secondary: RgbaColor::rgb(148, 194, 194),
                accent_primary: RgbaColor::rgb(45, 212, 191),
                accent_secondary: RgbaColor::rgb(251, 113, 133),
                download_color: RgbaColor::rgb(45, 212, 191),
                upload_color: RgbaColor::rgb(251, 113, 133),
                success_color: RgbaColor::rgb(52, 211, 153),
                warning_color: RgbaColor::rgb(251, 191, 36),
                taskbar_palette: TaskbarColorPalette {
                    upload_arrow_color: RgbaColor::rgb(251, 113, 133),
                    upload_text_color: RgbaColor::rgb(240, 253, 250),
                    download_arrow_color: RgbaColor::rgb(45, 212, 191),
                    download_text_color: RgbaColor::rgb(240, 253, 250),
                    pill_bg_color: RgbaColor::new(11, 24, 31, 226),
                    border_color: RgbaColor::new(255, 255, 255, 24),
                    glow_color: RgbaColor::new(45, 212, 191, 84),
                },
            },
            ThemePreset {
                id: "pure-oled".to_string(),
                name: "Pure OLED".to_string(),
                tagline: "True black, muted silver & cyan-rose".to_string(),
                is_dark: true,
                default_backdrop: BackdropMode::VibrantSolid,
                window_bg: RgbaColor::new(0, 0, 0, 255),
                window_bg_secondary: RgbaColor::new(5, 6, 9, 255),
                card_bg: RgbaColor::new(13, 15, 20, 252),
                card_border: RgbaColor::new(226, 232, 240, 22),
                sidebar_bg: RgbaColor::new(6, 7, 10, 255),
                text_primary: RgbaColor::rgb(255, 255, 255),
                text_secondary: RgbaColor::rgb(148, 163, 184),
                accent_primary: RgbaColor::rgb(34, 211, 238),
                accent_secondary: RgbaColor::rgb(251, 113, 133),
                download_color: RgbaColor::rgb(34, 211, 238),
                upload_color: RgbaColor::rgb(251, 113, 133),
                success_color: RgbaColor::rgb(16, 185, 129),
                warning_color: RgbaColor::rgb(245, 158, 11),
                taskbar_palette: TaskbarColorPalette {
                    upload_arrow_color: RgbaColor::rgb(251, 113, 133),
                    upload_text_color: RgbaColor::rgb(255, 255, 255),
                    download_arrow_color: RgbaColor::rgb(34, 211, 238),
                    download_text_color: RgbaColor::rgb(255, 255, 255),
                    pill_bg_color: RgbaColor::new(6, 7, 10, 240),
                    border_color: RgbaColor::new(226, 232, 240, 24),
                    glow_color: RgbaColor::new(34, 211, 238, 82),
                },
            },
            // === 8 LIGHT THEMES (4 Current + 4 Classic) ===
            ThemePreset {
                id: "fluent-paper".to_string(),
                name: "Fluent Paper".to_string(),
                tagline: "Clean Windows 11 paper, fluent blue & deep teal".to_string(),
                is_dark: false,
                default_backdrop: BackdropMode::VibrantSolid,
                window_bg: RgbaColor::new(243, 245, 249, 250),
                window_bg_secondary: RgbaColor::new(237, 241, 247, 252),
                card_bg: RgbaColor::new(255, 255, 255, 244),
                card_border: RgbaColor::new(15, 23, 42, 18),
                sidebar_bg: RgbaColor::new(248, 250, 252, 242),
                text_primary: RgbaColor::rgb(15, 23, 42),
                text_secondary: RgbaColor::rgb(100, 116, 139),
                accent_primary: RgbaColor::rgb(0, 103, 192),
                accent_secondary: RgbaColor::rgb(14, 122, 95),
                download_color: RgbaColor::rgb(0, 103, 192),
                upload_color: RgbaColor::rgb(14, 122, 95),
                success_color: RgbaColor::rgb(14, 122, 95),
                warning_color: RgbaColor::rgb(217, 119, 6),
                taskbar_palette: TaskbarColorPalette {
                    upload_arrow_color: RgbaColor::rgb(14, 122, 95),
                    upload_text_color: RgbaColor::rgb(15, 23, 42),
                    download_arrow_color: RgbaColor::rgb(0, 103, 192),
                    download_text_color: RgbaColor::rgb(15, 23, 42),
                    pill_bg_color: RgbaColor::new(255, 255, 255, 242),
                    border_color: RgbaColor::new(15, 23, 42, 22),
                    glow_color: RgbaColor::new(0, 103, 192, 64),
                },
            },
            ThemePreset {
                id: "porcelain-studio".to_string(),
                name: "Porcelain Studio".to_string(),
                tagline: "Warm alabaster, studio indigo & warm amber".to_string(),
                is_dark: false,
                default_backdrop: BackdropMode::VibrantSolid,
                window_bg: RgbaColor::new(249, 247, 244, 250),
                window_bg_secondary: RgbaColor::new(244, 240, 234, 252),
                card_bg: RgbaColor::new(255, 254, 252, 244),
                card_border: RgbaColor::new(28, 25, 23, 18),
                sidebar_bg: RgbaColor::new(251, 249, 246, 242),
                text_primary: RgbaColor::rgb(28, 25, 23),
                text_secondary: RgbaColor::rgb(120, 113, 108),
                accent_primary: RgbaColor::rgb(79, 70, 229),
                accent_secondary: RgbaColor::rgb(217, 119, 6),
                download_color: RgbaColor::rgb(79, 70, 229),
                upload_color: RgbaColor::rgb(217, 119, 6),
                success_color: RgbaColor::rgb(22, 163, 74),
                warning_color: RgbaColor::rgb(217, 119, 6),
                taskbar_palette: TaskbarColorPalette {
                    upload_arrow_color: RgbaColor::rgb(217, 119, 6),
                    upload_text_color: RgbaColor::rgb(28, 25, 23),
                    download_arrow_color: RgbaColor::rgb(79, 70, 229),
                    download_text_color: RgbaColor::rgb(28, 25, 23),
                    pill_bg_color: RgbaColor::new(255, 254, 252, 242),
                    border_color: RgbaColor::new(28, 25, 23, 22),
                    glow_color: RgbaColor::new(79, 70, 229, 64),
                },
            },
            ThemePreset {
                id: "glacier-light".to_string(),
                name: "Glacier Light".to_string(),
                tagline: "Cool ice mist, ocean azure & crisp teal".to_string(),
                is_dark: false,
                default_backdrop: BackdropMode::VibrantSolid,
                window_bg: RgbaColor::new(240, 246, 250, 250),
                window_bg_secondary: RgbaColor::new(233, 242, 248, 252),
                card_bg: RgbaColor::new(255, 255, 255, 244),
                card_border: RgbaColor::new(15, 23, 42, 18),
                sidebar_bg: RgbaColor::new(244, 249, 252, 242),
                text_primary: RgbaColor::rgb(15, 23, 42),
                text_secondary: RgbaColor::rgb(71, 85, 105),
                accent_primary: RgbaColor::rgb(2, 132, 199),
                accent_secondary: RgbaColor::rgb(13, 148, 136),
                download_color: RgbaColor::rgb(2, 132, 199),
                upload_color: RgbaColor::rgb(13, 148, 136),
                success_color: RgbaColor::rgb(5, 150, 105),
                warning_color: RgbaColor::rgb(217, 119, 6),
                taskbar_palette: TaskbarColorPalette {
                    upload_arrow_color: RgbaColor::rgb(13, 148, 136),
                    upload_text_color: RgbaColor::rgb(15, 23, 42),
                    download_arrow_color: RgbaColor::rgb(2, 132, 199),
                    download_text_color: RgbaColor::rgb(15, 23, 42),
                    pill_bg_color: RgbaColor::new(255, 255, 255, 242),
                    border_color: RgbaColor::new(15, 23, 42, 22),
                    glow_color: RgbaColor::new(2, 132, 199, 64),
                },
            },
            ThemePreset {
                id: "rose-quartz".to_string(),
                name: "Rose Quartz".to_string(),
                tagline: "Soft pearl blush, royal violet & crimson rose".to_string(),
                is_dark: false,
                default_backdrop: BackdropMode::VibrantSolid,
                window_bg: RgbaColor::new(250, 245, 248, 250),
                window_bg_secondary: RgbaColor::new(245, 238, 243, 252),
                card_bg: RgbaColor::new(255, 255, 255, 244),
                card_border: RgbaColor::new(30, 27, 75, 18),
                sidebar_bg: RgbaColor::new(252, 248, 250, 242),
                text_primary: RgbaColor::rgb(30, 27, 75),
                text_secondary: RgbaColor::rgb(107, 101, 142),
                accent_primary: RgbaColor::rgb(124, 58, 237),
                accent_secondary: RgbaColor::rgb(225, 29, 72),
                download_color: RgbaColor::rgb(124, 58, 237),
                upload_color: RgbaColor::rgb(225, 29, 72),
                success_color: RgbaColor::rgb(5, 150, 105),
                warning_color: RgbaColor::rgb(217, 119, 6),
                taskbar_palette: TaskbarColorPalette {
                    upload_arrow_color: RgbaColor::rgb(225, 29, 72),
                    upload_text_color: RgbaColor::rgb(30, 27, 75),
                    download_arrow_color: RgbaColor::rgb(124, 58, 237),
                    download_text_color: RgbaColor::rgb(30, 27, 75),
                    pill_bg_color: RgbaColor::new(255, 255, 255, 242),
                    border_color: RgbaColor::new(30, 27, 75, 22),
                    glow_color: RgbaColor::new(124, 58, 237, 64),
                },
            },
            ThemePreset {
                id: "daylight-frost".to_string(),
                name: "Daylight Frost".to_string(),
                tagline: "Crisp white cards, royal blue & emerald".to_string(),
                is_dark: false,
                default_backdrop: BackdropMode::VibrantSolid,
                window_bg: RgbaColor::new(244, 246, 251, 250),
                window_bg_secondary: RgbaColor::new(238, 242, 249, 252),
                card_bg: RgbaColor::new(255, 255, 255, 250),
                card_border: RgbaColor::new(15, 23, 42, 18),
                sidebar_bg: RgbaColor::new(248, 250, 253, 248),
                text_primary: RgbaColor::rgb(15, 23, 42),
                text_secondary: RgbaColor::rgb(100, 116, 139),
                accent_primary: RgbaColor::rgb(37, 99, 235),
                accent_secondary: RgbaColor::rgb(5, 150, 105),
                download_color: RgbaColor::rgb(37, 99, 235),
                upload_color: RgbaColor::rgb(5, 150, 105),
                success_color: RgbaColor::rgb(5, 150, 105),
                warning_color: RgbaColor::rgb(217, 119, 6),
                taskbar_palette: TaskbarColorPalette {
                    upload_arrow_color: RgbaColor::rgb(5, 150, 105),
                    upload_text_color: RgbaColor::rgb(15, 23, 42),
                    download_arrow_color: RgbaColor::rgb(37, 99, 235),
                    download_text_color: RgbaColor::rgb(15, 23, 42),
                    pill_bg_color: RgbaColor::new(255, 255, 255, 242),
                    border_color: RgbaColor::new(15, 23, 42, 24),
                    glow_color: RgbaColor::new(37, 99, 235, 64),
                },
            },
            ThemePreset {
                id: "warm-ivory".to_string(),
                name: "Warm Ivory".to_string(),
                tagline: "Soft paper, indigo & tangerine".to_string(),
                is_dark: false,
                default_backdrop: BackdropMode::VibrantSolid,
                window_bg: RgbaColor::new(250, 248, 245, 250),
                window_bg_secondary: RgbaColor::new(245, 241, 235, 252),
                card_bg: RgbaColor::new(255, 255, 255, 250),
                card_border: RgbaColor::new(15, 23, 42, 18),
                sidebar_bg: RgbaColor::new(252, 250, 247, 248),
                text_primary: RgbaColor::rgb(28, 25, 23),
                text_secondary: RgbaColor::rgb(120, 113, 108),
                accent_primary: RgbaColor::rgb(79, 70, 229),
                accent_secondary: RgbaColor::rgb(234, 88, 12),
                download_color: RgbaColor::rgb(79, 70, 229),
                upload_color: RgbaColor::rgb(234, 88, 12),
                success_color: RgbaColor::rgb(22, 163, 74),
                warning_color: RgbaColor::rgb(217, 119, 6),
                taskbar_palette: TaskbarColorPalette {
                    upload_arrow_color: RgbaColor::rgb(234, 88, 12),
                    upload_text_color: RgbaColor::rgb(28, 25, 23),
                    download_arrow_color: RgbaColor::rgb(79, 70, 229),
                    download_text_color: RgbaColor::rgb(28, 25, 23),
                    pill_bg_color: RgbaColor::new(255, 254, 252, 242),
                    border_color: RgbaColor::new(28, 25, 23, 24),
                    glow_color: RgbaColor::new(79, 70, 229, 64),
                },
            },
            ThemePreset {
                id: "mint-breeze".to_string(),
                name: "Mint Breeze".to_string(),
                tagline: "Airy mint, deep teal & violet".to_string(),
                is_dark: false,
                default_backdrop: BackdropMode::VibrantSolid,
                window_bg: RgbaColor::new(241, 247, 246, 250),
                window_bg_secondary: RgbaColor::new(233, 243, 241, 252),
                card_bg: RgbaColor::new(255, 255, 255, 250),
                card_border: RgbaColor::new(15, 23, 42, 18),
                sidebar_bg: RgbaColor::new(245, 250, 249, 248),
                text_primary: RgbaColor::rgb(15, 23, 42),
                text_secondary: RgbaColor::rgb(82, 101, 106),
                accent_primary: RgbaColor::rgb(13, 148, 136),
                accent_secondary: RgbaColor::rgb(124, 58, 237),
                download_color: RgbaColor::rgb(13, 148, 136),
                upload_color: RgbaColor::rgb(124, 58, 237),
                success_color: RgbaColor::rgb(5, 150, 105),
                warning_color: RgbaColor::rgb(217, 119, 6),
                taskbar_palette: TaskbarColorPalette {
                    upload_arrow_color: RgbaColor::rgb(124, 58, 237),
                    upload_text_color: RgbaColor::rgb(15, 23, 42),
                    download_arrow_color: RgbaColor::rgb(13, 148, 136),
                    download_text_color: RgbaColor::rgb(15, 23, 42),
                    pill_bg_color: RgbaColor::new(255, 255, 255, 242),
                    border_color: RgbaColor::new(15, 23, 42, 24),
                    glow_color: RgbaColor::new(13, 148, 136, 64),
                },
            },
            ThemePreset {
                id: "soft-lavender".to_string(),
                name: "Soft Lavender".to_string(),
                tagline: "Clean lavender, electric purple & sky blue".to_string(),
                is_dark: false,
                default_backdrop: BackdropMode::VibrantSolid,
                window_bg: RgbaColor::new(245, 243, 250, 250),
                window_bg_secondary: RgbaColor::new(238, 234, 247, 252),
                card_bg: RgbaColor::new(255, 255, 255, 250),
                card_border: RgbaColor::new(15, 23, 42, 18),
                sidebar_bg: RgbaColor::new(248, 246, 252, 248),
                text_primary: RgbaColor::rgb(30, 27, 75),
                text_secondary: RgbaColor::rgb(107, 101, 142),
                accent_primary: RgbaColor::rgb(124, 58, 237),
                accent_secondary: RgbaColor::rgb(2, 132, 199),
                download_color: RgbaColor::rgb(124, 58, 237),
                upload_color: RgbaColor::rgb(2, 132, 199),
                success_color: RgbaColor::rgb(5, 150, 105),
                warning_color: RgbaColor::rgb(217, 119, 6),
                taskbar_palette: TaskbarColorPalette {
                    upload_arrow_color: RgbaColor::rgb(2, 132, 199),
                    upload_text_color: RgbaColor::rgb(30, 27, 75),
                    download_arrow_color: RgbaColor::rgb(124, 58, 237),
                    download_text_color: RgbaColor::rgb(30, 27, 75),
                    pill_bg_color: RgbaColor::new(255, 255, 255, 242),
                    border_color: RgbaColor::new(30, 27, 75, 24),
                    glow_color: RgbaColor::new(124, 58, 237, 64),
                },
            },
        ]
    }

    pub fn builtin_presets() -> Vec<ThemePreset> {
        let mut list = vec![Self::flagship_light(), Self::flagship_dark()];
        list.extend(Self::more_themes_presets());
        list
    }
}

const fn default_schema_zero() -> u32 {
    0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    #[serde(default = "default_schema_zero")]
    pub config_schema_version: u32,
    /// `"system"` (default, tracks Windows Light/Dark), `"light"`, `"dark"`, or `"preset"` (More/Custom).
    pub theme_mode: String,
    pub active_theme_id: String,
    /// `"colorful"` (default) or `"monochrome"`.
    pub icon_style: String,
    pub backdrop_mode: BackdropMode,
    pub window_opacity: f32,
    pub unit_mode: UnitMode,
    pub decimal_precision: u8,
    pub show_idle_lt_point_one: bool,
    pub refresh_interval_ms: u64,
    pub adapter_filter: AdapterFilterMode,
    pub show_virtual_adapters: bool,
    pub auto_hide_fullscreen: bool,
    pub hide_when_network_off: bool,
    pub ultra_widget_ram_mode: bool,
    pub start_with_windows: bool,
    pub app_font_family: String,
    pub language: String,
    pub time_format: TimeFormat,
    pub date_format: DateFormat,
    pub enable_app_tracker: bool,
    pub enable_per_app_tracker: bool,
    pub custom_live_minutes: u32,
    pub live_retention_minutes: u32,
    pub sync_widget_colors_with_theme: bool,
    pub auto_check_updates: bool,
    pub last_update_check_ts: i64,
    pub skipped_update_version: String,
    pub widget_mode: WidgetMode,
    pub floating: FloatingConfig,
    pub taskbar: TaskbarAppearance,
    pub custom_themes: Vec<ThemePreset>,
}

impl Default for AppConfig {
    fn default() -> Self {
        let initial_theme_id = if ThemePreset::is_windows_apps_light() {
            "fluent-light"
        } else {
            "fluent-dark"
        };
        let mut cfg = Self {
            config_schema_version: 2,
            theme_mode: "system".to_string(),
            active_theme_id: initial_theme_id.to_string(),
            icon_style: "colorful".to_string(),
            backdrop_mode: BackdropMode::VibrantSolid,
            window_opacity: 0.86,
            unit_mode: UnitMode::AutoBits,
            decimal_precision: 1,
            show_idle_lt_point_one: false,
            refresh_interval_ms: 1000,
            adapter_filter: AdapterFilterMode::VpnAwarePhysical,
            show_virtual_adapters: false,
            auto_hide_fullscreen: true,
            hide_when_network_off: true,
            ultra_widget_ram_mode: false,
            start_with_windows: false,
            app_font_family: "Segoe UI Variable".to_string(),
            language: "en".to_string(),
            time_format: TimeFormat::Hour24,
            date_format: DateFormat::DmyDash,
            enable_app_tracker: true,
            enable_per_app_tracker: false,
            custom_live_minutes: 15,
            live_retention_minutes: 60,
            sync_widget_colors_with_theme: true,
            auto_check_updates: true,
            last_update_check_ts: 0,
            skipped_update_version: String::new(),
            widget_mode: WidgetMode::DockedTaskbar,
            floating: FloatingConfig::default(),
            taskbar: TaskbarAppearance::default(),
            custom_themes: Vec::new(),
        };
        cfg.set_theme_mode("system");
        cfg
    }
}

/// Appends a timestamped line to `data_dir()/net_debug.log`, rotating cleanly if size > 128 KB.
pub fn log_debug(msg: &str) {
    let log_path = AppConfig::data_dir().join("net_debug.log");
    if let Ok(meta) = fs::metadata(&log_path) {
        if meta.len() >= 128 * 1024 {
            let old_path = AppConfig::data_dir().join("net_debug.old.log");
            let _ = fs::remove_file(&old_path);
            let _ = fs::rename(&log_path, &old_path);
        }
    }
    let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&log_path) {
        let _ = writeln!(f, "[{ts}] {msg}");
    }
}

fn dir_is_writable(dir: &Path) -> bool {
    if fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(format!(".netspeed_write_probe_{}", std::process::id()));
    match OpenOptions::new().create(true).write(true).truncate(true).open(&probe) {
        Ok(f) => {
            drop(f);
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

impl AppConfig {
    /// Stores `config.toml`, `net_debug.log`, runtime status files, and the 4 SQLite WAL DBs inside
    /// `<install_dir>\data\`, falling back to `%LOCALAPPDATA%\NetSpeedDash\data\` only if
    /// `<install_dir>\data\` is read-only.
    pub fn data_dir() -> PathBuf {
        RESOLVED_DATA_DIR
            .get_or_init(|| {
                if let Ok(exe) = std::env::current_exe() {
                    if let Some(exe_dir) = exe.parent() {
                        let candidate = exe_dir.join("data");
                        if dir_is_writable(&candidate) {
                            return candidate;
                        }
                    }
                }
                if let Some(local) = std::env::var_os("LOCALAPPDATA") {
                    let p = PathBuf::from(local).join("NetSpeedDash").join("data");
                    let _ = fs::create_dir_all(&p);
                    if !p.as_os_str().is_empty() {
                        return p;
                    }
                }
                if let Some(profile) = std::env::var_os("USERPROFILE") {
                    let p = PathBuf::from(profile)
                        .join("AppData")
                        .join("Local")
                        .join("NetSpeedDash")
                        .join("data");
                    let _ = fs::create_dir_all(&p);
                    return p;
                }
                PathBuf::from("data")
            })
            .clone()
    }

    pub fn config_dir() -> PathBuf {
        Self::data_dir()
    }

    pub fn config_file_path() -> PathBuf {
        Self::data_dir().join("config.toml")
    }

    /// Migrates legacy `NetSpeed Monitor\data\`, install-root, and `%LOCALAPPDATA%\NetPulse` files
    /// (including SQLite `-wal` and `-shm` sidecar files) into `data_dir()` BEFORE opening any DBs
    /// on first launch, strictly preserving existing target files without overwriting.
    pub fn migrate_legacy_data_if_needed() {
        if std::env::var_os("NETSPEEDDASH_SKIP_MIGRATION").is_some() {
            return;
        }
        let dst_dir = Self::data_dir();
        // Fast path: once config.toml AND network_usage.db already exist in data_dir(), skip legacy directory probing.
        if dst_dir.join("config.toml").is_file() && dst_dir.join("network_usage.db").is_file() {
            return;
        }
        let _ = fs::create_dir_all(&dst_dir);
        let mut legacy_dirs = Vec::new();
        if let Ok(exe) = std::env::current_exe() {
            if let Some(exe_dir) = exe.parent() {
                legacy_dirs.push(exe_dir.to_path_buf());
            }
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            let local_p = PathBuf::from(&local);
            // Prioritize previous NetSpeed Monitor install folder data/ so existing users keep all history
            legacy_dirs.push(local_p.join("Programs").join("NetSpeed Monitor").join("data"));
            legacy_dirs.push(local_p.join("NetSpeed Monitor").join("data"));
            legacy_dirs.push(local_p.join("NetSpeed Monitor"));
            legacy_dirs.push(local_p.join("NetSpeedMonitor").join("NetSpeed Monitor").join("data"));
            legacy_dirs.push(local_p.join("NetSpeedMonitor").join("NetSpeed Monitor"));
            legacy_dirs.push(local_p.join("NetPulse").join("NetPulse").join("config"));
            legacy_dirs.push(local_p.join("NetPulse").join("NetPulse").join("data"));
            legacy_dirs.push(local_p.join("NetPulse"));
        }

        // Copy config.toml and SQLite WAL databases (+ -wal / -shm sidecars) BEFORE opening any DB,
        // strictly only when the target file does not yet exist.
        const DB_FILES: &[&str] = &[
            "network_usage.db",
            "apps_usage.db",
            "windows_usage.db",
            "live_history.db",
            "speedtest_history.db",
        ];

        for legacy_dir in &legacy_dirs {
            if *legacy_dir == dst_dir || !legacy_dir.is_dir() {
                continue;
            }
            let cfg_src = legacy_dir.join("config.toml");
            let cfg_dst = dst_dir.join("config.toml");
            if cfg_src.is_file() && !cfg_dst.exists() {
                let _ = fs::copy(&cfg_src, &cfg_dst);
            }
            for &db_name in DB_FILES {
                let src = legacy_dir.join(db_name);
                let dst = dst_dir.join(db_name);
                if src.is_file() && !dst.exists() && fs::copy(&src, &dst).is_ok() {
                    for suffix in ["-wal", "-shm"] {
                        let sidecar = format!("{db_name}{suffix}");
                        let ws = legacy_dir.join(&sidecar);
                        let wd = dst_dir.join(&sidecar);
                        if ws.is_file() && !wd.exists() {
                            let _ = fs::copy(&ws, &wd);
                        }
                    }
                }
            }
        }

        // Split legacy monolithic app_usage.db into network_usage.db + apps_usage.db once
        let net_db_path = crate::db::NetworkUsageDb::default_path();
        if !net_db_path.exists() {
            let mut app_db_candidates = vec![dst_dir.join("app_usage.db")];
            for legacy_dir in &legacy_dirs {
                app_db_candidates.push(legacy_dir.join("app_usage.db"));
            }
            if let Some(src_app_db) = app_db_candidates.into_iter().find(|p| p.is_file()) {
                if let Ok(net_db) = crate::db::NetworkUsageDb::open_default() {
                    let _ = net_db.import_from_legacy_app_db(&src_app_db);
                }
                if let Ok(apps_db) = crate::db::AppsUsageDb::open_default() {
                    let _ = apps_db.import_from_legacy_app_db(&src_app_db);
                }
            }
        }
    }

    pub fn load_or_default() -> Self {
        let primary = Self::config_file_path();
        let mut cfg = if primary.exists() {
            let mut loaded = Self::load_from_path(&primary);
            let canonical_theme = ThemePreset::canonical_id(&loaded.active_theme_id).to_string();
            if canonical_theme != loaded.active_theme_id {
                loaded.active_theme_id = canonical_theme;
            }
            if loaded.config_schema_version < 1 {
                // One-time v1.0.0 visual defaults normalization preserving user data & preferences
                loaded.config_schema_version = 1;
                loaded.show_idle_lt_point_one = false;
                loaded.taskbar.auto_dark_light_taskbar = false;
                loaded.sync_widget_colors_with_theme = true;
                loaded.window_opacity = 0.86;
                loaded.hide_when_network_off = true;
                loaded.custom_live_minutes = loaded.custom_live_minutes.clamp(1, 180);
                loaded.live_retention_minutes = loaded.live_retention_minutes.clamp(60, 180);
            }
            if loaded.config_schema_version < 2 {
                loaded.config_schema_version = 2;
                if loaded.icon_style != "monochrome" {
                    loaded.icon_style = "colorful".to_string();
                }
                if loaded.active_theme_id == "fluent-light" {
                    loaded.theme_mode = "light".to_string();
                } else if loaded.active_theme_id == "fluent-dark" {
                    loaded.theme_mode = "dark".to_string();
                } else if loaded.active_theme_id.is_empty() {
                    loaded.set_theme_mode("system");
                } else {
                    loaded.theme_mode = "preset".to_string();
                    let tid = loaded.active_theme_id.clone();
                    loaded.apply_theme(&tid);
                }
                let _ = loaded.save_atomic();
            }
            loaded
        } else {
            let mut def = Self::default();
            def.language = crate::i18n::detect_system_language().id().to_string();
            def
        };
        if cfg.icon_style != "monochrome" {
            cfg.icon_style = "colorful".to_string();
        }
        if !matches!(
            cfg.theme_mode.as_str(),
            "system" | "light" | "dark" | "preset"
        ) {
            cfg.theme_mode = "preset".to_string();
        }
        cfg.language = crate::i18n::Language::normalize_code(&cfg.language).to_string();
        cfg.custom_live_minutes = cfg.custom_live_minutes.clamp(1, 180);
        cfg.live_retention_minutes = cfg.live_retention_minutes.max(60).clamp(60, 180);
        cfg.taskbar.arrow_speed_gap_px = cfg.taskbar.arrow_speed_gap_px.clamp(2, 10);
        cfg.taskbar.static_arrow_speed_gap_px = cfg.taskbar.static_arrow_speed_gap_px.clamp(2, 10);
        cfg.app_font_family = crate::fonts::sanitize_font_family(&cfg.app_font_family);
        cfg.taskbar.font_family = crate::fonts::sanitize_font_family(&cfg.taskbar.font_family);
        cfg.taskbar.ensure_taskbar_contrast();
        cfg
    }

    pub fn load_from_path(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(content) => {
                let has_static_key = content.contains("static_arrow_speed_gap_px");
                let mut loaded = toml::from_str::<AppConfig>(&content).unwrap_or_default();
                // Seamless upgrade migration: if an older config had `dynamic_arrow_spacing = false`
                // and customized `arrow_speed_gap_px` (e.g. `2`), carry it into `static_arrow_speed_gap_px`!
                if !has_static_key && !loaded.taskbar.dynamic_arrow_spacing {
                    loaded.taskbar.static_arrow_speed_gap_px =
                        loaded.taskbar.arrow_speed_gap_px.clamp(2, 10);
                    loaded.taskbar.arrow_speed_gap_px = 4;
                }
                loaded.language = crate::i18n::Language::normalize_code(&loaded.language).to_string();
                loaded
            }
            Err(_) => Self::default(),
        }
    }

    pub fn save_atomic(&self) -> Result<(), String> {
        self.save_atomic_to(&Self::config_file_path())
    }

    pub fn save_atomic_to(&self, path: &Path) -> Result<(), String> {
        let parent = path
            .parent()
            .ok_or_else(|| "Invalid config path".to_string())?;
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;

        let serialized = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        let tmp_path = parent.join(format!(
            "{}.{}.tmp",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("config.toml"),
            std::process::id()
        ));

        {
            let mut file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&tmp_path)
                .map_err(|e| e.to_string())?;
            file.write_all(serialized.as_bytes())
                .map_err(|e| e.to_string())?;
            file.sync_all().map_err(|e| e.to_string())?;
        }

        if path.exists() {
            if let Err(_rename_err) = fs::rename(&tmp_path, path) {
                let _ = fs::remove_file(path);
                fs::rename(&tmp_path, path).map_err(|e| e.to_string())?;
            }
        } else {
            fs::rename(&tmp_path, path).map_err(|e| e.to_string())?;
        }

        Ok(())
    }

    pub fn all_themes(&self) -> Vec<ThemePreset> {
        let mut list = ThemePreset::builtin_presets();
        list.extend(self.custom_themes.iter().cloned());
        list
    }

    pub fn uses_flagship_theme_mode(&self) -> bool {
        matches!(self.theme_mode.as_str(), "system" | "light" | "dark")
    }

    pub fn set_theme_mode(&mut self, mode: &str) {
        let normalized = match mode {
            "light" => "light",
            "dark" => "dark",
            _ => "system",
        };
        self.theme_mode = normalized.to_string();
        let theme = match normalized {
            "light" => ThemePreset::flagship_light(),
            "dark" => ThemePreset::flagship_dark(),
            _ => {
                if ThemePreset::is_windows_apps_light() {
                    ThemePreset::flagship_light()
                } else {
                    ThemePreset::flagship_dark()
                }
            }
        };
        self.active_theme_id = theme.id.clone();
        if self.sync_widget_colors_with_theme {
            self.taskbar.apply_palette(&theme.taskbar_palette);
            self.taskbar.dark_palette = Some(theme.dark_taskbar_palette());
            self.taskbar.light_palette = Some(theme.light_taskbar_palette());
            self.taskbar.ensure_taskbar_contrast();
        }
    }

    pub fn toggle_flagship_light_dark(&mut self) {
        if self.resolve_theme().is_dark {
            self.set_theme_mode("light");
        } else {
            self.set_theme_mode("dark");
        }
    }

    pub fn resolve_theme(&self) -> ThemePreset {
        match self.theme_mode.as_str() {
            "light" => return ThemePreset::flagship_light(),
            "dark" => return ThemePreset::flagship_dark(),
            "system" => {
                return if ThemePreset::is_windows_apps_light() {
                    ThemePreset::flagship_light()
                } else {
                    ThemePreset::flagship_dark()
                };
            }
            _ => {}
        }
        let canon = ThemePreset::canonical_id(&self.active_theme_id);
        self.all_themes()
            .into_iter()
            .find(|t| t.id == self.active_theme_id || t.id == canon)
            .unwrap_or_else(|| ThemePreset::builtin_presets()[0].clone())
    }

    /// Returns calibrated window surface alpha (`0.20..=1.0`, or `1.0` for `Solid` backdrop).
    pub fn effective_surface_opacity(&self, _theme: &ThemePreset) -> f32 {
        if self.backdrop_mode == BackdropMode::VibrantSolid {
            return 1.0;
        }
        self.window_opacity.clamp(0.20, 1.0)
    }

    pub fn apply_theme(&mut self, theme_id: &str) -> bool {
        let canon = ThemePreset::canonical_id(theme_id);
        if let Some(theme) = self
            .all_themes()
            .into_iter()
            .find(|t| t.id == theme_id || t.id == canon)
        {
            self.active_theme_id = theme.id.clone();
            self.theme_mode = match theme.id.as_str() {
                "fluent-light" => "light".to_string(),
                "fluent-dark" => "dark".to_string(),
                _ => "preset".to_string(),
            };
            // Preserve the user's selected backdrop (Solid/Mica/Acrylic) across built-in color
            // themes; only custom/imported themes carry their own saved backdrop preference.
            if theme.id.starts_with("custom-") || theme.id.starts_with("imported-") {
                self.backdrop_mode = theme.default_backdrop;
            }
            if self.sync_widget_colors_with_theme {
                self.taskbar.apply_palette(&theme.taskbar_palette);
                self.taskbar.dark_palette = Some(theme.dark_taskbar_palette());
                self.taskbar.light_palette = Some(theme.light_taskbar_palette());
                self.taskbar.ensure_taskbar_contrast();
            }
            true
        } else {
            false
        }
    }

    /// Resets Appearance settings (colors, icons, typography, spacing, layout, pill style,
    /// floating widget options, units, and offsets) cleanly back to the active theme defaults.
    pub fn reset_appearance_to_defaults(&mut self) {
        let theme = self.resolve_theme();
        self.sync_widget_colors_with_theme = true;
        self.widget_mode = WidgetMode::DockedTaskbar;
        self.floating = FloatingConfig::default();
        self.unit_mode = UnitMode::AutoBits;
        self.decimal_precision = 1;
        self.show_idle_lt_point_one = false;
        self.taskbar = TaskbarAppearance::default();
        self.taskbar.apply_palette(&theme.taskbar_palette);
        self.taskbar.dark_palette = Some(theme.dark_taskbar_palette());
        self.taskbar.light_palette = Some(theme.light_taskbar_palette());
        self.taskbar.ensure_taskbar_contrast();
    }

    pub fn save_custom_theme(&mut self, mut preset: ThemePreset) {
        if preset.id.trim().is_empty() {
            preset.id = format!(
                "custom-{}",
                preset
                    .name
                    .to_lowercase()
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                    .collect::<String>()
            );
        }
        if let Some(existing) = self.custom_themes.iter_mut().find(|t| t.id == preset.id) {
            *existing = preset.clone();
        } else {
            self.custom_themes.push(preset.clone());
        }
        self.theme_mode = "preset".to_string();
        self.active_theme_id = preset.id;
    }

    pub fn delete_custom_theme(&mut self, theme_id: &str) -> bool {
        let prev_len = self.custom_themes.len();
        self.custom_themes.retain(|t| t.id != theme_id);
        let removed = self.custom_themes.len() < prev_len;
        if removed && self.active_theme_id == theme_id {
            self.set_theme_mode("system");
        }
        removed
    }

    pub fn export_theme_json(&self, theme_id: &str) -> Result<String, String> {
        let theme = self
            .all_themes()
            .into_iter()
            .find(|t| t.id == theme_id)
            .ok_or_else(|| format!("Theme '{theme_id}' not found"))?;
        serde_json::to_string_pretty(&theme).map_err(|e| e.to_string())
    }

    pub fn import_theme_json(&mut self, json_str: &str) -> Result<ThemePreset, String> {
        let mut theme: ThemePreset =
            serde_json::from_str(json_str).map_err(|e| format!("Invalid theme JSON: {e}"))?;
        if ThemePreset::builtin_presets()
            .iter()
            .any(|b| b.id == theme.id)
        {
            theme.id = format!("imported-{}", theme.id);
        }
        self.save_custom_theme(theme.clone());
        Ok(theme)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_roundtrip_and_hsva() {
        let c = RgbaColor::from_hex("#00F0FF").unwrap();
        assert_eq!(c, RgbaColor::new(0, 240, 255, 255));
        assert_eq!(c.to_hex(), "#00F0FF");

        let c2 = RgbaColor::from_hex("#FF2E93AA").unwrap();
        assert_eq!(c2, RgbaColor::new(255, 46, 147, 170));
        assert_eq!(c2.to_hex_rgba(), "#FF2E93AA");

        let (h, s, v, a) = c2.to_hsva();
        let rebuilt = RgbaColor::from_hsva(h, s, v, a);
        assert!((rebuilt.r as i16 - c2.r as i16).abs() <= 1);
        assert!((rebuilt.g as i16 - c2.g as i16).abs() <= 1);
        assert!((rebuilt.b as i16 - c2.b as i16).abs() <= 1);
        assert!((rebuilt.a as i16 - c2.a as i16).abs() <= 1);
    }

    #[test]
    fn builtin_themes_unique_and_valid() {
        let presets = ThemePreset::builtin_presets();
        assert_eq!(presets.len(), 18);
        assert_eq!(presets.iter().filter(|t| t.is_dark).count(), 9);
        assert_eq!(presets.iter().filter(|t| !t.is_dark).count(), 9);
        assert_eq!(presets[0].id, "fluent-light");
        assert_eq!(presets[1].id, "fluent-dark");
        let more = ThemePreset::more_themes_presets();
        assert_eq!(more.len(), 16);
        assert_eq!(more.iter().filter(|t| t.is_dark).count(), 8);
        assert_eq!(more.iter().filter(|t| !t.is_dark).count(), 8);
        let mut ids = std::collections::HashSet::new();
        for p in &presets {
            assert!(ids.insert(p.id.clone()), "Duplicate theme id {}", p.id);
            assert!(!p.name.is_empty());
            assert!(
                p.taskbar_palette
                    .pill_bg_color
                    .contrast_ratio(p.taskbar_palette.upload_text_color)
                    >= 4.5,
                "Poor contrast in theme {}",
                p.id
            );
            // Enforce whisper-thin neutral borders (no loud opaque wireframe borders)
            assert!(
                p.card_border.a <= 24,
                "Theme {} card_border alpha {} too harsh",
                p.id,
                p.card_border.a
            );
        }
    }

    #[test]
    fn legacy_theme_aliases_resolve_cleanly_and_sync_flag_respected() {
        let mut cfg = AppConfig::default();
        assert_eq!(cfg.theme_mode, "system");
        assert!(cfg.uses_flagship_theme_mode());
        let was_dark = cfg.resolve_theme().is_dark;
        cfg.toggle_flagship_light_dark();
        assert_ne!(cfg.resolve_theme().is_dark, was_dark);
        assert!(cfg.uses_flagship_theme_mode());

        assert!(cfg.apply_theme("midnight-nebula"));
        assert_eq!(cfg.active_theme_id, "midnight-nebula");
        assert!(!cfg.uses_flagship_theme_mode());
        assert!(cfg.apply_theme("solar-pop"));
        assert_eq!(cfg.active_theme_id, "warm-ivory");
        assert!(cfg.apply_theme("prism-daylight"));
        assert_eq!(cfg.active_theme_id, "daylight-frost");
        assert!(cfg.apply_theme("stealth-oled"));
        assert_eq!(cfg.active_theme_id, "pure-oled");

        // When sync_widget_colors_with_theme is OFF, custom widget colors stay intact across theme changes
        let custom_up = RgbaColor::rgb(12, 234, 56);
        cfg.sync_widget_colors_with_theme = false;
        cfg.taskbar.upload_arrow_color = custom_up;
        assert!(cfg.apply_theme("graphite-pro"));
        assert_eq!(cfg.active_theme_id, "graphite-pro");
        assert_eq!(cfg.taskbar.upload_arrow_color, custom_up);
    }

    #[test]
    fn taskbar_contrast_guard_fixes_dark_on_dark() {
        let mut tb = TaskbarAppearance::default();
        tb.pill_bg_color = RgbaColor::new(15, 23, 42, 230);
        tb.pill_opacity = 0.85;
        tb.upload_text_color = RgbaColor::rgb(20, 20, 30);
        tb.download_text_color = RgbaColor::rgb(25, 25, 35);
        tb.ensure_taskbar_contrast();
        assert_eq!(tb.upload_text_color, RgbaColor::rgb(248, 250, 252));
        assert_eq!(tb.download_text_color, RgbaColor::rgb(248, 250, 252));
    }

    #[test]
    fn config_toml_roundtrip_and_theme_json() {
        let tmp = std::env::temp_dir().join(format!("netspeed_cfg_test_{}.toml", std::process::id()));
        let mut cfg = AppConfig::default();
        assert!(!cfg.show_virtual_adapters);
        assert!(!cfg.ultra_widget_ram_mode);
        cfg.ultra_widget_ram_mode = true;
        cfg.unit_mode = UnitMode::FixedMBps;
        cfg.decimal_precision = 2;
        cfg.taskbar.arrow_pack = ArrowPack::LightningBolt;
        cfg.apply_theme("porcelain-studio");
        cfg.save_atomic_to(&tmp).unwrap();

        let loaded = AppConfig::load_from_path(&tmp);
        assert!(loaded.ultra_widget_ram_mode);
        assert_eq!(loaded.active_theme_id, "porcelain-studio");
        assert_eq!(loaded.unit_mode, UnitMode::FixedMBps);
        assert_eq!(loaded.decimal_precision, 2);
        assert_eq!(loaded.taskbar.arrow_pack, ArrowPack::LightningBolt);

        let json = loaded.export_theme_json("porcelain-studio").unwrap();
        let mut cfg2 = AppConfig::default();
        let imported = cfg2.import_theme_json(&json).unwrap();
        assert_eq!(imported.id, "imported-porcelain-studio");
        assert_eq!(cfg2.active_theme_id, "imported-porcelain-studio");
        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn custom_theme_create_and_delete_persists() {
        let tmp = std::env::temp_dir().join(format!(
            "netspeed_custom_theme_del_{}.toml",
            std::process::id()
        ));
        let mut cfg = AppConfig::default();
        let mut custom = cfg.resolve_theme();
        custom.id = String::new();
        custom.name = "My Dusk".to_string();
        cfg.save_custom_theme(custom);
        assert_eq!(cfg.active_theme_id, "custom-my-dusk");
        cfg.save_atomic_to(&tmp).unwrap();

        let mut loaded = AppConfig::load_from_path(&tmp);
        assert_eq!(loaded.custom_themes.len(), 1);
        assert!(loaded.delete_custom_theme("custom-my-dusk"));
        assert!(loaded.custom_themes.is_empty());
        assert_eq!(loaded.theme_mode, "system");
        assert!(
            loaded.active_theme_id == "fluent-light" || loaded.active_theme_id == "fluent-dark"
        );
        loaded.save_atomic_to(&tmp).unwrap();

        let reloaded = AppConfig::load_from_path(&tmp);
        assert!(reloaded.custom_themes.is_empty());
        assert_eq!(reloaded.theme_mode, "system");
        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn reset_appearance_restores_theme_defaults() {
        let mut cfg = AppConfig::default();
        cfg.apply_theme("graphite-pro");
        cfg.sync_widget_colors_with_theme = false;
        cfg.widget_mode = WidgetMode::Floating;
        cfg.taskbar.offset_x = 42;
        cfg.taskbar.hide_kbps = true;
        cfg.taskbar.enable_color_coding = true;
        cfg.taskbar.dynamic_arrow_spacing = false;
        cfg.taskbar.set_active_arrow_speed_gap_px(2);
        cfg.taskbar.dynamic_arrow_spacing = true;
        cfg.taskbar.set_active_arrow_speed_gap_px(9);
        assert_eq!(cfg.taskbar.arrow_speed_gap_px, 9);
        assert_eq!(cfg.taskbar.static_arrow_speed_gap_px, 2);

        cfg.reset_appearance_to_defaults();
        assert!(cfg.sync_widget_colors_with_theme);
        assert_eq!(cfg.widget_mode, WidgetMode::DockedTaskbar);
        assert_eq!(cfg.taskbar.offset_x, 0);
        assert!(!cfg.taskbar.hide_kbps);
        assert!(!cfg.taskbar.enable_color_coding);
        assert!(!cfg.taskbar.dynamic_arrow_spacing);
        assert_eq!(cfg.taskbar.arrow_speed_gap_px, 4);
        assert_eq!(cfg.taskbar.static_arrow_speed_gap_px, 4);
        assert_eq!(
            cfg.taskbar.download_arrow_color,
            cfg.resolve_theme().taskbar_palette.download_arrow_color
        );
    }

    #[test]
    fn unit_and_mode_aliases_parse() {
        for mode in [
            UnitMode::AutoBits,
            UnitMode::AutoBytes,
            UnitMode::FixedKbps,
            UnitMode::FixedMbps,
            UnitMode::FixedKBps,
            UnitMode::FixedMBps,
        ] {
            assert_eq!(UnitMode::from_id(mode.id()), mode);
        }
        assert_eq!(UnitMode::from_id("kbps"), UnitMode::FixedKbps);
        assert_eq!(UnitMode::from_id("mbps"), UnitMode::FixedMbps);
        assert_eq!(UnitMode::from_id("kbs"), UnitMode::FixedKBps);
        assert_eq!(UnitMode::from_id("mbs"), UnitMode::FixedMBps);
        assert_eq!(
            LayoutMode::from_id("one_line"),
            LayoutMode::SingleLineHorizontal
        );
        assert_eq!(AppConfig::default().backdrop_mode, BackdropMode::VibrantSolid);
        assert_eq!(BackdropMode::from_id("mica_alt"), BackdropMode::Mica);
        assert_eq!(BackdropMode::from_id("unknown"), BackdropMode::VibrantSolid);
    }

    #[test]
    fn legacy_language_short_codes_migrate_on_config_load() {
        let dir = std::env::temp_dir().join(format!("netspeeddash_lang_mig_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let cfg_path = dir.join("config.toml");
        for (saved, expected) in [("ta", "ta-IN"), ("ru", "ru-RU"), ("zh", "zh-CN"), ("zh-HK", "zh-TW"), ("sl", "sl-SI"), ("hu", "hu-HU")] {
            std::fs::write(&cfg_path, format!("language = \"{saved}\"\n")).unwrap();
            let loaded = AppConfig::load_from_path(&cfg_path);
            assert_eq!(loaded.language, expected, "Expected `{saved}` to migrate to `{expected}`");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
