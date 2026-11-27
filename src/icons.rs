use crate::config::{ArrowPack, RgbaColor};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct RenderedIcon {
    pub width: u32,
    pub height: u32,
    /// Premultiplied BGRA bytes suitable for Direct2D `DXGI_FORMAT_B8G8R8A8_UNORM`.
    pub bgra_premul: Vec<u8>,
    /// Premultiplied RGBA bytes suitable for `tiny-skia::Pixmap`.
    pub rgba_premul: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IconCacheKey {
    pub spec_key: String,
    pub tint: u32,
    pub size_px: u32,
}

#[derive(Default)]
pub struct IconBitmapCache {
    entries: HashMap<IconCacheKey, RenderedIcon>,
}

impl IconBitmapCache {
    pub fn get_or_render(
        &mut self,
        pack: ArrowPack,
        is_upload: bool,
        custom_path: Option<&str>,
        tint: RgbaColor,
        size_px: u32,
    ) -> Option<&RenderedIcon> {
        let size_px = size_px.clamp(8, 128);
        let spec_key = match pack {
            ArrowPack::Custom => format!(
                "custom:{}:{}",
                if is_upload { "up" } else { "dn" },
                custom_path.unwrap_or("")
            ),
            other => format!("{}:{}", other.id(), if is_upload { "up" } else { "dn" }),
        };

        let key = IconCacheKey {
            spec_key,
            tint: tint.to_u32_rgba(),
            size_px,
        };

        if !self.entries.contains_key(&key) {
            let rendered = match pack {
                ArrowPack::Custom => {
                    if let Some(p) = custom_path.filter(|s| !s.trim().is_empty()) {
                        render_custom_file(Path::new(p), tint, size_px)
                            .or_else(|| render_builtin_svg(ArrowPack::ClassicThin, is_upload, tint, size_px))
                    } else {
                        render_builtin_svg(ArrowPack::ClassicThin, is_upload, tint, size_px)
                    }
                }
                other => render_builtin_svg(other, is_upload, tint, size_px),
            }?;
            if self.entries.len() > 256 {
                self.entries.clear();
            }
            self.entries.insert(key.clone(), rendered);
        }

        self.entries.get(&key)
    }
}

pub fn arrow_text_badge(pack: ArrowPack, is_upload: bool) -> Option<&'static str> {
    match pack {
        ArrowPack::TextUlDl => Some(if is_upload { "UL" } else { "DL" }),
        ArrowPack::TextTxRx => Some(if is_upload { "TX" } else { "RX" }),
        ArrowPack::TextUpDn => Some(if is_upload { "UP" } else { "DN" }),
        ArrowPack::BracketArrows => Some(if is_upload { "[↑]" } else { "[↓]" }),
        ArrowPack::None => Some(""),
        _ => None,
    }
}

pub fn builtin_arrow_svg(pack: ArrowPack, is_upload: bool) -> Option<&'static str> {
    match (pack, is_upload) {
        (ArrowPack::ClassicThin, true) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M8 2.2V13.8M8 2.2L3.8 6.5M8 2.2L12.2 6.5" fill="none" stroke="#FFFFFF" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/></svg>"##),
        (ArrowPack::ClassicThin, false) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M8 13.8V2.2M8 13.8L3.8 9.5M8 13.8L12.2 9.5" fill="none" stroke="#FFFFFF" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/></svg>"##),

        (ArrowPack::BoldArrows, true) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M8 1.5L2 7.5H5.8V14.5H10.2V7.5H14L8 1.5Z" fill="#FFFFFF"/></svg>"##),
        (ArrowPack::BoldArrows, false) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M8 14.5L14 8.5H10.2V1.5H5.8V8.5H2L8 14.5Z" fill="#FFFFFF"/></svg>"##),

        (ArrowPack::SleekTriangles, true) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M8 2.5L13.8 12.8H2.2L8 2.5Z" fill="#FFFFFF"/></svg>"##),
        (ArrowPack::SleekTriangles, false) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M8 13.5L2.2 3.2H13.8L8 13.5Z" fill="#FFFFFF"/></svg>"##),

        (ArrowPack::HollowTriangles, true) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M8 3.2L13.2 12.5H2.8L8 3.2Z" fill="none" stroke="#FFFFFF" stroke-width="1.7" stroke-linejoin="round"/></svg>"##),
        (ArrowPack::HollowTriangles, false) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M8 12.8L2.8 3.5H13.2L8 12.8Z" fill="none" stroke="#FFFFFF" stroke-width="1.7" stroke-linejoin="round"/></svg>"##),

        (ArrowPack::Chevrons, true) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M2.6 10.6L8 4.8L13.4 10.6" fill="none" stroke="#FFFFFF" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"/></svg>"##),
        (ArrowPack::Chevrons, false) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M2.6 5.4L8 11.2L13.4 5.4" fill="none" stroke="#FFFFFF" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"/></svg>"##),

        (ArrowPack::DoubleChevrons, true) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M3 8.2L8 3.2L13 8.2M3 13L8 8L13 13" fill="none" stroke="#FFFFFF" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/></svg>"##),
        (ArrowPack::DoubleChevrons, false) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M3 3L8 8L13 3M3 7.8L8 12.8L13 7.8" fill="none" stroke="#FFFFFF" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/></svg>"##),

        (ArrowPack::RoundedPills, true) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect x="2" y="2" width="12" height="12" rx="4" fill="#FFFFFF" fill-opacity="0.28"/><path d="M8 11.5V4.8M8 4.8L5.2 7.6M8 4.8L10.8 7.6" fill="none" stroke="#FFFFFF" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/></svg>"##),
        (ArrowPack::RoundedPills, false) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect x="2" y="2" width="12" height="12" rx="4" fill="#FFFFFF" fill-opacity="0.28"/><path d="M8 4.5V11.2M8 11.2L5.2 8.4M8 11.2L10.8 8.4" fill="none" stroke="#FFFFFF" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/></svg>"##),

        (ArrowPack::LightningBolt, true) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M9.5 1.2L3.5 9H7.6L6.5 14.8L12.5 7H8.4L9.5 1.2Z" fill="#FFFFFF"/></svg>"##),
        (ArrowPack::LightningBolt, false) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M6.5 14.8L12.5 7H8.4L9.5 1.2L3.5 9H7.6L6.5 14.8Z" fill="#FFFFFF"/></svg>"##),

        (ArrowPack::MinimalDots, true) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><circle cx="8" cy="8" r="4.2" fill="#FFFFFF"/></svg>"##),
        (ArrowPack::MinimalDots, false) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><circle cx="8" cy="8" r="4.2" fill="#FFFFFF"/></svg>"##),

        (ArrowPack::StealthAngle, true) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M8 2L14 13L8 10L2 13L8 2Z" fill="#FFFFFF"/></svg>"##),
        (ArrowPack::StealthAngle, false) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M8 14L2 3L8 6L14 3L8 14Z" fill="#FFFFFF"/></svg>"##),

        (ArrowPack::BarArrows, true) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M3 2.5H13M8 5V14M8 5L4.5 8.5M8 5L11.5 8.5" fill="none" stroke="#FFFFFF" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/></svg>"##),
        (ArrowPack::BarArrows, false) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M3 13.5H13M8 11V2M8 11L4.5 7.5M8 11L11.5 7.5" fill="none" stroke="#FFFFFF" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/></svg>"##),

        (ArrowPack::Diamonds, true) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M8 2L13.5 8L8 14L2.5 8L8 2Z" fill="#FFFFFF"/></svg>"##),
        (ArrowPack::Diamonds, false) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M8 2.5L13 8L8 13.5L3 8L8 2.5Z" fill="none" stroke="#FFFFFF" stroke-width="1.9"/></svg>"##),

        (ArrowPack::PlusMinus, true) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M8 3V13M3 8H13" fill="none" stroke="#FFFFFF" stroke-width="2.3" stroke-linecap="round"/></svg>"##),
        (ArrowPack::PlusMinus, false) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M3 8H13" fill="none" stroke="#FFFFFF" stroke-width="2.3" stroke-linecap="round"/></svg>"##),

        (ArrowPack::SharpDarts, true) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M8 1.8L12.6 13.6L8 10.6L3.4 13.6L8 1.8Z" fill="#FFFFFF"/></svg>"##),
        (ArrowPack::SharpDarts, false) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M8 14.2L3.4 2.4L8 5.4L12.6 2.4L8 14.2Z" fill="#FFFFFF"/></svg>"##),

        (ArrowPack::OrbitArrows, true) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><circle cx="8" cy="8" r="6.2" fill="none" stroke="#FFFFFF" stroke-width="1.5"/><path d="M8 11.2V4.8M8 4.8L5.4 7.4M8 4.8L10.6 7.4" fill="none" stroke="#FFFFFF" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/></svg>"##),
        (ArrowPack::OrbitArrows, false) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><circle cx="8" cy="8" r="6.2" fill="none" stroke="#FFFFFF" stroke-width="1.5"/><path d="M8 4.8V11.2M8 11.2L5.4 8.6M8 11.2L10.6 8.6" fill="none" stroke="#FFFFFF" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/></svg>"##),

        (ArrowPack::SignalBars, true) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect x="2" y="10" width="2.5" height="4" rx="1" fill="#FFFFFF"/><rect x="6.5" y="6.5" width="2.5" height="7.5" rx="1" fill="#FFFFFF"/><rect x="11" y="2.5" width="2.5" height="11.5" rx="1" fill="#FFFFFF"/></svg>"##),
        (ArrowPack::SignalBars, false) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><rect x="2" y="2.5" width="2.5" height="11.5" rx="1" fill="#FFFFFF"/><rect x="6.5" y="6.5" width="2.5" height="7.5" rx="1" fill="#FFFFFF"/><rect x="11" y="10" width="2.5" height="4" rx="1" fill="#FFFFFF"/></svg>"##),

        (ArrowPack::SparkPulse, true) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M1.5 11H4.5L7 4L10 12L12 7.5H14.5" fill="none" stroke="#FFFFFF" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/></svg>"##),
        (ArrowPack::SparkPulse, false) => Some(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M1.5 5H4.5L7 12L10 4L12 8.5H14.5" fill="none" stroke="#FFFFFF" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/></svg>"##),

        _ => None,
    }
}

fn render_builtin_svg(
    pack: ArrowPack,
    is_upload: bool,
    tint: RgbaColor,
    size_px: u32,
) -> Option<RenderedIcon> {
    let svg_str = builtin_arrow_svg(pack, is_upload)?;
    rasterize_svg_bytes(svg_str.as_bytes(), tint, size_px)
}

pub fn render_custom_file(
    path: &Path,
    tint: RgbaColor,
    size_px: u32,
) -> Option<RenderedIcon> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if ext == "svg" || ext == "svgz" {
        let data = fs::read(path).ok()?;
        rasterize_svg_bytes(&data, tint, size_px)
    } else {
        rasterize_raster_image(path, tint, size_px)
    }
}

pub fn rasterize_svg_bytes(
    svg_data: &[u8],
    tint: RgbaColor,
    size_px: u32,
) -> Option<RenderedIcon> {
    let opt = resvg::usvg::Options::default();
    let tree = resvg::usvg::Tree::from_data(svg_data, &opt).ok()?;
    let svg_size = tree.size();
    let w = svg_size.width().max(1.0);
    let h = svg_size.height().max(1.0);

    let mut pixmap = resvg::tiny_skia::Pixmap::new(size_px, size_px)?;
    let scale = (size_px as f32 / w).min(size_px as f32 / h);
    let dx = (size_px as f32 - w * scale) * 0.5;
    let dy = (size_px as f32 - h * scale) * 0.5;
    let transform = resvg::tiny_skia::Transform::from_scale(scale, scale).post_translate(dx, dy);

    resvg::render(&tree, transform, &mut pixmap.as_mut());

    Some(tint_premul_rgba_to_rendered(pixmap.data(), size_px, size_px, tint))
}

fn rasterize_raster_image(
    path: &Path,
    tint: RgbaColor,
    size_px: u32,
) -> Option<RenderedIcon> {
    let img = image::open(path).ok()?;
    let resized = img.resize_exact(size_px, size_px, image::imageops::FilterType::Lanczos3);
    let rgba = resized.to_rgba8();
    let raw = rgba.as_raw();

    let mut premul = Vec::with_capacity(raw.len());
    for px in raw.chunks_exact(4) {
        let a = px[3] as u32;
        let r = (px[0] as u32 * a + 127) / 255;
        let g = (px[1] as u32 * a + 127) / 255;
        let b = (px[2] as u32 * a + 127) / 255;
        premul.push(r as u8);
        premul.push(g as u8);
        premul.push(b as u8);
        premul.push(a as u8);
    }

    Some(tint_premul_rgba_to_rendered(&premul, size_px, size_px, tint))
}

fn tint_premul_rgba_to_rendered(
    src_premul_rgba: &[u8],
    width: u32,
    height: u32,
    tint: RgbaColor,
) -> RenderedIcon {
    let len = src_premul_rgba.len();
    let mut bgra_premul = Vec::with_capacity(len);
    let mut rgba_premul = Vec::with_capacity(len);

    let ta = tint.a as u32;
    let tr = tint.r as u32;
    let tg = tint.g as u32;
    let tb = tint.b as u32;

    for px in src_premul_rgba.chunks_exact(4) {
        let src_a = px[3] as u32;
        let out_a = (src_a * ta + 127) / 255;
        let out_r = (tr * out_a + 127) / 255;
        let out_g = (tg * out_a + 127) / 255;
        let out_b = (tb * out_a + 127) / 255;

        rgba_premul.push(out_r as u8);
        rgba_premul.push(out_g as u8);
        rgba_premul.push(out_b as u8);
        rgba_premul.push(out_a as u8);

        bgra_premul.push(out_b as u8);
        bgra_premul.push(out_g as u8);
        bgra_premul.push(out_r as u8);
        bgra_premul.push(out_a as u8);
    }

    RenderedIcon {
        width,
        height,
        bgra_premul,
        rgba_premul,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_vector_arrow_packs_rasterize() {
        let mut cache = IconBitmapCache::default();
        for &pack in ArrowPack::BUILTINS {
            if arrow_text_badge(pack, true).is_none() {
                let up = cache
                    .get_or_render(pack, true, None, RgbaColor::rgb(0, 240, 255), 16)
                    .expect("vector upload icon must render");
                assert_eq!(up.bgra_premul.len(), 16 * 16 * 4);
                assert!(up.bgra_premul.iter().skip(3).step_by(4).any(|&a| a > 0));

                let dn = cache
                    .get_or_render(pack, false, None, RgbaColor::rgb(255, 46, 147), 16)
                    .expect("vector download icon must render");
                assert_eq!(dn.bgra_premul.len(), 16 * 16 * 4);
            }
        }
    }
}
