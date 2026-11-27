use crate::config::{
    AppConfig, ArrowPack, FloatingStyle, FontWeightOption, LayoutMode, RgbaColor,
    TaskbarColorPalette, UnitMode, WidgetMode,
};
use crate::format::{format_speed_with_options, speed_color_for_bps, SpeedFormatOptions};
use crate::icons::{arrow_text_badge, IconBitmapCache, RenderedIcon};
use crate::network::speed::SpeedSample;
use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use windows::core::{s, w, HSTRING, Interface, GUID, HRESULT};
use windows::Win32::Foundation::{COLORREF, HMODULE, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DCRenderTarget, ID2D1Factory, ID2D1SolidColorBrush, D2D1_DRAW_TEXT_OPTIONS_NONE,
    D2D1_FACTORY_TYPE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_SOFTWARE,
    D2D1_RENDER_TARGET_USAGE_NONE, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteFactory, IDWriteTextFormat, IDWriteTextLayout, IDWriteTypography, DWRITE_FACTORY_TYPE,
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_FEATURE, DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_LIGHT, DWRITE_FONT_WEIGHT_MEDIUM,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE, DWRITE_TRIMMING,
    DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW,
    GetGlyphOutlineW, GetTextMetricsW, SelectObject, SetBkMode, SetTextColor, AC_SRC_ALPHA,
    AC_SRC_OVER, ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CALCRECT,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_NOPREFIX as DT_NP, DT_SINGLELINE, DT_VCENTER,
    FF_DONTCARE, FIXED, GGO_GRAY8_BITMAP, GGO_METRICS, GLYPHMETRICS, HBITMAP, HDC, HFONT, HGDIOBJ,
    MAT2, OUT_TT_PRECIS, TEXTMETRICW, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE,
    REG_DWORD, REG_VALUE_TYPE,
};
use windows::Win32::UI::WindowsAndMessaging::{UpdateLayeredWindow, ULW_ALPHA};

const GDI_ERROR_U32: u32 = u32::MAX;

/// Queries Windows Personalize `SystemUsesLightTheme` (0 = Dark taskbar, 1 = Light taskbar).
pub fn is_windows_taskbar_light() -> bool {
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
        return false;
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

    for name in [w!("SystemUsesLightTheme"), w!("AppsUseLightTheme")] {
        let mut val = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        let mut kind = REG_VALUE_TYPE::default();
        if unsafe {
            RegQueryValueExW(
                hkey,
                name,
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
    }
    false
}

/// Pure-CPU 32-bit top-down premultiplied BGRA DIB surface (`0` GPU/Direct2D/D3D11 handles).
pub struct CpuSurface {
    pub cap_w: i32,
    pub cap_h: i32,
    pub hdc: HDC,
    pub hbitmap: HBITMAP,
    pub old_obj: HGDIOBJ,
    pub bits: *mut u32,
}

impl CpuSurface {
    pub fn create(cap_w: i32, cap_h: i32) -> Result<Self, String> {
        let cap_w = cap_w.max(1);
        let cap_h = cap_h.max(1);

        let hdc = unsafe { CreateCompatibleDC(None) };
        if hdc.is_invalid() {
            return Err("CreateCompatibleDC failed".to_string());
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: cap_w,
                biHeight: -cap_h, // top-down BGRA DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits_ptr: *mut c_void = std::ptr::null_mut();
        let hbitmap =
            unsafe { CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) }
                .map_err(|e| {
                    let _ = unsafe { DeleteDC(hdc) };
                    format!("CreateDIBSection failed: {e}")
                })?;

        if bits_ptr.is_null() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(hbitmap.0));
                let _ = DeleteDC(hdc);
            }
            return Err("CreateDIBSection returned null pixel buffer".to_string());
        }

        let old_obj = unsafe { SelectObject(hdc, HGDIOBJ(hbitmap.0)) };
        let total = (cap_w as usize) * (cap_h as usize);
        unsafe {
            std::slice::from_raw_parts_mut(bits_ptr as *mut u32, total).fill(0);
        }

        Ok(Self {
            cap_w,
            cap_h,
            hdc,
            hbitmap,
            old_obj,
            bits: bits_ptr as *mut u32,
        })
    }

    #[inline]
    pub fn pixels_mut(&mut self) -> &mut [u32] {
        let total = (self.cap_w as usize) * (self.cap_h as usize);
        // SAFETY: `self.bits` owns `cap_w * cap_h` u32 pixels for the lifetime of `self`.
        unsafe { std::slice::from_raw_parts_mut(self.bits, total) }
    }

    /// Clears `[0..w, 0..h]` to `fill_pixel` (e.g. `0x01000000` 1/255 hit-target or `0x00000000`)
    /// and zeroes any right/bottom margin within high-water-mark capacity.
    pub fn clear_active_rect(&mut self, w: i32, h: i32, fill_pixel: u32) {
        let cw = self.cap_w as usize;
        let ch = self.cap_h as usize;
        let aw = (w.max(0) as usize).min(cw);
        let ah = (h.max(0) as usize).min(ch);
        let buf = self.pixels_mut();
        for y in 0..ah {
            let row = &mut buf[y * cw..(y + 1) * cw];
            row[..aw].fill(fill_pixel);
            if aw < cw {
                row[aw..].fill(0);
            }
        }
        if ah < ch {
            buf[ah * cw..].fill(0);
        }
    }

    #[inline]
    pub fn blend_straight_rgba(dst: &mut u32, r: u8, g: u8, b: u8, a: u8) {
        if a == 0 {
            return;
        }
        let sa = a as u32;
        if sa == 255 {
            *dst = 0xFF00_0000 | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
            return;
        }
        let psr = (r as u32 * sa + 127) / 255;
        let psg = (g as u32 * sa + 127) / 255;
        let psb = (b as u32 * sa + 127) / 255;

        let d = *dst;
        let da = (d >> 24) & 0xFF;
        let dr = (d >> 16) & 0xFF;
        let dg = (d >> 8) & 0xFF;
        let db = d & 0xFF;

        let inv = 255 - sa;
        let oa = (sa + (da * inv + 127) / 255).min(255);
        let or = (psr + (dr * inv + 127) / 255).min(oa);
        let og = (psg + (dg * inv + 127) / 255).min(oa);
        let ob = (psb + (db * inv + 127) / 255).min(oa);
        *dst = (oa << 24) | (or << 16) | (og << 8) | ob;
    }

    #[inline]
    pub fn blend_premul_bgra(dst: &mut u32, sb: u8, sg: u8, sr: u8, sa: u8) {
        if sa == 0 {
            return;
        }
        let sa32 = sa as u32;
        if sa32 == 255 {
            *dst = 0xFF00_0000 | ((sr as u32) << 16) | ((sg as u32) << 8) | (sb as u32);
            return;
        }
        let d = *dst;
        let da = (d >> 24) & 0xFF;
        let dr = (d >> 16) & 0xFF;
        let dg = (d >> 8) & 0xFF;
        let db = d & 0xFF;

        let inv = 255 - sa32;
        let oa = (sa32 + (da * inv + 127) / 255).min(255);
        let or = (sr as u32 + (dr * inv + 127) / 255).min(oa);
        let og = (sg as u32 + (dg * inv + 127) / 255).min(oa);
        let ob = (sb as u32 + (db * inv + 127) / 255).min(oa);
        *dst = (oa << 24) | (or << 16) | (og << 8) | ob;
    }

    /// Analytical SDF rounded rectangle fill with subpixel edge antialiasing.
    pub fn fill_rounded_rect(
        &mut self,
        left: f32,
        top: f32,
        right: f32,
        bottom: f32,
        radius: f32,
        col: RgbaColor,
    ) {
        if col.a == 0 || right <= left || bottom <= top {
            return;
        }
        let cw = self.cap_w;
        let ch = self.cap_h;
        let x0 = (left.floor() as i32 - 1).clamp(0, cw);
        let x1 = (right.ceil() as i32 + 1).clamp(0, cw);
        let y0 = (top.floor() as i32 - 1).clamp(0, ch);
        let y1 = (bottom.ceil() as i32 + 1).clamp(0, ch);

        let cx = (left + right) * 0.5;
        let cy = (top + bottom) * 0.5;
        let half_w = (right - left) * 0.5;
        let half_h = (bottom - top) * 0.5;
        let r = radius.clamp(0.0, half_w.min(half_h));
        let bx = half_w - r;
        let by = half_h - r;

        let stride = cw as usize;
        let buf = self.pixels_mut();

        for py in y0..y1 {
            let fy = py as f32 + 0.5;
            let qy = (fy - cy).abs() - by;
            let row = &mut buf[(py as usize) * stride..(py as usize + 1) * stride];
            for px in x0..x1 {
                let fx = px as f32 + 0.5;
                let qx = (fx - cx).abs() - bx;
                let dist = if qx > 0.0 && qy > 0.0 {
                    (qx * qx + qy * qy).sqrt() - r
                } else {
                    qx.max(qy) - r
                };
                if dist >= 0.65 {
                    continue;
                }
                let cov = (0.5 - dist * 0.85).clamp(0.0, 1.0);
                let eff_a = ((col.a as f32) * cov).round() as u8;
                Self::blend_straight_rgba(&mut row[px as usize], col.r, col.g, col.b, eff_a);
            }
        }
    }

    /// Analytical SDF rounded rectangle stroke (supports hairline borders AND soft wide outer glows).
    #[allow(clippy::too_many_arguments)]
    pub fn stroke_rounded_rect(
        &mut self,
        left: f32,
        top: f32,
        right: f32,
        bottom: f32,
        radius: f32,
        stroke_width: f32,
        col: RgbaColor,
    ) {
        if col.a == 0 || stroke_width <= 0.05 || right <= left || bottom <= top {
            return;
        }
        let half_sw = stroke_width * 0.5;
        let cw = self.cap_w;
        let ch = self.cap_h;
        let pad = half_sw.ceil() as i32 + 2;
        let x0 = (left.floor() as i32 - pad).clamp(0, cw);
        let x1 = (right.ceil() as i32 + pad).clamp(0, cw);
        let y0 = (top.floor() as i32 - pad).clamp(0, ch);
        let y1 = (bottom.ceil() as i32 + pad).clamp(0, ch);

        let cx = (left + right) * 0.5;
        let cy = (top + bottom) * 0.5;
        let half_w = (right - left) * 0.5;
        let half_h = (bottom - top) * 0.5;
        let r = radius.clamp(0.0, half_w.min(half_h));
        let bx = half_w - r;
        let by = half_h - r;
        let feather = if stroke_width > 2.2 { 1.15 } else { 0.72 };

        let stride = cw as usize;
        let buf = self.pixels_mut();

        for py in y0..y1 {
            let fy = py as f32 + 0.5;
            let qy = (fy - cy).abs() - by;
            let row = &mut buf[(py as usize) * stride..(py as usize + 1) * stride];
            for px in x0..x1 {
                let fx = px as f32 + 0.5;
                let qx = (fx - cx).abs() - bx;
                let sdf = if qx > 0.0 && qy > 0.0 {
                    (qx * qx + qy * qy).sqrt() - r
                } else {
                    qx.max(qy) - r
                };
                let ring_dist = sdf.abs() - half_sw;
                if ring_dist >= feather {
                    continue;
                }
                let cov = (0.5 - ring_dist / (feather * 1.35)).clamp(0.0, 1.0);
                let eff_a = ((col.a as f32) * cov).round() as u8;
                Self::blend_straight_rgba(&mut row[px as usize], col.r, col.g, col.b, eff_a);
            }
        }
    }

    /// Analytical SDF filled circle (`cx, cy, radius`).
    pub fn fill_circle(&mut self, cx: f32, cy: f32, radius: f32, col: RgbaColor) {
        self.fill_rounded_rect(
            cx - radius,
            cy - radius,
            cx + radius,
            cy + radius,
            radius,
            col,
        );
    }

    /// Analytical SDF stroked circle (`cx, cy, radius, stroke_width`).
    pub fn stroke_circle(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        stroke_width: f32,
        col: RgbaColor,
    ) {
        self.stroke_rounded_rect(
            cx - radius,
            cy - radius,
            cx + radius,
            cy + radius,
            radius,
            stroke_width,
            col,
        );
    }

    /// Capsule-SDF antialiased line segment (`(x0, y0) -> (x1, y1)`).
    pub fn draw_line_aa(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        thickness: f32,
        col: RgbaColor,
    ) {
        if col.a == 0 || thickness <= 0.05 {
            return;
        }
        let half_t = thickness * 0.5;
        let cw = self.cap_w;
        let ch = self.cap_h;
        let pad = half_t.ceil() as i32 + 2;
        let min_x = (x0.min(x1).floor() as i32 - pad).clamp(0, cw);
        let max_x = (x0.max(x1).ceil() as i32 + pad).clamp(0, cw);
        let min_y = (y0.min(y1).floor() as i32 - pad).clamp(0, ch);
        let max_y = (y0.max(y1).ceil() as i32 + pad).clamp(0, ch);

        let vx = x1 - x0;
        let vy = y1 - y0;
        let len_sq = vx * vx + vy * vy;
        let stride = cw as usize;
        let buf = self.pixels_mut();

        for py in min_y..max_y {
            let fy = py as f32 + 0.5;
            let row = &mut buf[(py as usize) * stride..(py as usize + 1) * stride];
            for px in min_x..max_x {
                let fx = px as f32 + 0.5;
                let t = if len_sq > 1e-5 {
                    (((fx - x0) * vx + (fy - y0) * vy) / len_sq).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let proj_x = x0 + t * vx;
                let proj_y = y0 + t * vy;
                let dist = ((fx - proj_x).powi(2) + (fy - proj_y).powi(2)).sqrt() - half_t;
                if dist >= 0.75 {
                    continue;
                }
                let cov = (0.5 - dist * 0.80).clamp(0.0, 1.0);
                let eff_a = ((col.a as f32) * cov).round() as u8;
                Self::blend_straight_rgba(&mut row[px as usize], col.r, col.g, col.b, eff_a);
            }
        }
    }

    /// Blits a pre-rasterized premultiplied BGRA icon (`RenderedIcon`) onto `(dst_x, dst_y)`.
    pub fn blit_icon(&mut self, dst_x: i32, dst_y: i32, icon: &RenderedIcon) {
        let iw = icon.width as i32;
        let ih = icon.height as i32;
        let cw = self.cap_w;
        let ch = self.cap_h;
        let stride = cw as usize;
        let src = &icon.bgra_premul;
        let buf = self.pixels_mut();

        for iy in 0..ih {
            let py = dst_y + iy;
            if py < 0 || py >= ch {
                continue;
            }
            let row = &mut buf[(py as usize) * stride..(py as usize + 1) * stride];
            for ix in 0..iw {
                let px = dst_x + ix;
                if px < 0 || px >= cw {
                    continue;
                }
                let si = ((iy * iw + ix) as usize) * 4;
                if si + 3 < src.len() {
                    Self::blend_premul_bgra(
                        &mut row[px as usize],
                        src[si],
                        src[si + 1],
                        src[si + 2],
                        src[si + 3],
                    );
                }
            }
        }
    }

    pub fn present_layered(
        &self,
        hwnd: HWND,
        x: i32,
        y: i32,
        logical_w: i32,
        logical_h: i32,
    ) -> Result<(), String> {
        let dst = POINT { x, y };
        let size = SIZE {
            cx: logical_w.clamp(1, self.cap_w),
            cy: logical_h.clamp(1, self.cap_h),
        };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };

        unsafe {
            UpdateLayeredWindow(
                hwnd,
                None,
                Some(&dst),
                Some(&size),
                Some(self.hdc),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
        }
        .map_err(|e| format!("UpdateLayeredWindow failed: {e}"))
    }
}

impl Drop for CpuSurface {
    fn drop(&mut self) {
        unsafe {
            if !self.hdc.is_invalid() {
                if !self.old_obj.is_invalid() {
                    SelectObject(self.hdc, self.old_obj);
                }
                if !self.hbitmap.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(self.hbitmap.0));
                }
                let _ = DeleteDC(self.hdc);
            }
        }
    }
}

struct FontGuard(HFONT);
impl Drop for FontGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { DeleteObject(HGDIOBJ(self.0 .0)) };
        }
    }
}

#[derive(Clone)]
struct CachedGlyph {
    width: u16,
    height: u16,
    origin_x: i16,
    origin_y: i16,
    advance: f32,
    /// Pure 8-bit grayscale coverage (`0..=255`, converted from `GGO_GRAY8_BITMAP` `0..=64`),
    /// guaranteeing 0% ClearType RGB fringing on both Light and Dark Windows 11 taskbars.
    alpha: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct FontSpecKey {
    family: String,
    weight_num: i32,
    height_px: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct DWriteFormatKey {
    family: String,
    locale: String,
    weight_num: i32,
    size_px_tenths: i32,
}

#[derive(Clone)]
struct QueuedTextRun {
    x: f32,
    y: f32,
    box_w: f32,
    box_h: f32,
    text: String,
    family: String,
    locale: String,
    weight: i32,
    size_px: f32,
    col: RgbaColor,
    align_right: bool,
    align_center: bool,
    tabular_digits: bool,
}

static LAZY_D2D1_MOD: OnceLock<isize> = OnceLock::new();
static LAZY_DWRITE_MOD: OnceLock<isize> = OnceLock::new();

fn load_module_cached(cell: &OnceLock<isize>, dll_name: windows::core::PCWSTR) -> Option<HMODULE> {
    if let Some(&raw) = cell.get() {
        return Some(HMODULE(raw as *mut c_void));
    }
    // SAFETY: Standard Win32 LoadLibraryW on system DLL name; handle retained for process lifetime
    // once enabled so Direct2D/DirectWrite DLLs are never loaded at all in Ultra RAM Mode.
    let hmod = unsafe { LoadLibraryW(dll_name) }.ok()?;
    if hmod.is_invalid() {
        return None;
    }
    let _ = cell.set(hmod.0 as isize);
    Some(hmod)
}

fn dwrite_font_weight(weight_num: i32) -> DWRITE_FONT_WEIGHT {
    match weight_num {
        0..=350 => DWRITE_FONT_WEIGHT_LIGHT,
        351..=450 => DWRITE_FONT_WEIGHT_NORMAL,
        451..=550 => DWRITE_FONT_WEIGHT_MEDIUM,
        551..=650 => DWRITE_FONT_WEIGHT_SEMI_BOLD,
        _ => DWRITE_FONT_WEIGHT_BOLD,
    }
}

/// Lazily loaded Direct2D Software (`D2D1_RENDER_TARGET_TYPE_SOFTWARE`) + DirectWrite text backend.
/// Delivers full Windows 11 DirectWrite typography (`Segoe UI Variable` axes + `tnum` tabular figures +
/// grayscale AA) with `0.0%` GPU engine usage, ZERO GPU driver DLLs, and ZERO static imports when off.
struct D2DTextBackend {
    d2d_factory: ID2D1Factory,
    dwrite_factory: IDWriteFactory,
    typography: IDWriteTypography,
    rt: ID2D1DCRenderTarget,
    brush: ID2D1SolidColorBrush,
    formats: HashMap<DWriteFormatKey, IDWriteTextFormat>,
}

impl D2DTextBackend {
    fn new() -> Result<Self, String> {
        type FnD2D1CreateFactory = unsafe extern "system" fn(
            D2D1_FACTORY_TYPE,
            *const GUID,
            *const c_void,
            *mut *mut c_void,
        ) -> HRESULT;
        type FnDWriteCreateFactory =
            unsafe extern "system" fn(DWRITE_FACTORY_TYPE, *const GUID, *mut *mut c_void) -> HRESULT;

        let h_d2d = load_module_cached(&LAZY_D2D1_MOD, w!("d2d1.dll"))
            .ok_or_else(|| "LoadLibraryW(d2d1.dll) failed".to_string())?;
        let h_dw = load_module_cached(&LAZY_DWRITE_MOD, w!("dwrite.dll"))
            .ok_or_else(|| "LoadLibraryW(dwrite.dll) failed".to_string())?;

        let proc_d2d = unsafe { GetProcAddress(h_d2d, s!("D2D1CreateFactory")) }
            .ok_or_else(|| "GetProcAddress(D2D1CreateFactory) failed".to_string())?;
        let proc_dw = unsafe { GetProcAddress(h_dw, s!("DWriteCreateFactory")) }
            .ok_or_else(|| "GetProcAddress(DWriteCreateFactory) failed".to_string())?;

        let create_d2d: FnD2D1CreateFactory = unsafe { std::mem::transmute(proc_d2d) };
        let create_dw: FnDWriteCreateFactory = unsafe { std::mem::transmute(proc_dw) };

        let mut raw_d2d: *mut c_void = std::ptr::null_mut();
        let hr_d2d = unsafe {
            create_d2d(
                D2D1_FACTORY_TYPE_SINGLE_THREADED,
                &ID2D1Factory::IID,
                std::ptr::null(),
                &mut raw_d2d,
            )
        };
        if hr_d2d.is_err() || raw_d2d.is_null() {
            return Err(format!(
                "D2D1CreateFactory failed: 0x{:08x}",
                hr_d2d.0 as u32
            ));
        }
        let d2d_factory: ID2D1Factory = unsafe { ID2D1Factory::from_raw(raw_d2d) };

        let mut raw_dw: *mut c_void = std::ptr::null_mut();
        let hr_dw = unsafe {
            create_dw(
                DWRITE_FACTORY_TYPE_SHARED,
                &IDWriteFactory::IID,
                &mut raw_dw,
            )
        };
        if hr_dw.is_err() || raw_dw.is_null() {
            return Err(format!(
                "DWriteCreateFactory failed: 0x{:08x}",
                hr_dw.0 as u32
            ));
        }
        let dwrite_factory: IDWriteFactory = unsafe { IDWriteFactory::from_raw(raw_dw) };

        let typography = unsafe { dwrite_factory.CreateTypography() }
            .map_err(|e| format!("CreateTypography failed: {e}"))?;
        let feat = DWRITE_FONT_FEATURE {
            nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
            parameter: 1,
        };
        unsafe { typography.AddFontFeature(feat) }
            .map_err(|e| format!("AddFontFeature failed: {e}"))?;

        let (rt, brush) = Self::create_software_dc_rt(&d2d_factory)?;

        Ok(Self {
            d2d_factory,
            dwrite_factory,
            typography,
            rt,
            brush,
            formats: HashMap::with_capacity(8),
        })
    }

    fn create_software_dc_rt(
        d2d_factory: &ID2D1Factory,
    ) -> Result<(ID2D1DCRenderTarget, ID2D1SolidColorBrush), String> {
        let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_SOFTWARE,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            usage: D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let rt = unsafe { d2d_factory.CreateDCRenderTarget(&rt_props) }
            .map_err(|e| format!("CreateDCRenderTarget failed: {e}"))?;
        unsafe {
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        }
        let brush = unsafe {
            rt.CreateSolidColorBrush(
                &D2D1_COLOR_F {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 1.0,
                },
                None,
            )
        }
        .map_err(|e| format!("CreateSolidColorBrush failed: {e}"))?;
        Ok((rt, brush))
    }

    fn get_or_create_format(
        &mut self,
        family: &str,
        locale: &str,
        weight_num: i32,
        size_px: f32,
    ) -> Option<IDWriteTextFormat> {
        let clean = if family.trim().is_empty() {
            "Segoe UI Variable"
        } else {
            family.trim()
        };
        let clean_locale = if locale.trim().is_empty() {
            "en-US"
        } else {
            locale.trim()
        };
        let key = DWriteFormatKey {
            family: clean.to_string(),
            locale: clean_locale.to_ascii_lowercase(),
            weight_num,
            size_px_tenths: (size_px * 10.0).round() as i32,
        };
        if let Some(fmt) = self.formats.get(&key) {
            return Some(fmt.clone());
        }
        if self.formats.len() > 32 {
            self.formats.clear();
        }
        let family_h = HSTRING::from(clean);
        let locale_h = HSTRING::from(clean_locale);
        let fmt = unsafe {
            self.dwrite_factory.CreateTextFormat(
                &family_h,
                None,
                dwrite_font_weight(weight_num),
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size_px.max(6.0),
                &locale_h,
            )
        }
        .ok()?;
        unsafe {
            let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
        }
        self.formats.insert(key, fmt.clone());
        Some(fmt)
    }

    fn measure_text_width(
        &mut self,
        family: &str,
        locale: &str,
        weight_num: i32,
        size_px: f32,
        text: &str,
        tabular_digits: bool,
    ) -> Option<f32> {
        let fmt = self.get_or_create_format(family, locale, weight_num, size_px)?;
        let wide: Vec<u16> = text.encode_utf16().collect();
        let layout: IDWriteTextLayout = unsafe {
            self.dwrite_factory
                .CreateTextLayout(&wide, &fmt, 2000.0, 200.0)
        }
        .ok()?;
        unsafe {
            let _ = layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            if tabular_digits {
                let _ = layout.SetTypography(
                    &self.typography,
                    DWRITE_TEXT_RANGE {
                        startPosition: 0,
                        length: wide.len() as u32,
                    },
                );
            }
            let mut tm = DWRITE_TEXT_METRICS::default();
            if layout.GetMetrics(&mut tm).is_ok() {
                return Some(tm.widthIncludingTrailingWhitespace.max(tm.width));
            }
        }
        None
    }

    fn draw_runs(&mut self, surf: &CpuSurface, active_w: i32, active_h: i32, runs: &[QueuedTextRun]) {
        if runs.is_empty() {
            return;
        }
        let rect = RECT {
            left: 0,
            top: 0,
            right: active_w.max(1),
            bottom: active_h.max(1),
        };
        if unsafe { self.rt.BindDC(surf.hdc, &rect) }.is_err() {
            if let Ok((rt, brush)) = Self::create_software_dc_rt(&self.d2d_factory) {
                self.rt = rt;
                self.brush = brush;
                if unsafe { self.rt.BindDC(surf.hdc, &rect) }.is_err() {
                    return;
                }
            } else {
                return;
            }
        }

        unsafe { self.rt.BeginDraw() };
        for run in runs {
            if run.text.is_empty() || run.col.a == 0 {
                continue;
            }
            let Some(fmt) =
                self.get_or_create_format(&run.family, &run.locale, run.weight, run.size_px)
            else {
                continue;
            };
            let wide: Vec<u16> = run.text.encode_utf16().collect();
            let Ok(layout) = (unsafe {
                self.dwrite_factory.CreateTextLayout(
                    &wide,
                    &fmt,
                    run.box_w.max(1.0),
                    run.box_h.max(1.0),
                )
            }) else {
                continue;
            };
            unsafe {
                let align = if run.align_right {
                    DWRITE_TEXT_ALIGNMENT_TRAILING
                } else if run.align_center {
                    DWRITE_TEXT_ALIGNMENT_CENTER
                } else {
                    DWRITE_TEXT_ALIGNMENT_LEADING
                };
                let _ = layout.SetTextAlignment(align);
                if run.tabular_digits {
                    let _ = layout.SetTypography(
                        &self.typography,
                        DWRITE_TEXT_RANGE {
                            startPosition: 0,
                            length: wide.len() as u32,
                        },
                    );
                }
                if !run.align_right && !run.align_center {
                    if let Ok(sign) = self.dwrite_factory.CreateEllipsisTrimmingSign(&fmt) {
                        let trim = DWRITE_TRIMMING {
                            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                            delimiter: 0,
                            delimiterCount: 0,
                        };
                        let _ = layout.SetTrimming(&trim, Some(&sign));
                    }
                }
                let (r, g, b, a) = run.col.as_f32_tuple();
                self.brush.SetColor(&D2D1_COLOR_F { r, g, b, a });
                self.rt.DrawTextLayout(
                    windows_numerics::Vector2 { X: run.x, Y: run.y },
                    &layout,
                    &self.brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
            }
        }
        if unsafe { self.rt.EndDraw(None, None) }.is_err() {
            if let Ok((rt, brush)) = Self::create_software_dc_rt(&self.d2d_factory) {
                self.rt = rt;
                self.brush = brush;
            }
        }
    }
}

/// Dual-backend widget & context menu text engine:
/// - Default (`ultra_ram_mode = false`): lazily initialized Direct2D Software + DirectWrite (`0%` GPU).
/// - Ultra RAM Mode (`ultra_ram_mode = true`): pure-CPU grayscale `GetGlyphOutlineW` rasterizer (`~1 MB`).
pub struct CpuTextEngine {
    mem_dc: HDC,
    mask_bmp: HBITMAP,
    old_bmp: HGDIOBJ,
    mask_bits: *mut u32,
    mask_w: i32,
    mask_h: i32,
    active_key: Option<FontSpecKey>,
    active_font: Option<FontGuard>,
    old_font: HGDIOBJ,
    ascent: i32,
    descent: i32,
    tabular_digit_advance: f32,
    glyphs: HashMap<char, CachedGlyph>,
    cur_family: String,
    cur_locale: String,
    cur_weight: i32,
    cur_size_px: f32,
    ultra_ram_mode: bool,
    d2d: Option<D2DTextBackend>,
    d2d_batch: Option<Vec<QueuedTextRun>>,
}

impl CpuTextEngine {
    pub fn new() -> Result<Self, String> {
        let mem_dc = unsafe { CreateCompatibleDC(None) };
        if mem_dc.is_invalid() {
            return Err("CreateCompatibleDC for CpuTextEngine failed".to_string());
        }
        let mask_w = 640;
        let mask_h = 64;
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: mask_w,
                biHeight: -mask_h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits_ptr: *mut c_void = std::ptr::null_mut();
        let mask_bmp =
            unsafe { CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) }
                .map_err(|e| {
                    let _ = unsafe { DeleteDC(mem_dc) };
                    format!("CreateDIBSection mask failed: {e}")
                })?;
        let old_bmp = unsafe { SelectObject(mem_dc, HGDIOBJ(mask_bmp.0)) };
        unsafe {
            let _ = SetBkMode(mem_dc, TRANSPARENT);
            let _ = SetTextColor(mem_dc, COLORREF(0x00FF_FFFF));
        }

        Ok(Self {
            mem_dc,
            mask_bmp,
            old_bmp,
            mask_bits: bits_ptr as *mut u32,
            mask_w,
            mask_h,
            active_key: None,
            active_font: None,
            old_font: HGDIOBJ::default(),
            ascent: 11,
            descent: 3,
            tabular_digit_advance: 7.0,
            glyphs: HashMap::with_capacity(36),
            cur_family: "Segoe UI Variable".to_string(),
            cur_locale: "en-US".to_string(),
            cur_weight: 600,
            cur_size_px: 12.0,
            ultra_ram_mode: true,
            d2d: None,
            d2d_batch: None,
        })
    }

    pub fn set_locale(&mut self, locale: &str) {
        let clean = if locale.trim().is_empty() {
            "en-US"
        } else {
            locale.trim()
        };
        if !self.cur_locale.eq_ignore_ascii_case(clean) {
            self.cur_locale = clean.to_string();
        }
    }

    pub fn set_ultra_ram_mode(&mut self, ultra: bool) {
        self.ultra_ram_mode = ultra;
        if ultra {
            self.d2d = None;
            self.d2d_batch = None;
        } else if self.d2d.is_none() {
            self.d2d = D2DTextBackend::new().ok();
        }
    }

    pub fn begin_text_batch(&mut self) {
        if self.d2d.is_some() {
            self.d2d_batch = Some(Vec::with_capacity(16));
        } else {
            self.d2d_batch = None;
        }
    }

    pub fn flush_text_batch(&mut self, surf: &mut CpuSurface, active_w: i32, active_h: i32) {
        if let Some(runs) = self.d2d_batch.take() {
            if let Some(ref mut backend) = self.d2d {
                backend.draw_runs(surf, active_w, active_h, &runs);
            }
        }
    }

    pub fn select_font(&mut self, family: &str, weight_num: i32, size_px: f32) -> bool {
        let clean_family = if family.trim().is_empty() {
            "Segoe UI Variable"
        } else {
            family.trim()
        };
        self.cur_family.clear();
        self.cur_family.push_str(clean_family);
        self.cur_weight = weight_num;
        self.cur_size_px = size_px;

        if self.d2d.is_some() {
            return true;
        }

        // GDI cannot drive Variable Font axes on `Segoe UI Variable` and falls back to Thin!
        // Map it cleanly to TrueType-hinted `Segoe UI` in Ultra RAM mode / GDI fallback.
        let gdi_family = if clean_family.eq_ignore_ascii_case("Segoe UI Variable") {
            "Segoe UI"
        } else {
            clean_family
        };
        let height_px = (size_px.round() as i32).clamp(8, 48);
        let key = FontSpecKey {
            family: gdi_family.to_string(),
            weight_num,
            height_px,
        };
        if self.active_key.as_ref() == Some(&key) && self.active_font.is_some() {
            return true;
        }

        let mut wide: Vec<u16> = gdi_family.encode_utf16().collect();
        wide.push(0);

        let hfont = unsafe {
            CreateFontW(
                -height_px,
                0,
                0,
                0,
                weight_num,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_TT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY, // Pure 8-bit grayscale AA — NEVER ClearType subpixel!
                (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                windows::core::PCWSTR(wide.as_ptr()),
            )
        };
        if hfont.is_invalid() {
            return false;
        }

        unsafe {
            let prev = SelectObject(self.mem_dc, HGDIOBJ(hfont.0));
            if self.old_font.is_invalid() {
                self.old_font = prev;
            }
            let mut tm = TEXTMETRICW::default();
            if GetTextMetricsW(self.mem_dc, &mut tm).as_bool() {
                self.ascent = tm.tmAscent.max(6);
                self.descent = tm.tmDescent.max(1);
            }
        }

        self.active_font = Some(FontGuard(hfont));
        self.active_key = Some(key);
        self.glyphs.clear();

        // Pre-warm digits 0..=9 and compute exact tabular figure width across all fonts
        let mut max_d = 0.0f32;
        for ch in '0'..='9' {
            if let Some(g) = self.get_or_rasterize_glyph(ch) {
                max_d = max_d.max(g.advance);
            }
        }
        self.tabular_digit_advance = max_d.max((height_px as f32 * 0.55).round());
        true
    }

    fn identity_mat2() -> MAT2 {
        MAT2 {
            eM11: FIXED { fract: 0, value: 1 },
            eM12: FIXED { fract: 0, value: 0 },
            eM21: FIXED { fract: 0, value: 0 },
            eM22: FIXED { fract: 0, value: 1 },
        }
    }

    fn get_or_rasterize_glyph(&mut self, ch: char) -> Option<CachedGlyph> {
        if let Some(g) = self.glyphs.get(&ch) {
            return Some(g.clone());
        }
        if ch as u32 > 0xFFFF {
            return None;
        }

        let mat = Self::identity_mat2();
        let mut gm = GLYPHMETRICS::default();
        let m_res =
            unsafe { GetGlyphOutlineW(self.mem_dc, ch as u32, GGO_METRICS, &mut gm, 0, None, &mat) };
        if m_res == GDI_ERROR_U32 {
            return None;
        }

        let advance = (gm.gmCellIncX.max(0) as f32).max(1.0);
        let bw = gm.gmBlackBoxX as usize;
        let bh = gm.gmBlackBoxY as usize;

        if ch.is_whitespace() || bw == 0 || bh == 0 {
            let g = CachedGlyph {
                width: 0,
                height: 0,
                origin_x: 0,
                origin_y: 0,
                advance,
                alpha: Vec::new(),
            };
            self.glyphs.insert(ch, g.clone());
            return Some(g);
        }

        let req_bytes = unsafe {
            GetGlyphOutlineW(
                self.mem_dc,
                ch as u32,
                GGO_GRAY8_BITMAP,
                &mut gm,
                0,
                None,
                &mat,
            )
        };
        if req_bytes == GDI_ERROR_U32 || req_bytes == 0 {
            let g = CachedGlyph {
                width: 0,
                height: 0,
                origin_x: 0,
                origin_y: 0,
                advance,
                alpha: Vec::new(),
            };
            self.glyphs.insert(ch, g.clone());
            return Some(g);
        }

        let mut raw = vec![0u8; req_bytes as usize];
        let got = unsafe {
            GetGlyphOutlineW(
                self.mem_dc,
                ch as u32,
                GGO_GRAY8_BITMAP,
                &mut gm,
                req_bytes,
                Some(raw.as_mut_ptr() as *mut c_void),
                &mat,
            )
        };
        if got == GDI_ERROR_U32 {
            return None;
        }

        let bw = gm.gmBlackBoxX as usize;
        let bh = gm.gmBlackBoxY as usize;
        let pitch = (bw + 3) & !3;
        let mut alpha = Vec::with_capacity(bw * bh);
        for row in 0..bh {
            for col in 0..bw {
                let idx = row * pitch + col;
                let v64 = raw.get(idx).copied().unwrap_or(0).min(64) as u32;
                let a255 = ((v64 * 255 + 32) / 64).min(255) as u8;
                alpha.push(a255);
            }
        }

        let g = CachedGlyph {
            width: bw as u16,
            height: bh as u16,
            origin_x: gm.gmptGlyphOrigin.x as i16,
            origin_y: gm.gmptGlyphOrigin.y as i16,
            advance: (gm.gmCellIncX.max(0) as f32).max(1.0),
            alpha,
        };
        if self.glyphs.len() > 256 {
            self.glyphs.clear();
        }
        self.glyphs.insert(ch, g.clone());
        Some(g)
    }

    #[inline]
    fn char_advance(&mut self, ch: char, tabular_digits: bool) -> Option<f32> {
        if tabular_digits && ch.is_ascii_digit() {
            return Some(self.tabular_digit_advance);
        }
        self.get_or_rasterize_glyph(ch).map(|g| g.advance)
    }

    pub fn measure_text_width(&mut self, text: &str, tabular_digits: bool) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        if let Some(ref mut backend) = self.d2d {
            if let Some(w) = backend.measure_text_width(
                &self.cur_family,
                &self.cur_locale,
                self.cur_weight,
                self.cur_size_px,
                text,
                tabular_digits,
            ) {
                return w;
            }
        }
        let all_supported = text
            .chars()
            .all(|c| c.is_ascii() || matches!(c, '↑' | '↓' | '•' | '‹' | '›' | '–' | '—'));
        if !all_supported {
            return self.measure_unicode_fallback(text);
        }
        let mut total = 0.0f32;
        for ch in text.chars() {
            if let Some(adv) = self.char_advance(ch, tabular_digits) {
                total += adv;
            } else {
                return self.measure_unicode_fallback(text);
            }
        }
        total
    }

    fn measure_unicode_fallback(&self, text: &str) -> f32 {
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: self.mask_w,
            bottom: self.mask_h,
        };
        unsafe {
            let _ = DrawTextW(
                self.mem_dc,
                &mut wide,
                &mut rc,
                DT_LEFT | DT_SINGLELINE | DT_NP | DT_CALCRECT,
            );
        }
        (rc.right - rc.left).max(0) as f32
    }

    /// Renders `text` via DirectWrite (when `ultra_ram_mode == false`) or pure grayscale
    /// `GGO_GRAY8_BITMAP` coverage (when `ultra_ram_mode == true`).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_line(
        &mut self,
        surf: &mut CpuSurface,
        x: f32,
        y: f32,
        box_w: f32,
        box_h: f32,
        text: &str,
        col: RgbaColor,
        align_right: bool,
        align_center: bool,
        tabular_digits: bool,
    ) {
        if text.is_empty() || col.a == 0 {
            return;
        }
        if self.d2d.is_some() {
            let run = QueuedTextRun {
                x,
                y,
                box_w,
                box_h,
                text: text.to_string(),
                family: self.cur_family.clone(),
                locale: self.cur_locale.clone(),
                weight: self.cur_weight,
                size_px: self.cur_size_px,
                col,
                align_right,
                align_center,
                tabular_digits,
            };
            if let Some(ref mut batch) = self.d2d_batch {
                batch.push(run);
            } else if let Some(ref mut backend) = self.d2d {
                backend.draw_runs(surf, surf.cap_w, surf.cap_h, &[run]);
            }
            return;
        }
        let all_supported = text.chars().all(|c| c.is_ascii() || matches!(c, '↑' | '↓' | '•' | '‹' | '›' | '–' | '—'));
        if !all_supported {
            self.draw_unicode_line(surf, x, y, box_w, box_h, text, col, align_right);
            return;
        }

        let measured = self.measure_text_width(text, tabular_digits);
        let start_x = if align_right {
            (x + box_w - measured).max(x)
        } else if align_center {
            x + (box_w - measured) * 0.5
        } else {
            x
        };
        let font_h = (self.ascent + self.descent) as f32;
        let baseline_y = (y + (box_h - font_h) * 0.5 + self.ascent as f32).round() as i32;

        let mut pen_x = start_x;
        let cw = surf.cap_w;
        let ch_cap = surf.cap_h;
        let stride = cw as usize;

        for ch in text.chars() {
            let Some(g) = self.get_or_rasterize_glyph(ch) else {
                self.draw_unicode_line(surf, x, y, box_w, box_h, text, col, align_right);
                return;
            };
            let slot_adv = if tabular_digits && ch.is_ascii_digit() {
                self.tabular_digit_advance
            } else {
                g.advance
            };
            let digit_center_offset = if tabular_digits && ch.is_ascii_digit() {
                (slot_adv - g.advance) * 0.5
            } else {
                0.0
            };

            if g.width > 0 && g.height > 0 && !g.alpha.is_empty() {
                let gx0 = (pen_x + digit_center_offset).round() as i32 + g.origin_x as i32;
                let gy0 = baseline_y - g.origin_y as i32;
                let gw = g.width as i32;
                let gh = g.height as i32;
                let buf = surf.pixels_mut();

                for ry in 0..gh {
                    let py = gy0 + ry;
                    if py < 0 || py >= ch_cap {
                        continue;
                    }
                    let row = &mut buf[(py as usize) * stride..(py as usize + 1) * stride];
                    let a_row = (ry as usize) * (gw as usize);
                    for rx in 0..gw {
                        let px = gx0 + rx;
                        if px < 0 || px >= cw {
                            continue;
                        }
                        let cov = g.alpha[a_row + rx as usize];
                        if cov > 0 {
                            let eff_a = ((cov as u32 * col.a as u32 + 127) / 255) as u8;
                            CpuSurface::blend_straight_rgba(
                                &mut row[px as usize],
                                col.r,
                                col.g,
                                col.b,
                                eff_a,
                            );
                        }
                    }
                }
            }
            pen_x += slot_adv;
        }
    }

    /// Complex-script / CJK / localized Unicode renderer using `ANTIALIASED_QUALITY` (grayscale)
    /// onto our reusable black scratch DIB and extracting pure luminance coverage.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_unicode_line(
        &mut self,
        surf: &mut CpuSurface,
        x: f32,
        y: f32,
        box_w: f32,
        box_h: f32,
        text: &str,
        col: RgbaColor,
        align_right: bool,
    ) {
        if text.is_empty() || col.a == 0 || self.mask_bits.is_null() {
            return;
        }
        let rw = (box_w.ceil() as i32).clamp(1, self.mask_w);
        let rh = (box_h.ceil() as i32).clamp(1, self.mask_h);

        let mask_stride = self.mask_w as usize;
        let mask_total = mask_stride * (self.mask_h as usize);
        unsafe {
            let mask_slice = std::slice::from_raw_parts_mut(self.mask_bits, mask_total);
            for my in 0..(rh as usize) {
                mask_slice[my * mask_stride..my * mask_stride + (rw as usize)].fill(0);
            }
            let mut wide: Vec<u16> = text.encode_utf16().collect();
            let mut rc = RECT {
                left: 0,
                top: 0,
                right: rw,
                bottom: rh,
            };
            let flags = DT_SINGLELINE
                | DT_VCENTER
                | DT_NOPREFIX
                | DT_END_ELLIPSIS
                | if align_right {
                    windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(2) // DT_RIGHT
                } else {
                    DT_LEFT
                };
            let _ = DrawTextW(self.mem_dc, &mut wide, &mut rc, flags);
        }

        let dst_x0 = x.round() as i32;
        let dst_y0 = y.round() as i32;
        let cw = surf.cap_w;
        let ch = surf.cap_h;
        let dst_stride = cw as usize;
        let mask_slice = unsafe { std::slice::from_raw_parts(self.mask_bits, mask_total) };
        let dst_buf = surf.pixels_mut();

        for my in 0..rh {
            let py = dst_y0 + my;
            if py < 0 || py >= ch {
                continue;
            }
            let m_row = &mask_slice[(my as usize) * mask_stride..];
            let d_row = &mut dst_buf[(py as usize) * dst_stride..(py as usize + 1) * dst_stride];
            for mx in 0..rw {
                let px = dst_x0 + mx;
                if px < 0 || px >= cw {
                    continue;
                }
                let mp = m_row[mx as usize];
                let cov = (((mp & 0xFF) + ((mp >> 8) & 0xFF) + ((mp >> 16) & 0xFF)) / 3) as u8;
                if cov > 0 {
                    let eff_a = ((cov as u32 * col.a as u32 + 127) / 255) as u8;
                    CpuSurface::blend_straight_rgba(
                        &mut d_row[px as usize],
                        col.r,
                        col.g,
                        col.b,
                        eff_a,
                    );
                }
            }
        }
    }
}

impl Drop for CpuTextEngine {
    fn drop(&mut self) {
        unsafe {
            if !self.mem_dc.is_invalid() {
                if !self.old_font.is_invalid() {
                    SelectObject(self.mem_dc, self.old_font);
                }
                self.active_font = None;
                if !self.old_bmp.is_invalid() {
                    SelectObject(self.mem_dc, self.old_bmp);
                }
                if !self.mask_bmp.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(self.mask_bmp.0));
                }
                let _ = DeleteDC(self.mem_dc);
            }
        }
    }
}

pub fn gdi_font_weight(w: FontWeightOption) -> i32 {
    match w {
        FontWeightOption::Light => 300,
        FontWeightOption::Regular => 400,
        FontWeightOption::Medium => 500,
        FontWeightOption::SemiBold => 600,
        FontWeightOption::Bold => 700,
    }
}

/// Returns the realistic 99th-percentile byte-per-second template candidates for Static width mode
/// across every `UnitMode` & option flag:
/// - Never includes `<0.1` unless `opts.show_idle_lt_point_one == true`.
/// - Tight 2-integer-digit budget (`88.8`) for `AutoBits`, `AutoBytes`, `FixedMbps`, `FixedMBps`
///   (with live per-frame overflow expansion if an extreme spike >100 occurs!).
/// - 4-integer-digit budget (`8888.8`) for `FixedKbps` and `FixedKBps`.
pub fn static_budget_sample_bps_candidates(opts: SpeedFormatOptions) -> Vec<f64> {
    let mut cands = match opts.mode {
        UnitMode::AutoBits => {
            if opts.hide_kbps {
                vec![88.8e6 / 8.0, 8.88e9 / 8.0]
            } else if opts.decimals == 0 {
                vec![888e3 / 8.0, 88.8e6 / 8.0]
            } else {
                // With decimals >= 1, >= 100 Kbps promotes to 0.1 Mbps, so max Kbps is 99.9 Kbps!
                vec![88.8e3 / 8.0, 88.8e6 / 8.0]
            }
        }
        UnitMode::AutoBytes => {
            const KB: f64 = 1024.0;
            const MB: f64 = 1024.0 * 1024.0;
            if opts.hide_kbytes {
                vec![88.8 * MB]
            } else if opts.show_raw_bytes {
                let kb_sample = if opts.decimals == 0 { 888.0 * KB } else { 88.8 * KB };
                vec![888.0, kb_sample, 88.8 * MB]
            } else if opts.decimals == 0 {
                vec![888.0 * KB, 88.8 * MB]
            } else {
                vec![88.8 * KB, 88.8 * MB]
            }
        }
        UnitMode::FixedMbps => vec![88.8e6 / 8.0],
        UnitMode::FixedMBps => vec![88.8 * 1024.0 * 1024.0],
        UnitMode::FixedKbps => vec![8888.8e3 / 8.0],
        UnitMode::FixedKBps => vec![8888.8 * 1024.0],
    };

    if opts.show_idle_lt_point_one {
        // Tiny non-zero traffic (`1.0 B/s`) triggers `"<0.1 <unit>"` width measurement
        cands.push(1.0);
    }
    cands
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FrameRenderKey {
    w: i32,
    h: i32,
    dpi: u32,
    taskbar_light: bool,
    up_str: String,
    dn_str: String,
    up_col: u32,
    dn_col: u32,
    glow_q: u16,
    pill_opacity_q: u16,
    style_sig: u64,
    wifi_label: String,
    spark_sig: u64,
}

pub struct TaskbarRenderer {
    pub text_engine: CpuTextEngine,
    surface: Option<CpuSurface>,
    icon_cache: IconBitmapCache,
    cached_badge_key: Option<(ArrowPack, i32)>,
    cached_badge_width: f32,
    last_theme_probe: Instant,
    cached_taskbar_light: bool,
    last_frame_key: Option<FrameRenderKey>,
    last_presented_rect: Option<(isize, i32, i32, i32, i32)>,
}

impl TaskbarRenderer {
    pub fn new(ultra_ram_mode: bool) -> Result<Self, String> {
        let mut text_engine = CpuTextEngine::new()?;
        text_engine.set_ultra_ram_mode(ultra_ram_mode);
        let taskbar_light = is_windows_taskbar_light();
        Ok(Self {
            text_engine,
            surface: None,
            icon_cache: IconBitmapCache::default(),
            cached_badge_key: None,
            cached_badge_width: 0.0,
            last_theme_probe: Instant::now(),
            cached_taskbar_light: taskbar_light,
            last_frame_key: None,
            last_presented_rect: None,
        })
    }

    pub fn set_ultra_ram_mode(&mut self, ultra: bool) {
        self.text_engine.set_ultra_ram_mode(ultra);
        self.cached_badge_key = None;
        self.invalidate_present_cache();
    }

    pub fn invalidate_present_cache(&mut self) {
        self.last_frame_key = None;
        self.last_presented_rect = None;
    }

    fn current_taskbar_light(&mut self) -> bool {
        if self.last_theme_probe.elapsed() >= Duration::from_secs(2) {
            self.last_theme_probe = Instant::now();
            self.cached_taskbar_light = is_windows_taskbar_light();
        }
        self.cached_taskbar_light
    }

    pub fn effective_scale(&self, config: &AppConfig, dpi: u32, taskbar_height: i32) -> f32 {
        let base_dpi_scale = if config.taskbar.dpi_scale_override > 0.25 {
            config.taskbar.dpi_scale_override
        } else {
            dpi as f32 / 96.0
        };
        let height_factor = if config.widget_mode == WidgetMode::Floating {
            config.floating.scale.clamp(0.75, 1.8)
        } else {
            ((taskbar_height as f32) / (48.0 * base_dpi_scale)).clamp(0.84, 1.15)
        };
        let pt_factor = (config.taskbar.font_size_pt.clamp(8.0, 18.0) / 10.5).clamp(0.76, 1.72);
        base_dpi_scale * config.taskbar.font_size_scale.clamp(0.75, 1.5) * height_factor * pt_factor
    }

    fn compute_arrow_col_width(
        &mut self,
        config: &AppConfig,
        font_px: f32,
        icon_size: f32,
    ) -> f32 {
        if config.taskbar.hide_arrows || config.taskbar.arrow_pack == ArrowPack::None {
            return 0.0;
        }
        if let (Some(up_b), Some(dn_b)) = (
            arrow_text_badge(config.taskbar.arrow_pack, true),
            arrow_text_badge(config.taskbar.arrow_pack, false),
        ) {
            let badge_px = (font_px * 0.86).max(8.0);
            let key = (config.taskbar.arrow_pack, (badge_px * 10.0).round() as i32);
            if self.cached_badge_key == Some(key) && self.cached_badge_width > 0.0 {
                return self.cached_badge_width;
            }
            self.text_engine
                .select_font(&config.taskbar.font_family, 700, badge_px);
            let up_w = self.text_engine.measure_text_width(up_b, false);
            let dn_w = self.text_engine.measure_text_width(dn_b, false);
            // Restore main speed font immediately after badge measurement
            self.text_engine.select_font(
                &config.taskbar.font_family,
                gdi_font_weight(config.taskbar.font_weight),
                font_px,
            );
            let computed = up_w.max(dn_w).max(icon_size * 0.85);
            self.cached_badge_key = Some(key);
            self.cached_badge_width = computed;
            return computed;
        }
        icon_size
    }

    fn compute_static_speed_budget_width(&mut self, config: &AppConfig, font_px: f32) -> f32 {
        self.text_engine.select_font(
            &config.taskbar.font_family,
            gdi_font_weight(config.taskbar.font_weight),
            font_px,
        );
        let opts = SpeedFormatOptions::from_config(config);
        let mut max_w = 0.0f32;
        for cand_bps in static_budget_sample_bps_candidates(opts) {
            let s = format_speed_with_options(cand_bps, opts).compact();
            let w = self.text_engine.measure_text_width(&s, true);
            max_w = max_w.max(w);
        }
        max_w
    }

    pub fn measure_widget_size_for_sample(
        &mut self,
        config: &AppConfig,
        sample: &SpeedSample,
        dpi: u32,
        taskbar_height: i32,
    ) -> (i32, i32) {
        let s = self.effective_scale(config, dpi, taskbar_height);
        let dpi_s = dpi as f32 / 96.0;
        let tb = &config.taskbar;
        let font_px = (11.5 * s).clamp(8.5, 28.0);
        let icon_px = ((font_px * 1.05).round() as u32).clamp(10, 36) as f32;

        self.text_engine.select_font(
            &tb.font_family,
            gdi_font_weight(tb.font_weight),
            font_px,
        );

        let fmt_opts = SpeedFormatOptions::from_config(config);
        let up_str = format_speed_with_options(sample.tx_bytes_per_sec, fmt_opts).compact();
        let dn_str = format_speed_with_options(sample.rx_bytes_per_sec, fmt_opts).compact();
        let up_w = self.text_engine.measure_text_width(&up_str, true);
        let dn_w = self.text_engine.measure_text_width(&dn_str, true);

        let arrow_col_w = self.compute_arrow_col_width(config, font_px, icon_px);
        let arrow_gap = if arrow_col_w > 0.0 {
            tb.active_arrow_speed_gap_px() as f32 * dpi_s
        } else {
            0.0
        };
        let pad_x = (6.5 * s).round();

        // Dynamic mode sizes tightly to live strings; Static mode sizes tightly to the exact
        // combinatorial unit/precision/idle/suffix budget (with live overflow protection!).
        let (col_up_w, col_dn_w) = if tb.dynamic_arrow_spacing {
            (up_w, dn_w)
        } else {
            let budget = self.compute_static_speed_budget_width(config, font_px);
            (budget.max(up_w), budget.max(dn_w))
        };

        if config.widget_mode == WidgetMode::Floating {
            let gap_extra = tb.line_spacing_px.clamp(-4, 4) as f32 * dpi_s;
            return match config.floating.style {
                FloatingStyle::GlassCard => {
                    let base_w = (206.0 * s).round() as i32;
                    let need_w = (pad_x * 2.0
                        + 12.0 * s
                        + arrow_col_w * 2.0
                        + arrow_gap * 2.0
                        + col_up_w
                        + col_dn_w
                        + 6.0)
                        .ceil() as i32;
                    let h = ((86.0 * s).round() as i32).max(66);
                    (base_w.max(need_w).max(172), h)
                }
                FloatingStyle::HorizontalBar => {
                    let w = (pad_x * 2.0
                        + 9.0 * s
                        + arrow_col_w * 2.0
                        + arrow_gap * 2.0
                        + col_up_w
                        + col_dn_w
                        + 3.0)
                        .ceil() as i32;
                    let h = ((30.0 * s).round() as i32).max(24);
                    (w.max(68), h)
                }
                FloatingStyle::CompactPill => {
                    let w = (pad_x * 2.0 + arrow_col_w + arrow_gap + col_up_w.max(col_dn_w) + 3.0)
                        .ceil() as i32;
                    let h = (((38.0 * s) + gap_extra).round() as i32).max(24);
                    (w.max(46), h)
                }
            };
        }

        let max_h = (taskbar_height - (4.0 * dpi_s).round() as i32).max(20);
        let gap_extra = tb.line_spacing_px.clamp(-4, 4) as f32 * dpi_s;

        match tb.layout_mode {
            LayoutMode::TwoLineCompact => {
                let w = (pad_x * 2.0 + arrow_col_w + arrow_gap + col_up_w.max(col_dn_w) + 3.0)
                    .ceil() as i32;
                let h = (((34.0 * s) + gap_extra).round() as i32).clamp(22, max_h);
                (w.max(42), h)
            }
            LayoutMode::SingleLineHorizontal => {
                let w = (pad_x * 2.0
                    + 9.0 * s
                    + arrow_col_w * 2.0
                    + arrow_gap * 2.0
                    + col_up_w
                    + col_dn_w
                    + 3.0)
                    .ceil() as i32;
                let h = ((26.0 * s).round() as i32).clamp(20, max_h);
                (w.max(66), h)
            }
        }
    }

    fn compute_style_signature(config: &AppConfig, palette: &TaskbarColorPalette) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        config.widget_mode.id().hash(&mut h);
        config.floating.style.id().hash(&mut h);
        config.ultra_widget_ram_mode.hash(&mut h);
        config.taskbar.layout_mode.id().hash(&mut h);
        config.taskbar.arrow_pack.id().hash(&mut h);
        config.taskbar.custom_up_icon_path.hash(&mut h);
        config.taskbar.custom_down_icon_path.hash(&mut h);
        config.taskbar.hide_arrows.hash(&mut h);
        config.taskbar.swap_order.hash(&mut h);
        config.taskbar.dynamic_arrow_spacing.hash(&mut h);
        config.taskbar.active_arrow_speed_gap_px().hash(&mut h);
        config.taskbar.line_spacing_px.hash(&mut h);
        config.taskbar.font_family.hash(&mut h);
        config.taskbar.font_weight.id().hash(&mut h);
        ((config.taskbar.font_size_pt * 10.0) as i32).hash(&mut h);
        ((config.taskbar.font_size_scale * 100.0) as i32).hash(&mut h);
        ((config.taskbar.border_width * 10.0) as i32).hash(&mut h);
        ((config.taskbar.corner_radius * 10.0) as i32).hash(&mut h);
        ((config.floating.corner_radius * 10.0) as i32).hash(&mut h);
        palette.upload_arrow_color.to_u32_rgba().hash(&mut h);
        palette.download_arrow_color.to_u32_rgba().hash(&mut h);
        palette.pill_bg_color.to_u32_rgba().hash(&mut h);
        palette.border_color.to_u32_rgba().hash(&mut h);
        palette.glow_color.to_u32_rgba().hash(&mut h);
        h.finish()
    }

    fn ensure_surface(&mut self, w: i32, h: i32) -> Result<(), String> {
        let needs_new = match &self.surface {
            Some(s) => w > s.cap_w || h > s.cap_h || s.cap_w > w * 2 + 128 || s.cap_h > h * 2 + 64,
            None => true,
        };
        if needs_new {
            let cap_w = (w + 48).max(168);
            let cap_h = (h + 12).max(52);
            self.surface = Some(CpuSurface::create(cap_w, cap_h)?);
            self.last_frame_key = None;
            self.last_presented_rect = None;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render_and_present(
        &mut self,
        hwnd: HWND,
        anchor_x: i32,
        anchor_y: i32,
        config: &AppConfig,
        sample: &SpeedSample,
        wifi_label: &str,
        recent_rx: &VecDeque<f64>,
        recent_tx: &VecDeque<f64>,
        dpi: u32,
        taskbar_height: i32,
    ) -> Result<(i32, i32), String> {
        let (w, h) = self.measure_widget_size_for_sample(config, sample, dpi, taskbar_height);
        self.ensure_surface(w, h)?;

        let s = self.effective_scale(config, dpi, taskbar_height);
        let dpi_s = dpi as f32 / 96.0;
        let font_px = (11.5 * s).clamp(8.5, 28.0);
        let taskbar_light = self.current_taskbar_light();
        let palette: TaskbarColorPalette = config.taskbar.effective_palette(taskbar_light);

        let fmt_opts = SpeedFormatOptions::from_config(config);
        let up_str = format_speed_with_options(sample.tx_bytes_per_sec, fmt_opts).compact();
        let dn_str = format_speed_with_options(sample.rx_bytes_per_sec, fmt_opts).compact();

        let up_col = speed_color_for_bps(
            sample.tx_bytes_per_sec,
            &config.taskbar,
            palette.upload_text_color,
        );
        let dn_col = speed_color_for_bps(
            sample.rx_bytes_per_sec,
            &config.taskbar,
            palette.download_text_color,
        );

        let is_floating = config.widget_mode == WidgetMode::Floating;
        let is_glass_card = is_floating && config.floating.style == FloatingStyle::GlassCard;
        let pill_opacity = if is_floating {
            config.floating.opacity.clamp(0.15, 1.0)
        } else {
            config.taskbar.pill_opacity
        };
        let corner_radius = if is_floating {
            config.floating.corner_radius
        } else {
            config.taskbar.corner_radius
        };

        let speed_mbps = ((sample.rx_bytes_per_sec + sample.tx_bytes_per_sec) * 8.0) / 1_000_000.0;
        let reactive_boost: f32 = if config.taskbar.speed_reactive_glow && speed_mbps > 0.05 {
            (((speed_mbps.ln_1p() / 5.5) * 0.65) as f32).clamp(0.0, 0.65)
        } else {
            0.0
        };
        let glow_alpha = (config.taskbar.glow_intensity * 0.70 + reactive_boost).clamp(0.0, 1.0);

        let spark_sig = if is_glass_card {
            use std::hash::{Hash, Hasher};
            let mut sh = std::collections::hash_map::DefaultHasher::new();
            for &v in recent_rx.iter().chain(recent_tx.iter()) {
                ((v * 0.1) as u64).hash(&mut sh);
            }
            sh.finish()
        } else {
            0
        };

        let cur_key = FrameRenderKey {
            w,
            h,
            dpi,
            taskbar_light,
            up_str: up_str.clone(),
            dn_str: dn_str.clone(),
            up_col: up_col.to_u32_rgba(),
            dn_col: dn_col.to_u32_rgba(),
            glow_q: (glow_alpha * 100.0).round() as u16,
            pill_opacity_q: (pill_opacity * 100.0).round() as u16,
            style_sig: Self::compute_style_signature(config, &palette),
            wifi_label: if is_glass_card {
                wifi_label.to_string()
            } else {
                String::new()
            },
            spark_sig,
        };

        let pixels_dirty = self.last_frame_key.as_ref() != Some(&cur_key);
        if pixels_dirty {
            let icon_px = ((font_px * 1.05).round() as u32).clamp(10, 36);
            let arrow_col_w = self.compute_arrow_col_width(config, font_px, icon_px as f32);
            let arrow_gap = if arrow_col_w > 0.0 {
                config.taskbar.active_arrow_speed_gap_px() as f32 * dpi_s
            } else {
                0.0
            };

            let radius = (corner_radius * dpi_s).min((h as f32) * 0.48);

            // 1. Clear surface to 1/255 alpha hit-target fill so 0% opacity floating text stays clickable
            self.surface
                .as_mut()
                .unwrap()
                .clear_active_rect(w, h, 0x0100_0000);

            // 2. Layered speed-reactive outer glow
            if glow_alpha > 0.02 && pill_opacity > 0.01 && palette.glow_color.a > 0 {
                let base_a = (palette.glow_color.a as f32 / 255.0).max(0.45);
                let outer_col = palette
                    .glow_color
                    .with_alpha((glow_alpha * 0.34 * base_a * 255.0).round() as u8);
                let rim_col = palette
                    .glow_color
                    .with_alpha((glow_alpha * 0.56 * base_a * 255.0).round() as u8);
                let surf = self.surface.as_mut().unwrap();
                surf.stroke_rounded_rect(
                    1.2,
                    1.2,
                    w as f32 - 1.2,
                    h as f32 - 1.2,
                    radius,
                    3.4 * dpi_s,
                    outer_col,
                );
                surf.stroke_rounded_rect(
                    0.8,
                    0.8,
                    w as f32 - 0.8,
                    h as f32 - 0.8,
                    radius,
                    1.6 * dpi_s,
                    rim_col,
                );
            }

            // 3. Pill / Card background
            if pill_opacity > 0.01 {
                let bg = palette.pill_bg_color.scaled_alpha(pill_opacity);
                self.surface.as_mut().unwrap().fill_rounded_rect(
                    1.0,
                    1.0,
                    w as f32 - 1.0,
                    h as f32 - 1.0,
                    radius,
                    bg,
                );
            }

            // 4. Border stroke
            if config.taskbar.border_width > 0.1 && palette.border_color.a > 0 {
                let border_col = if reactive_boost > 0.05 {
                    palette
                        .border_color
                        .scaled_alpha((0.75 + reactive_boost).min(1.0))
                } else {
                    palette.border_color
                };
                let half = config.taskbar.border_width * 0.5;
                self.surface.as_mut().unwrap().stroke_rounded_rect(
                    1.0 + half,
                    1.0 + half,
                    w as f32 - 1.0 - half,
                    h as f32 - 1.0 - half,
                    radius,
                    config.taskbar.border_width,
                    border_col,
                );
            }

            // 5. Speed rows / GlassCard contents (queue DirectWrite text after CpuSurface raster ops)
            self.text_engine.begin_text_batch();
            let pad_x = (6.5 * s).round();
            if is_glass_card {
                self.draw_floating_glass_card(
                    w as f32,
                    h as f32,
                    s,
                    font_px,
                    wifi_label,
                    &up_str,
                    &dn_str,
                    sample,
                    config,
                    &palette,
                    icon_px,
                    arrow_col_w,
                    arrow_gap,
                    recent_rx,
                    recent_tx,
                );
            } else {
                let use_horizontal = if is_floating {
                    config.floating.style == FloatingStyle::HorizontalBar
                } else {
                    config.taskbar.layout_mode == LayoutMode::SingleLineHorizontal
                };
                let up_first = !config.taskbar.swap_order;

                if use_horizontal {
                    let (left_is_ul, left_str, left_bps) = if up_first {
                        (true, up_str.as_str(), sample.tx_bytes_per_sec)
                    } else {
                        (false, dn_str.as_str(), sample.rx_bytes_per_sec)
                    };
                    let (right_is_ul, right_str, right_bps) = if up_first {
                        (false, dn_str.as_str(), sample.rx_bytes_per_sec)
                    } else {
                        (true, up_str.as_str(), sample.tx_bytes_per_sec)
                    };
                    let cell_gap = 9.0 * s;
                    let (left_w, right_w) = if config.taskbar.dynamic_arrow_spacing {
                        self.text_engine.select_font(
                            &config.taskbar.font_family,
                            gdi_font_weight(config.taskbar.font_weight),
                            font_px,
                        );
                        let lw_txt = self.text_engine.measure_text_width(left_str, true);
                        let rw_txt = self.text_engine.measure_text_width(right_str, true);
                        (
                            arrow_col_w + arrow_gap + lw_txt + 1.5,
                            arrow_col_w + arrow_gap + rw_txt + 1.5,
                        )
                    } else {
                        let half_w = (w as f32 - pad_x * 2.0 - cell_gap) * 0.5;
                        (half_w, half_w)
                    };

                    self.draw_speed_row(
                        pad_x,
                        1.0,
                        left_w,
                        h as f32 - 2.0,
                        font_px,
                        left_is_ul,
                        left_str,
                        left_bps,
                        config,
                        &palette,
                        icon_px,
                        arrow_col_w,
                        arrow_gap,
                    );
                    self.draw_speed_row(
                        pad_x + left_w + cell_gap,
                        1.0,
                        right_w,
                        h as f32 - 2.0,
                        font_px,
                        right_is_ul,
                        right_str,
                        right_bps,
                        config,
                        &palette,
                        icon_px,
                        arrow_col_w,
                        arrow_gap,
                    );
                } else {
                    let line_h = (font_px * 1.12).max(11.0 * s);
                    let pair_gap = ((1.0 + config.taskbar.line_spacing_px.clamp(-4, 4) as f32)
                        * dpi_s)
                        .max(-3.0 * s);
                    let total_pair_h = line_h * 2.0 + pair_gap;
                    let top_y =
                        ((h as f32 - total_pair_h) * 0.5).clamp(1.0, (h as f32 - line_h).max(1.0));
                    let bot_y = (top_y + line_h + pair_gap)
                        .min((h as f32 - line_h - 1.0).max(top_y + line_h * 0.72));

                    let (top_is_ul, top_str, top_bps) = if up_first {
                        (true, up_str.as_str(), sample.tx_bytes_per_sec)
                    } else {
                        (false, dn_str.as_str(), sample.rx_bytes_per_sec)
                    };
                    let (bot_is_ul, bot_str, bot_bps) = if up_first {
                        (false, dn_str.as_str(), sample.rx_bytes_per_sec)
                    } else {
                        (true, up_str.as_str(), sample.tx_bytes_per_sec)
                    };

                    self.draw_speed_row(
                        pad_x,
                        top_y,
                        w as f32 - pad_x * 2.0,
                        line_h,
                        font_px,
                        top_is_ul,
                        top_str,
                        top_bps,
                        config,
                        &palette,
                        icon_px,
                        arrow_col_w,
                        arrow_gap,
                    );
                    self.draw_speed_row(
                        pad_x,
                        bot_y,
                        w as f32 - pad_x * 2.0,
                        line_h,
                        font_px,
                        bot_is_ul,
                        bot_str,
                        bot_bps,
                        config,
                        &palette,
                        icon_px,
                        arrow_col_w,
                        arrow_gap,
                    );
                }
            }

            if let Some(ref mut surf) = self.surface {
                self.text_engine.flush_text_batch(surf, w, h);
            }

            self.last_frame_key = Some(cur_key);
        }

        let target_rect = (hwnd.0 as isize, anchor_x, anchor_y, w, h);
        if pixels_dirty || self.last_presented_rect != Some(target_rect) {
            if let Some(surf) = &self.surface {
                surf.present_layered(hwnd, anchor_x, anchor_y, w, h)?;
                self.last_presented_rect = Some(target_rect);
            }
        }

        Ok((w, h))
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_floating_glass_card(
        &mut self,
        w: f32,
        h: f32,
        s: f32,
        font_px: f32,
        wifi_label: &str,
        up_str: &str,
        dn_str: &str,
        sample: &SpeedSample,
        config: &AppConfig,
        palette: &TaskbarColorPalette,
        icon_px: u32,
        arrow_col_w: f32,
        arrow_gap: f32,
        recent_rx: &VecDeque<f64>,
        recent_tx: &VecDeque<f64>,
    ) {
        let pad = 10.0 * s;
        let title = if wifi_label.trim().is_empty() {
            sample.active_adapter_name.as_str()
        } else {
            wifi_label
        };

        let meta_px = (font_px * 0.88).max(8.5);
        self.text_engine
            .select_font(&config.taskbar.font_family, 600, meta_px);
        if let Some(ref mut surf) = self.surface {
            self.text_engine.draw_text_line(
                surf,
                pad,
                6.0 * s,
                (w - pad * 2.0).max(40.0),
                16.0 * s,
                title,
                palette.upload_text_color.scaled_alpha(0.78),
                false,
                false,
                false,
            );
        }

        let mid_y = 24.0 * s;
        let row_h = 20.0 * s;
        let half_w = (w - pad * 2.0 - 8.0 * s) * 0.5;
        let up_first = !config.taskbar.swap_order;
        let (left_is_ul, left_str, left_bps) = if up_first {
            (true, up_str, sample.tx_bytes_per_sec)
        } else {
            (false, dn_str, sample.rx_bytes_per_sec)
        };
        let (right_is_ul, right_str, right_bps) = if up_first {
            (false, dn_str, sample.rx_bytes_per_sec)
        } else {
            (true, up_str, sample.tx_bytes_per_sec)
        };
        self.draw_speed_row(
            pad,
            mid_y,
            half_w,
            row_h,
            font_px,
            left_is_ul,
            left_str,
            left_bps,
            config,
            palette,
            icon_px,
            arrow_col_w,
            arrow_gap,
        );
        self.draw_speed_row(
            pad + half_w + 8.0 * s,
            mid_y,
            half_w,
            row_h,
            font_px,
            right_is_ul,
            right_str,
            right_bps,
            config,
            palette,
            icon_px,
            arrow_col_w,
            arrow_gap,
        );

        let sp_top = 48.0 * s;
        let sp_bot = (h - 8.0 * s).max(sp_top + 10.0);
        let sp_h = sp_bot - sp_top;
        let sp_w = (w - pad * 2.0).max(20.0);
        let max_v = recent_rx
            .iter()
            .chain(recent_tx.iter())
            .copied()
            .fold(12_500.0f64, f64::max);

        if let Some(ref mut surf) = self.surface {
            for (series, col) in [
                (recent_rx, palette.download_arrow_color),
                (recent_tx, palette.upload_arrow_color),
            ] {
                let n = series.len();
                if n < 2 {
                    continue;
                }
                let line_col = col.with_alpha(230);
                for i in 0..(n - 1) {
                    let x0 = pad + sp_w * (i as f32 / (n - 1) as f32);
                    let x1 = pad + sp_w * ((i + 1) as f32 / (n - 1) as f32);
                    let y0 = sp_bot - ((series[i].max(0.0) / max_v).clamp(0.0, 1.0) as f32) * sp_h;
                    let y1 =
                        sp_bot - ((series[i + 1].max(0.0) / max_v).clamp(0.0, 1.0) as f32) * sp_h;
                    surf.draw_line_aa(x0, y0, x1, y1, 1.5, line_col);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_speed_row(
        &mut self,
        x: f32,
        y: f32,
        row_w: f32,
        row_h: f32,
        font_px: f32,
        is_upload: bool,
        text: &str,
        raw_bps: f64,
        config: &AppConfig,
        palette: &TaskbarColorPalette,
        icon_px: u32,
        arrow_col_w: f32,
        arrow_gap: f32,
    ) {
        let arrow_col = if is_upload {
            palette.upload_arrow_color
        } else {
            palette.download_arrow_color
        };
        let base_text_col = if is_upload {
            palette.upload_text_color
        } else {
            palette.download_text_color
        };
        let text_col = speed_color_for_bps(raw_bps, &config.taskbar, base_text_col);

        let text_x = if arrow_col_w > 0.0 && !config.taskbar.hide_arrows {
            if let Some(badge) = arrow_text_badge(config.taskbar.arrow_pack, is_upload) {
                if !badge.is_empty() {
                    let badge_px = (font_px * 0.86).max(8.0);
                    self.text_engine
                        .select_font(&config.taskbar.font_family, 700, badge_px);
                    if let Some(ref mut surf) = self.surface {
                        self.text_engine.draw_text_line(
                            surf,
                            x,
                            y,
                            arrow_col_w,
                            row_h,
                            badge,
                            arrow_col,
                            false,
                            true,
                            false,
                        );
                    }
                }
            } else {
                let custom_path = if is_upload {
                    config.taskbar.custom_up_icon_path.as_deref()
                } else {
                    config.taskbar.custom_down_icon_path.as_deref()
                };
                if let Some(rendered) = self.icon_cache.get_or_render(
                    config.taskbar.arrow_pack,
                    is_upload,
                    custom_path,
                    arrow_col,
                    icon_px,
                ) {
                    let ix = (x + (arrow_col_w - icon_px as f32) * 0.5).round() as i32;
                    let iy = (y + (row_h - icon_px as f32) * 0.5).round() as i32;
                    if let Some(ref mut surf) = self.surface {
                        surf.blit_icon(ix, iy, rendered);
                    }
                }
            }
            x + arrow_col_w + arrow_gap
        } else {
            x
        };

        let avail_w = (row_w - (text_x - x)).max(8.0);
        self.text_engine.select_font(
            &config.taskbar.font_family,
            gdi_font_weight(config.taskbar.font_weight),
            font_px,
        );
        if let Some(ref mut surf) = self.surface {
            self.text_engine.draw_text_line(
                surf, text_x, y, avail_w, row_h, text, text_col, true, false, true,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pure_cpu_renderer_respects_dual_gap_and_unit_aware_static_budgets() {
        for ultra_mode in [true, false] {
            let mut renderer = TaskbarRenderer::new(ultra_mode).expect("Renderer init");
            let sample = SpeedSample {
                rx_bytes_per_sec: 180.0, // ~1.4 Kbps
                tx_bytes_per_sec: 120.0,
                has_active_network: true,
                ..Default::default()
            };

            let mut cfg = AppConfig::default();
            cfg.ultra_widget_ram_mode = ultra_mode;
            cfg.taskbar.dynamic_arrow_spacing = false;
            cfg.unit_mode = UnitMode::AutoBits;
            cfg.show_idle_lt_point_one = false;

            cfg.taskbar.static_arrow_speed_gap_px = 2;
            let (w_gap2, _) = renderer.measure_widget_size_for_sample(&cfg, &sample, 120, 48);

            cfg.taskbar.static_arrow_speed_gap_px = 10;
            let (w_gap10, _) = renderer.measure_widget_size_for_sample(&cfg, &sample, 120, 48);

            // Increasing static gap from 2px to 10px at 125% DPI (8 * 1.25 = 10px) MUST widen the pill!
            assert!(
                w_gap10 >= w_gap2 + 9,
                "ultra={ultra_mode}: Static gap 10px ({w_gap10}) must exceed 2px ({w_gap2}) by ~10px"
            );

            // FixedKbps (4 integer digits) must budget wider than FixedMbps / AutoBits (2 integer digits)
            cfg.taskbar.static_arrow_speed_gap_px = 4;
            cfg.unit_mode = UnitMode::FixedMbps;
            let (w_mbps, _) = renderer.measure_widget_size_for_sample(&cfg, &sample, 120, 48);
            cfg.unit_mode = UnitMode::FixedKbps;
            let (w_kbps, _) = renderer.measure_widget_size_for_sample(&cfg, &sample, 120, 48);
            assert!(
                w_kbps > w_mbps + 8,
                "ultra={ultra_mode}: FixedKbps ({w_kbps}) must reserve 2 more digits than FixedMbps ({w_mbps})"
            );

            // Dynamic mode uses its own independent `arrow_speed_gap_px` setting
            cfg.taskbar.dynamic_arrow_spacing = true;
            cfg.taskbar.arrow_speed_gap_px = 2;
            cfg.taskbar.static_arrow_speed_gap_px = 10;
            let (w_dyn2, _) = renderer.measure_widget_size_for_sample(&cfg, &sample, 120, 48);
            cfg.taskbar.arrow_speed_gap_px = 9;
            let (w_dyn9, _) = renderer.measure_widget_size_for_sample(&cfg, &sample, 120, 48);
            assert!(w_dyn9 > w_dyn2 + 6);
        }
    }

    #[test]
    fn cpu_surface_sdf_and_grayscale_glyphs_stay_strictly_premultiplied() {
        let mut surf = CpuSurface::create(120, 40).unwrap();
        let mut txt = CpuTextEngine::new().unwrap();
        assert!(txt.select_font("Segoe UI Variable", 600, 14.0));

        // Tabular figures invariant: "1.1 Mbps" == "8.8 Mbps"
        let w1 = txt.measure_text_width("1.1 Mbps", true);
        let w8 = txt.measure_text_width("8.8 Mbps", true);
        assert!(
            (w1 - w8).abs() < 0.01,
            "Tabular digits must match width ({w1} vs {w8})"
        );

        surf.clear_active_rect(120, 40, 0x0100_0000);
        surf.fill_rounded_rect(2.0, 2.0, 118.0, 38.0, 8.0, RgbaColor::new(15, 23, 42, 200));
        txt.draw_text_line(
            &mut surf,
            8.0,
            4.0,
            104.0,
            32.0,
            "98.4 Mbps",
            RgbaColor::rgb(248, 250, 252),
            true,
            false,
            true,
        );

        // Verify EVERY pixel satisfies premultiplied BGRA invariant (R <= A, G <= A, B <= A)
        for &px in surf.pixels_mut().iter() {
            let a = (px >> 24) & 0xFF;
            let r = (px >> 16) & 0xFF;
            let g = (px >> 8) & 0xFF;
            let b = px & 0xFF;
            assert!(
                r <= a && g <= a && b <= a,
                "Premultiplied invariant violated: a={a} r={r} g={g} b={b}"
            );
        }
    }

    #[test]
    fn d2d_software_directwrite_renders_premultiplied_text_and_switches_modes() {
        let mut surf = CpuSurface::create(140, 40).unwrap();
        let mut txt = CpuTextEngine::new().unwrap();
        txt.set_ultra_ram_mode(false);
        assert!(txt.select_font("Segoe UI Variable", 600, 14.0));

        let w1 = txt.measure_text_width("1.1 Mbps", true);
        let w8 = txt.measure_text_width("8.8 Mbps", true);
        assert!(
            (w1 - w8).abs() < 0.05,
            "DirectWrite tnum digits must match width ({w1} vs {w8})"
        );

        surf.clear_active_rect(140, 40, 0x0100_0000);
        surf.fill_rounded_rect(2.0, 2.0, 138.0, 38.0, 8.0, RgbaColor::new(15, 23, 42, 210));
        let before_bright = surf
            .pixels_mut()
            .iter()
            .filter(|&&px| ((px >> 16) & 0xFF) > 150)
            .count();

        txt.begin_text_batch();
        txt.draw_text_line(
            &mut surf,
            8.0,
            4.0,
            124.0,
            32.0,
            "98.4 Mbps",
            RgbaColor::rgb(248, 250, 252),
            true,
            false,
            true,
        );
        txt.flush_text_batch(&mut surf, 140, 40);

        let after_bright = surf
            .pixels_mut()
            .iter()
            .filter(|&&px| ((px >> 16) & 0xFF) > 150)
            .count();
        assert!(
            after_bright > before_bright + 20,
            "DirectWrite text should draw visible light pixels ({before_bright} -> {after_bright})"
        );
        for &px in surf.pixels_mut().iter() {
            let a = (px >> 24) & 0xFF;
            let r = (px >> 16) & 0xFF;
            let g = (px >> 8) & 0xFF;
            let b = px & 0xFF;
            assert!(
                r <= a && g <= a && b <= a,
                "D2D premultiplied invariant violated: a={a} r={r} g={g} b={b}"
            );
        }

        // Switching to Ultra RAM Mode cleanly drops Direct2D backend & falls back to GDI text
        txt.set_ultra_ram_mode(true);
        assert!(txt.select_font("Segoe UI Variable", 600, 14.0));
        assert!(txt.measure_text_width("98.4 Mbps", true) > 10.0);
    }
}
