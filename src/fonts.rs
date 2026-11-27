use crate::i18n::Language;
use std::collections::BTreeSet;
use windows::Win32::Foundation::LPARAM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateFontW, DeleteDC, DeleteObject, EnumFontFamiliesExW, SelectObject,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DEFAULT_QUALITY, ENUMLOGFONTEXW,
    FF_DONTCARE, HDC, HFONT, HGDIOBJ, LOGFONTW, OUT_DEFAULT_PRECIS,
};

#[link(name = "gdi32")]
extern "system" {
    fn GetGlyphIndicesW(hdc: HDC, lpstr: *const u16, c: i32, pgi: *mut u16, fl: u32) -> u32;
}

const GGI_MARK_NONEXISTING_GLYPHS: u32 = 1;
const GDI_ERROR: u32 = u32::MAX;

struct DcGuard(HDC);
impl Drop for DcGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { DeleteDC(self.0) };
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

/// Curated set of 11 clean, crisp Windows 11 system fonts suited for dashboard UI and taskbar speed readouts.
/// Excludes CJK/decorative/handwriting/symbol fonts (e.g., Yu Gothic UI, Segoe Print, Wingdings, @vertical).
pub const CURATED_FONTS: &[&str] = &[
    "Segoe UI",
    "Segoe UI Variable",
    "Cascadia Mono",
    "Consolas",
    "Calibri",
    "Arial",
    "Verdana",
    "Tahoma",
    "Trebuchet MS",
    "Bahnschrift",
    "Georgia",
];

unsafe extern "system" fn enum_font_proc(
    lpelfe: *const LOGFONTW,
    _lpntme: *const windows::Win32::Graphics::Gdi::TEXTMETRICW,
    _font_type: u32,
    lparam: LPARAM,
) -> i32 {
    if lpelfe.is_null() || lparam.0 == 0 {
        return 1;
    }
    let elf = unsafe { &*(lpelfe as *const ENUMLOGFONTEXW) };
    let face = &elf.elfLogFont.lfFaceName;
    let end = face.iter().position(|&c| c == 0).unwrap_or(face.len());
    if end > 0 {
        let name = String::from_utf16_lossy(&face[..end]).trim().to_string();
        if !name.is_empty() && !name.starts_with('@') {
            let set = unsafe { &mut *(lparam.0 as *mut BTreeSet<String>) };
            set.insert(name.to_ascii_lowercase());
        }
    }
    1
}

fn installed_font_set() -> BTreeSet<String> {
    let mut installed = BTreeSet::new();
    let hdc = unsafe { CreateCompatibleDC(None) };
    if hdc.is_invalid() {
        return installed;
    }
    let _dc = DcGuard(hdc);
    let lf = LOGFONTW {
        lfCharSet: DEFAULT_CHARSET,
        ..Default::default()
    };
    let set_ptr = &mut installed as *mut BTreeSet<String> as isize;
    unsafe {
        EnumFontFamiliesExW(hdc, &lf, Some(enum_font_proc), LPARAM(set_ptr), 0);
    }
    installed
}

/// Returns true if `font_family` (or its Windows Variable equivalent) is installed on this machine.
pub fn is_font_installed(font_family: &str) -> bool {
    let clean = font_family.trim();
    if clean.is_empty() {
        return false;
    }
    let installed = installed_font_set();
    if installed.is_empty() {
        return true;
    }
    let lower = clean.to_ascii_lowercase();
    installed.contains(&lower)
        || (lower == "segoe ui variable" && installed.contains("segoe ui"))
}

/// Checks via Win32 GDI `GetGlyphIndicesW` whether `font_family` contains glyphs for every
/// non-whitespace code point in `sample` without missing-glyph tofu boxes (`0xFFFF`).
pub fn font_supports_sample(font_family: &str, sample: &str) -> bool {
    let gdi_face = if font_family.trim().eq_ignore_ascii_case("Segoe UI Variable") {
        "Segoe UI"
    } else {
        font_family.trim()
    };
    if gdi_face.is_empty() {
        return false;
    }
    let units: Vec<u16> = sample
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .encode_utf16()
        .collect();
    if units.is_empty() {
        return true;
    }

    let hdc = unsafe { CreateCompatibleDC(None) };
    if hdc.is_invalid() {
        return false;
    }
    let _dc = DcGuard(hdc);

    let mut face_w: Vec<u16> = gdi_face.encode_utf16().collect();
    face_w.push(0);
    let hfont = unsafe {
        CreateFontW(
            -16,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            DEFAULT_QUALITY,
            (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
            windows::core::PCWSTR(face_w.as_ptr()),
        )
    };
    if hfont.is_invalid() {
        return false;
    }
    let _font = FontGuard(hfont);
    let old = unsafe { SelectObject(hdc, HGDIOBJ(hfont.0)) };

    let mut glyphs = vec![0u16; units.len()];
    let ret = unsafe {
        GetGlyphIndicesW(
            hdc,
            units.as_ptr(),
            units.len() as i32,
            glyphs.as_mut_ptr(),
            GGI_MARK_NONEXISTING_GLYPHS,
        )
    };
    unsafe {
        let _ = SelectObject(hdc, old);
    }

    ret != GDI_ERROR && !glyphs.contains(&0xFFFF)
}

/// Normalizes a saved or legacy font name against the curated list, safely mapping
/// removed/decorative/missing fonts (such as `"Yu Gothic UI"` or `"Segoe Print"`) back to `"Segoe UI"`.
pub fn sanitize_font_family(name: &str) -> String {
    let trimmed = name.trim();
    if let Some(&canonical) = CURATED_FONTS
        .iter()
        .find(|&&f| f.eq_ignore_ascii_case(trimmed))
    {
        canonical.to_string()
    } else {
        "Segoe UI".to_string()
    }
}

/// Resolves the effective UI font family to render for `lang` without ever overriding the user's
/// saved `app_font_family` preference in `config.toml`:
/// - For non-Latin scripts (`zh-CN`, `zh-TW`, `ja-JP`, `ko-KR`, `ta-IN`, `hi-IN`), selects the
///   installed Windows 11 script-native UI font (`Microsoft YaHei UI`, `Microsoft JhengHei UI`,
///   `Yu Gothic UI`, `Malgun Gothic`, `Nirmala UI`) so zero `□` tofu boxes ever appear even when
///   `Bahnschrift` or `Segoe UI Variable` is selected.
/// - For Latin/Cyrillic/CE locales, preserves `preferred` whenever it covers the script's glyphs,
///   otherwise falls back cleanly.
pub fn resolve_ui_font_for_language(preferred: &str, lang: Language) -> String {
    let clean = preferred.trim();
    let sample = lang.glyph_probe_sample();

    if !lang.prefers_native_script_font()
        && !clean.is_empty()
        && is_font_installed(clean)
        && font_supports_sample(clean, sample)
    {
        return clean.to_string();
    }

    for &candidate in lang.native_ui_fonts() {
        if is_font_installed(candidate) && font_supports_sample(candidate, sample) {
            return candidate.to_string();
        }
    }

    for &candidate in lang.native_ui_fonts() {
        if is_font_installed(candidate) {
            return candidate.to_string();
        }
    }

    "Segoe UI".to_string()
}

/// Returns the native script font used to render each entry cleanly inside the Settings -> Language
/// dropdown regardless of whichever App Font (`Bahnschrift`, etc.) is currently selected.
pub fn native_font_for_language_label(lang: Language) -> String {
    resolve_ui_font_for_language("Segoe UI", lang)
}

/// Enumerates installed Windows fonts via lightweight GDI `EnumFontFamiliesExW` (zero DirectWrite/GPU DLLs),
/// returning strictly the curated clean Windows 11 system fonts installed on this machine.
pub fn enumerate_installed_fonts() -> Vec<String> {
    let installed = installed_font_set();
    if installed.is_empty() {
        return CURATED_FONTS.iter().map(|&s| s.to_string()).collect();
    }

    let mut result: Vec<String> = CURATED_FONTS
        .iter()
        .filter(|&&f| installed.contains(&f.to_ascii_lowercase()))
        .map(|&f| f.to_string())
        .collect();

    if result.is_empty() {
        result = CURATED_FONTS.iter().map(|&s| s.to_string()).collect();
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enumerates_clean_curated_fonts_only() {
        let fonts = enumerate_installed_fonts();
        assert!(
            !fonts.is_empty() && fonts.len() <= CURATED_FONTS.len(),
            "Expected 1..={} curated fonts, got {}",
            CURATED_FONTS.len(),
            fonts.len()
        );
        assert!(fonts
            .iter()
            .any(|f| f.eq_ignore_ascii_case("Segoe UI") || f.eq_ignore_ascii_case("Segoe UI Variable")));
        assert!(!fonts.iter().any(|f| f.starts_with('@')));
        assert!(!fonts.iter().any(|f| f.eq_ignore_ascii_case("Yu Gothic UI")));
        assert!(!fonts.iter().any(|f| f.eq_ignore_ascii_case("Segoe Print")));
        assert!(!fonts.iter().any(|f| f.eq_ignore_ascii_case("Wingdings")));
    }

    #[test]
    fn sanitize_font_family_falls_back_cleanly() {
        assert_eq!(sanitize_font_family("consolas"), "Consolas");
        assert_eq!(sanitize_font_family("Segoe UI Variable"), "Segoe UI Variable");
        assert_eq!(sanitize_font_family("Yu Gothic UI"), "Segoe UI");
        assert_eq!(sanitize_font_family("Segoe Print"), "Segoe UI");
        assert_eq!(sanitize_font_family(""), "Segoe UI");
    }

    #[test]
    fn bahnschrift_resolves_to_zero_tofu_fonts_for_all_eighteen_locales() {
        for &lang in Language::ALL {
            let resolved = resolve_ui_font_for_language("Bahnschrift", lang);
            assert!(
                font_supports_sample(&resolved, lang.glyph_probe_sample()),
                "Resolved font `{resolved}` is missing glyphs for `{}` (`{}`)",
                lang.id(),
                lang.display_name()
            );
            let dd_font = native_font_for_language_label(lang);
            assert!(
                font_supports_sample(&dd_font, lang.display_name()),
                "Dropdown font `{dd_font}` cannot render native label `{}`",
                lang.display_name()
            );
        }
    }
}
