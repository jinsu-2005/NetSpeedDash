use crate::config::{ArrowPack, RgbaColor, ThemePreset, TimeFormat};
use crate::format::{format_hour_short, nice_byte_ticks};
use crate::icons::{arrow_text_badge, IconBitmapCache};
use crate::network::winrt_usage::UsageBucket;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use tiny_skia::{
    Color, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Paint, Path, PathBuilder,
    Pixmap, Point, Rect, SpreadMode, Stroke, StrokeDash, Transform,
};

/// Single canonical plot area shared by BOTH chart renderers and mouse hover/click hit-testers
/// so hovered/clicked bar index `i = ((mouse_x - plot.left) / slot_w).floor()` can never drift.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlotRect {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
}

impl PlotRect {
    pub const USAGE_CANVAS_W: u32 = 660;
    pub const USAGE_CANVAS_H: u32 = 210;
    pub const USAGE_PAD_L: f32 = 10.0;
    pub const USAGE_PAD_R: f32 = 10.0;
    pub const USAGE_PAD_T: f32 = 10.0;
    pub const USAGE_PAD_B: f32 = 10.0;

    pub fn for_usage_chart(canvas_w: u32, canvas_h: u32) -> Self {
        let w = canvas_w as f32;
        let h = canvas_h as f32;
        Self {
            left: Self::USAGE_PAD_L,
            top: Self::USAGE_PAD_T,
            width: (w - Self::USAGE_PAD_L - Self::USAGE_PAD_R).max(10.0),
            height: (h - Self::USAGE_PAD_T - Self::USAGE_PAD_B).max(10.0),
        }
    }

    #[inline]
    pub fn right(&self) -> f32 {
        self.left + self.width
    }

    #[inline]
    pub fn bottom(&self) -> f32 {
        self.top + self.height
    }

    /// Maps raw canvas X coordinate to bar index `0..count`, returning `None` if outside `[left, right)`.
    pub fn hit_test_bar_px(&self, mouse_x_px: f32, count: usize) -> Option<usize> {
        if count == 0 || !mouse_x_px.is_finite() {
            return None;
        }
        if mouse_x_px < self.left || mouse_x_px >= self.right() {
            return None;
        }
        let slot_w = self.width / count as f32;
        let idx = ((mouse_x_px - self.left) / slot_w).floor() as isize;
        if idx < 0 || idx >= count as isize {
            None
        } else {
            Some(idx as usize)
        }
    }

    /// Maps normalized `norm_x ∈ [0.0, 1.0]` over an image stretched to `canvas_w` into exact bar index.
    pub fn hit_test_bar_norm(&self, norm_x: f32, canvas_w: f32, count: usize) -> Option<usize> {
        if count == 0 || !norm_x.is_finite() || norm_x < 0.0 || norm_x > 1.0 || canvas_w <= 0.0 {
            return None;
        }
        self.hit_test_bar_px(norm_x * canvas_w, count)
    }

    /// Returns exact center X (in canvas pixels) for bar `idx`.
    pub fn bar_center_px(&self, idx: usize, count: usize) -> f32 {
        if count == 0 {
            return self.left;
        }
        let slot_w = self.width / count as f32;
        self.left + slot_w * (idx as f32 + 0.5)
    }

    /// Returns normalized center X ∈ [0.0, 1.0] for bar `idx` inside `canvas_w`.
    pub fn bar_center_norm(&self, idx: usize, canvas_w: f32, count: usize) -> f32 {
        if canvas_w <= 0.0 {
            return 0.5;
        }
        (self.bar_center_px(idx, count) / canvas_w).clamp(0.0, 1.0)
    }
}

pub struct UsageChartOutput {
    pub image: Image,
    pub y_ticks: [String; 4],
    pub x_labels: Vec<String>,
    pub plot_rect: PlotRect,
}

fn skia_color(c: RgbaColor, alpha_override: Option<u8>) -> Color {
    Color::from_rgba8(c.r, c.g, c.b, alpha_override.unwrap_or(c.a))
}

pub fn render_alpha_checkerboard(width: u32, height: u32) -> Image {
    let w = width.max(8);
    let h = height.max(8);
    let Some(mut pixmap) = Pixmap::new(w, h) else {
        return Image::default();
    };
    let cell = 6u32;
    let light = tiny_skia::ColorU8::from_rgba(226, 232, 240, 255).premultiply();
    let dark = tiny_skia::ColorU8::from_rgba(148, 163, 184, 255).premultiply();
    let data = pixmap.pixels_mut();
    for y in 0..h {
        let cy = y / cell;
        let row_off = (y * w) as usize;
        for x in 0..w {
            let cx = x / cell;
            data[row_off + x as usize] = if ((cx + cy) & 1) == 0 { light } else { dark };
        }
    }
    pixmap_to_slint_image(&pixmap)
}

pub(crate) fn pixmap_to_slint_image(pixmap: &Pixmap) -> Image {
    let w = pixmap.width();
    let h = pixmap.height();
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(w, h);
    let dst = buf.make_mut_bytes();
    let src = pixmap.data();
    for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
        let a = s[3];
        if a == 0 {
            d.copy_from_slice(&[0, 0, 0, 0]);
        } else if a == 255 {
            d.copy_from_slice(s);
        } else {
            let af = a as f32 / 255.0;
            d[0] = ((s[0] as f32 / af).min(255.0)) as u8;
            d[1] = ((s[1] as f32 / af).min(255.0)) as u8;
            d[2] = ((s[2] as f32 / af).min(255.0)) as u8;
            d[3] = a;
        }
    }
    Image::from_rgba8(buf)
}

/// Renders a glowing miniature smooth sparkline for the Live Monitor Download / Upload hero cards.
pub fn render_mini_sparkline(
    width: u32,
    height: u32,
    samples: &[f64],
    color: RgbaColor,
) -> Image {
    let w = width.clamp(48, 320);
    let h = height.clamp(20, 120);
    let Some(mut pixmap) = Pixmap::new(w, h) else {
        return Image::default();
    };

    let pad_x = 3.0f32;
    let pad_t = 4.0f32;
    let pad_b = 3.0f32;
    let plot_w = (w as f32 - pad_x * 2.0).max(8.0);
    let plot_h = (h as f32 - pad_t - pad_b).max(6.0);
    let base_y = pad_t + plot_h;

    let raw: Vec<f64> = if samples.len() >= 2 {
        samples.to_vec()
    } else {
        vec![0.0; 16]
    };
    let max_v = raw.iter().copied().fold(0.0f64, f64::max);
    let eff_max = if max_v > 1.0 { max_v * 1.12 } else { 1.0 };

    let pts: Vec<(f32, f32)> = raw
        .iter()
        .enumerate()
        .map(|(i, &v)| {
            let x = pad_x + plot_w * (i as f32 / (raw.len() - 1) as f32);
            let norm = if max_v > 1.0 {
                (v.max(0.0) / eff_max).clamp(0.0, 1.0) as f32
            } else {
                0.04
            };
            let y = base_y - norm * plot_h;
            (x, y)
        })
        .collect();

    let smooth = catmull_rom_2d(&pts, 4, pad_t, base_y);

    let mut fill_pb = PathBuilder::new();
    let mut stroke_pb = PathBuilder::new();
    for (i, &(x, y)) in smooth.iter().enumerate() {
        if i == 0 {
            stroke_pb.move_to(x, y);
            fill_pb.move_to(x, base_y);
            fill_pb.line_to(x, y);
        } else {
            stroke_pb.line_to(x, y);
            fill_pb.line_to(x, y);
        }
    }
    fill_pb.line_to(pad_x + plot_w, base_y);
    fill_pb.close();

    if let Some(fp) = fill_pb.finish() {
        let stops = vec![
            GradientStop::new(0.0, skia_color(color, Some(82))),
            GradientStop::new(1.0, skia_color(color, Some(0))),
        ];
        if let Some(shader) = LinearGradient::new(
            Point::from_xy(0.0, pad_t),
            Point::from_xy(0.0, base_y),
            stops,
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            let paint = Paint {
                shader,
                anti_alias: true,
                ..Default::default()
            };
            pixmap.fill_path(&fp, &paint, FillRule::Winding, Transform::identity(), None);
        }
    }

    if let Some(sp) = stroke_pb.finish() {
        let mut glow = Paint::default();
        glow.set_color(skia_color(color, Some(68)));
        glow.anti_alias = true;
        pixmap.stroke_path(
            &sp,
            &glow,
            &Stroke {
                width: 4.5,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Default::default()
            },
            Transform::identity(),
            None,
        );

        let mut core = Paint::default();
        core.set_color(skia_color(color, Some(245)));
        core.anti_alias = true;
        pixmap.stroke_path(
            &sp,
            &core,
            &Stroke {
                width: 2.0,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Default::default()
            },
            Transform::identity(),
            None,
        );
    }

    pixmap_to_slint_image(&pixmap)
}

/// Renders crisp mini emerald vertical bars for the Live Monitor "Total Today" hero card.
pub fn render_mini_vertical_bars(
    width: u32,
    height: u32,
    values: &[u64],
    color: RgbaColor,
) -> Image {
    let w = width.clamp(36, 200);
    let h = height.clamp(20, 120);
    let Some(mut pixmap) = Pixmap::new(w, h) else {
        return Image::default();
    };

    let bars: Vec<f32> = if values.iter().any(|&v| v > 0) {
        let max_v = values.iter().copied().max().unwrap_or(1).max(1) as f32;
        values
            .iter()
            .map(|&v| (v as f32 / max_v).clamp(0.18, 1.0))
            .collect()
    } else {
        vec![0.30, 0.56, 0.44, 0.92]
    };

    let n = bars.len().max(1);
    let pad_x = 2.0f32;
    let pad_y = 2.0f32;
    let gap = 4.0f32;
    let avail_w = (w as f32 - pad_x * 2.0 - gap * (n.saturating_sub(1) as f32)).max(8.0);
    let bar_w = (avail_w / n as f32).clamp(4.0, 14.0);
    let total_w = bar_w * n as f32 + gap * (n.saturating_sub(1) as f32);
    let start_x = w as f32 - pad_x - total_w;
    let plot_h = (h as f32 - pad_y * 2.0).max(6.0);
    let base_y = pad_y + plot_h;

    for (i, &frac) in bars.iter().enumerate() {
        let bh = (frac * plot_h).max(4.0);
        let x0 = start_x + i as f32 * (bar_w + gap);
        let y0 = base_y - bh;
        if let Some(rect) = Rect::from_xywh(x0, y0, bar_w, bh) {
            if let Some(path) = rounded_rect_path(rect, (bar_w * 0.35).min(3.5)) {
                let top_alpha = if i + 1 == n { 255 } else { 170 + (i as u8 * 22).min(70) };
                let bot_alpha = (top_alpha as f32 * 0.55) as u8;
                let stops = vec![
                    GradientStop::new(0.0, skia_color(color, Some(top_alpha))),
                    GradientStop::new(1.0, skia_color(color, Some(bot_alpha))),
                ];
                if let Some(shader) = LinearGradient::new(
                    Point::from_xy(0.0, y0),
                    Point::from_xy(0.0, base_y),
                    stops,
                    SpreadMode::Pad,
                    Transform::identity(),
                ) {
                    let paint = Paint {
                        shader,
                        anti_alias: true,
                        ..Default::default()
                    };
                    pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
                }
            }
        }
    }

    pixmap_to_slint_image(&pixmap)
}

pub fn render_arrow_icon_image(
    cache: &mut IconBitmapCache,
    pack: ArrowPack,
    is_upload: bool,
    custom_path: Option<&str>,
    tint: RgbaColor,
    size_px: u32,
) -> Image {
    if arrow_text_badge(pack, is_upload).is_some() {
        return Image::default();
    }
    let Some(rendered) = cache.get_or_render(pack, is_upload, custom_path, tint, size_px) else {
        return Image::default();
    };
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(rendered.width, rendered.height);
    let dst = buf.make_mut_bytes();
    for (d, s) in dst
        .chunks_exact_mut(4)
        .zip(rendered.rgba_premul.chunks_exact(4))
    {
        let a = s[3];
        if a == 0 {
            d.copy_from_slice(&[0, 0, 0, 0]);
        } else if a == 255 {
            d.copy_from_slice(s);
        } else {
            let af = a as f32 / 255.0;
            d[0] = ((s[0] as f32 / af).min(255.0)) as u8;
            d[1] = ((s[1] as f32 / af).min(255.0)) as u8;
            d[2] = ((s[2] as f32 / af).min(255.0)) as u8;
            d[3] = a;
        }
    }
    Image::from_rgba8(buf)
}

pub fn render_usage_bar_area_chart(
    width: u32,
    height: u32,
    buckets: &[UsageBucket],
    hover_idx: i32,
    selected_idx: i32,
    time_format: TimeFormat,
    theme: &ThemePreset,
) -> UsageChartOutput {
    let w = width.clamp(120, 2400);
    let h = height.clamp(80, 1200);
    let plot_rect = PlotRect::for_usage_chart(w, h);

    let max_raw = buckets
        .iter()
        .map(|b| b.bytes_received.saturating_add(b.bytes_sent))
        .max()
        .unwrap_or(0);
    let (max_total, asc_ticks) = nice_byte_ticks(max_raw);
    let y_ticks = [
        asc_ticks[3].clone(),
        asc_ticks[2].clone(),
        asc_ticks[1].clone(),
        asc_ticks[0].clone(),
    ];

    let x_labels = build_exact_x_labels(buckets, time_format);

    let Some(mut pixmap) = Pixmap::new(w, h) else {
        return UsageChartOutput {
            image: Image::default(),
            y_ticks,
            x_labels,
            plot_rect,
        };
    };

    let pad_l = plot_rect.left;
    let pad_t = plot_rect.top;
    let plot_w = plot_rect.width;
    let plot_h = plot_rect.height;
    let base_y = plot_rect.bottom();

    let mut grid_paint = Paint::default();
    let grid_col = if theme.is_dark {
        RgbaColor::new(255, 255, 255, 18)
    } else {
        RgbaColor::new(15, 23, 42, 18)
    };
    grid_paint.set_color(skia_color(grid_col, None));
    grid_paint.anti_alias = true;

    let dash = StrokeDash::new(vec![4.0, 5.0], 0.0);
    for i in 0..=3 {
        let y = pad_t + plot_h * (i as f32 / 3.0);
        let mut pb = PathBuilder::new();
        pb.move_to(pad_l, y);
        pb.line_to(pad_l + plot_w, y);
        if let Some(p) = pb.finish() {
            pixmap.stroke_path(
                &p,
                &grid_paint,
                &Stroke {
                    width: 1.0,
                    dash: dash.clone(),
                    ..Default::default()
                },
                Transform::identity(),
                None,
            );
        }
    }

    if buckets.is_empty() {
        return UsageChartOutput {
            image: pixmap_to_slint_image(&pixmap),
            y_ticks,
            x_labels,
            plot_rect,
        };
    }

    let n = buckets.len();
    let col_w = plot_w / n as f32;
    let bar_w = (col_w * 0.56).clamp(4.0, 26.0);

    for (i, b) in buckets.iter().enumerate() {
        let has_traffic = b.bytes_received.saturating_add(b.bytes_sent) > 0;
        let cx = plot_rect.bar_center_px(i, n);
        let is_hovered = has_traffic && hover_idx == i as i32;
        let is_selected = has_traffic && selected_idx == i as i32;

        if is_selected || is_hovered {
            if let Some(hl_rect) = Rect::from_xywh(
                pad_l + col_w * i as f32 + 1.0,
                pad_t,
                (col_w - 2.0).max(4.0),
                plot_h,
            ) {
                if let Some(hl_path) = rounded_rect_path(hl_rect, 6.0) {
                    let mut p = Paint::default();
                    let alpha = if is_selected { 44 } else { 24 };
                    p.set_color(skia_color(theme.accent_primary, Some(alpha)));
                    p.anti_alias = true;
                    pixmap.fill_path(&hl_path, &p, FillRule::Winding, Transform::identity(), None);
                    if is_selected {
                        let mut bp = Paint::default();
                        bp.set_color(skia_color(theme.accent_primary, Some(185)));
                        bp.anti_alias = true;
                        pixmap.stroke_path(
                            &hl_path,
                            &bp,
                            &Stroke {
                                width: 1.4,
                                ..Default::default()
                            },
                            Transform::identity(),
                            None,
                        );
                    }
                }
            }
        }

        let dl_h = ((b.bytes_received as f64 / max_total).clamp(0.0, 1.0) as f32) * plot_h;
        let ul_h = ((b.bytes_sent as f64 / max_total).clamp(0.0, 1.0) as f32) * plot_h;
        let x0 = cx - bar_w * 0.5;

        if dl_h >= 1.5 {
            let y0 = base_y - dl_h;
            if let Some(rect) = Rect::from_xywh(x0, y0, bar_w, dl_h) {
                let r = (bar_w * 0.34).min(5.0);
                if let Some(path) = rounded_rect_path(rect, r) {
                    let alpha_top = if is_hovered || is_selected { 255 } else { 230 };
                    let alpha_bot = if is_hovered || is_selected { 200 } else { 155 };
                    let stops = vec![
                        GradientStop::new(0.0, skia_color(theme.download_color, Some(alpha_top))),
                        GradientStop::new(1.0, skia_color(theme.download_color, Some(alpha_bot))),
                    ];
                    if let Some(shader) = LinearGradient::new(
                        Point::from_xy(0.0, y0),
                        Point::from_xy(0.0, base_y),
                        stops,
                        SpreadMode::Pad,
                        Transform::identity(),
                    ) {
                        let paint = Paint {
                            shader,
                            anti_alias: true,
                            ..Default::default()
                        };
                        pixmap.fill_path(
                            &path,
                            &paint,
                            FillRule::Winding,
                            Transform::identity(),
                            None,
                        );
                    }
                }
            }
        }

        if ul_h >= 1.5 {
            let gap = if dl_h >= 1.5 { 2.0 } else { 0.0 };
            let ul_bottom = (base_y - dl_h - gap).max(pad_t + 2.0);
            let ul_top = (ul_bottom - ul_h).max(pad_t);
            let draw_h = (ul_bottom - ul_top).max(1.5);
            if let Some(rect) = Rect::from_xywh(x0, ul_top, bar_w, draw_h) {
                let r = (bar_w * 0.34).min(5.0);
                if let Some(path) = rounded_rect_path(rect, r) {
                    let alpha = if is_hovered || is_selected { 255 } else { 225 };
                    let mut paint = Paint::default();
                    paint.set_color(skia_color(theme.upload_color, Some(alpha)));
                    paint.anti_alias = true;
                    pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
                }
            }
        }
    }

    UsageChartOutput {
        image: pixmap_to_slint_image(&pixmap),
        y_ticks,
        x_labels,
        plot_rect,
    }
}

fn build_exact_x_labels(buckets: &[UsageBucket], time_format: TimeFormat) -> Vec<String> {
    let n = buckets.len();
    if n == 0 {
        return Vec::new();
    }
    let mut out = vec![String::new(); n];
    if n <= 14 {
        for (i, b) in buckets.iter().enumerate() {
            out[i] = b.label.clone();
        }
        return out;
    }
    if n == 24 {
        for i in 0..24 {
            out[i] = format_hour_short(i as u32, time_format);
        }
        return out;
    }
    if (28..=31).contains(&n) {
        for (i, b) in buckets.iter().enumerate() {
            let day_tok = b
                .label
                .split(|c: char| !c.is_ascii_digit())
                .rfind(|s| !s.is_empty())
                .and_then(|s| s.parse::<u32>().ok())
                .map(|d| d.to_string())
                .unwrap_or_else(|| (i + 1).to_string());
            out[i] = day_tok;
        }
        return out;
    }

    let step = if n >= 20 { 3 } else { 2 };
    let mut last_shown = 0usize;
    for i in (0..n).step_by(step) {
        out[i] = buckets[i].label.clone();
        last_shown = i;
    }
    if n > 1 && last_shown != n - 1 {
        if (n - 1) - last_shown < 2 {
            out[last_shown].clear();
        }
        out[n - 1] = buckets[n - 1].label.clone();
    }
    out
}

pub const GAUGE_SCALE_STOPS_MBPS: [f64; 9] =
    [0.0, 5.0, 10.0, 25.0, 50.0, 100.0, 250.0, 500.0, 1000.0];

pub fn speed_to_gauge_fraction(mbps: f64) -> f32 {
    let v = mbps.max(0.0);
    if !v.is_finite() || v <= 0.0 {
        return 0.0;
    }
    let last = GAUGE_SCALE_STOPS_MBPS.len() - 1;
    if v >= GAUGE_SCALE_STOPS_MBPS[last] {
        return 1.0;
    }
    for idx in 0..last {
        let lo = GAUGE_SCALE_STOPS_MBPS[idx];
        let hi = GAUGE_SCALE_STOPS_MBPS[idx + 1];
        if v <= hi {
            let seg = ((v - lo) / (hi - lo)).clamp(0.0, 1.0);
            return ((idx as f64 + seg) / last as f64) as f32;
        }
    }
    1.0
}

pub fn render_speed_gauge(
    width: u32,
    height: u32,
    mbps: f64,
    progress: f32,
    accent_color: RgbaColor,
    theme: &ThemePreset,
) -> Image {
    let w = width.clamp(160, 800);
    let h = height.clamp(160, 800);
    let Some(mut pixmap) = Pixmap::new(w, h) else {
        return Image::default();
    };

    let cx = w as f32 * 0.5;
    let cy = h as f32 * 0.54;
    let radius = (w.min(h) as f32 * 0.37).max(36.0);
    let start_deg = 150.0f32;
    let total_sweep = 240.0f32;

    let track_col = if theme.is_dark {
        RgbaColor::new(255, 255, 255, 24)
    } else {
        RgbaColor::new(15, 23, 42, 22)
    };
    stroke_arc(&mut pixmap, cx, cy, radius, start_deg, total_sweep, 13.0, track_col);

    let mut tick_paint = Paint::default();
    tick_paint.set_color(skia_color(theme.text_secondary, Some(150)));
    tick_paint.anti_alias = true;
    for i in 0..GAUGE_SCALE_STOPS_MBPS.len() {
        let frac = i as f32 / (GAUGE_SCALE_STOPS_MBPS.len() - 1) as f32;
        let rad = (start_deg + total_sweep * frac).to_radians();
        let r0 = radius + 9.0;
        let r1 = radius + 14.5;
        let mut pb = PathBuilder::new();
        pb.move_to(cx + r0 * rad.cos(), cy + r0 * rad.sin());
        pb.line_to(cx + r1 * rad.cos(), cy + r1 * rad.sin());
        if let Some(p) = pb.finish() {
            pixmap.stroke_path(
                &p,
                &tick_paint,
                &Stroke {
                    width: 1.5,
                    line_cap: LineCap::Round,
                    ..Default::default()
                },
                Transform::identity(),
                None,
            );
        }
    }

    stroke_arc(
        &mut pixmap,
        cx,
        cy,
        radius + 17.5,
        start_deg,
        total_sweep * progress.clamp(0.0, 1.0),
        3.0,
        accent_color.with_alpha(150),
    );

    let frac = speed_to_gauge_fraction(mbps);
    if frac > 0.005 {
        stroke_arc(
            &mut pixmap,
            cx,
            cy,
            radius,
            start_deg,
            total_sweep * frac,
            21.0,
            accent_color.with_alpha(52),
        );
        stroke_arc(
            &mut pixmap,
            cx,
            cy,
            radius,
            start_deg,
            total_sweep * frac,
            13.0,
            accent_color.with_alpha(245),
        );
    }

    pixmap_to_slint_image(&pixmap)
}

pub fn render_speedtest_waveform(
    width: u32,
    height: u32,
    samples: &[f64],
    is_upload: bool,
    theme: &ThemePreset,
) -> Image {
    let w = width.clamp(120, 1600);
    let h = height.clamp(28, 300);
    let Some(mut pixmap) = Pixmap::new(w, h) else {
        return Image::default();
    };

    if samples.len() < 2 {
        return pixmap_to_slint_image(&pixmap);
    }

    let max_v = samples.iter().copied().fold(0.5f64, f64::max).max(1.0);
    let pad_x = 4.0f32;
    let pad_y = 4.0f32;
    let plot_w = (w as f32 - pad_x * 2.0).max(8.0);
    let plot_h = (h as f32 - pad_y * 2.0).max(8.0);
    let base_y = pad_y + plot_h;
    let n = samples.len();

    let mut stroke_pb = PathBuilder::new();
    let mut fill_pb = PathBuilder::new();
    for (i, &val) in samples.iter().enumerate() {
        let x = pad_x + plot_w * (i as f32 / (n - 1) as f32);
        let y = base_y - ((val.max(0.0) / max_v).clamp(0.0, 1.0) as f32) * plot_h;
        if i == 0 {
            stroke_pb.move_to(x, y);
            fill_pb.move_to(x, base_y);
            fill_pb.line_to(x, y);
        } else {
            stroke_pb.line_to(x, y);
            fill_pb.line_to(x, y);
        }
    }
    fill_pb.line_to(pad_x + plot_w, base_y);
    fill_pb.close();

    let col = if is_upload {
        theme.upload_color
    } else {
        theme.download_color
    };

    if let Some(fp) = fill_pb.finish() {
        let stops = vec![
            GradientStop::new(0.0, skia_color(col, Some(85))),
            GradientStop::new(1.0, skia_color(col, Some(10))),
        ];
        if let Some(shader) = LinearGradient::new(
            Point::from_xy(0.0, pad_y),
            Point::from_xy(0.0, base_y),
            stops,
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            let paint = Paint {
                shader,
                anti_alias: true,
                ..Default::default()
            };
            pixmap.fill_path(&fp, &paint, FillRule::Winding, Transform::identity(), None);
        }
    }

    if let Some(sp) = stroke_pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(skia_color(col, Some(235)));
        paint.anti_alias = true;
        pixmap.stroke_path(
            &sp,
            &paint,
            &Stroke {
                width: 1.8,
                line_cap: LineCap::Round,
                ..Default::default()
            },
            Transform::identity(),
            None,
        );
    }

    pixmap_to_slint_image(&pixmap)
}

fn stroke_arc(
    pixmap: &mut Pixmap,
    cx: f32,
    cy: f32,
    radius: f32,
    start_deg: f32,
    sweep_deg: f32,
    stroke_w: f32,
    color: RgbaColor,
) {
    if sweep_deg.abs() < 0.2 {
        return;
    }
    let steps = ((sweep_deg.abs() / 3.0).ceil() as usize).clamp(4, 120);
    let mut pb = PathBuilder::new();
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let rad = (start_deg + sweep_deg * t).to_radians();
        let x = cx + radius * rad.cos();
        let y = cy + radius * rad.sin();
        if i == 0 {
            pb.move_to(x, y);
        } else {
            pb.line_to(x, y);
        }
    }
    if let Some(p) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(skia_color(color, None));
        paint.anti_alias = true;
        pixmap.stroke_path(
            &p,
            &paint,
            &Stroke {
                width: stroke_w,
                line_cap: LineCap::Round,
                ..Default::default()
            },
            Transform::identity(),
            None,
        );
    }
}

pub(crate) fn catmull_rom_2d(
    pts: &[(f32, f32)],
    subdivisions: usize,
    min_y: f32,
    max_y: f32,
) -> Vec<(f32, f32)> {
    if pts.len() < 3 || subdivisions <= 1 {
        return pts.to_vec();
    }
    let mut out = Vec::with_capacity((pts.len() - 1) * subdivisions + 1);
    let last = pts.len() - 1;
    for i in 0..last {
        let p0 = if i == 0 { pts[0] } else { pts[i - 1] };
        let p1 = pts[i];
        let p2 = pts[i + 1];
        let p3 = if i + 1 == last { pts[last] } else { pts[i + 2] };
        for s in 0..subdivisions {
            let t = s as f32 / subdivisions as f32;
            let t2 = t * t;
            let t3 = t2 * t;
            let x = 0.5
                * ((2.0 * p1.0)
                    + (-p0.0 + p2.0) * t
                    + (2.0 * p0.0 - 5.0 * p1.0 + 4.0 * p2.0 - p3.0) * t2
                    + (-p0.0 + 3.0 * p1.0 - 3.0 * p2.0 + p3.0) * t3);
            let y = 0.5
                * ((2.0 * p1.1)
                    + (-p0.1 + p2.1) * t
                    + (2.0 * p0.1 - 5.0 * p1.1 + 4.0 * p2.1 - p3.1) * t2
                    + (-p0.1 + 3.0 * p1.1 - 3.0 * p2.1 + p3.1) * t3);
            out.push((x, y.clamp(min_y, max_y)));
        }
    }
    out.push(pts[last]);
    out
}

pub(crate) fn rounded_rect_path(rect: Rect, radius: f32) -> Option<Path> {
    let r = radius.min(rect.width() * 0.5).min(rect.height() * 0.5).max(0.0);
    if r <= 0.1 {
        let mut pb = PathBuilder::new();
        pb.push_rect(rect);
        return pb.finish();
    }
    let x = rect.left();
    let y = rect.top();
    let right = rect.right();
    let bottom = rect.bottom();
    let k = r * 0.5522848;

    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(right - r, y);
    pb.cubic_to(right - r + k, y, right, y + r - k, right, y + r);
    pb.line_to(right, bottom - r);
    pb.cubic_to(right, bottom - r + k, right - r + k, bottom, right - r, bottom);
    pb.line_to(x + r, bottom);
    pb.cubic_to(x + r - k, bottom, x, bottom - r + k, x, bottom - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_gauge_piecewise_log_stops_match_uniform_fractions() {
        assert!((speed_to_gauge_fraction(0.0) - 0.0).abs() < 1e-6);
        assert!((speed_to_gauge_fraction(10.0) - 0.25).abs() < 1e-4);
        assert!((speed_to_gauge_fraction(50.0) - 0.5).abs() < 1e-4);
        assert!((speed_to_gauge_fraction(250.0) - 0.75).abs() < 1e-4);
        assert!((speed_to_gauge_fraction(1000.0) - 1.0).abs() < 1e-4);
        assert!((speed_to_gauge_fraction(2000.0) - 1.0).abs() < 1e-4);
    }

    #[test]
    fn plot_rect_hit_test_matches_exact_bars_and_rejects_gutters() {
        let canvas_w = PlotRect::USAGE_CANVAS_W as f32;
        let plot = PlotRect::for_usage_chart(PlotRect::USAGE_CANVAS_W, PlotRect::USAGE_CANVAS_H);
        let n = 30usize;

        // Left gutter outside plot must return None
        assert_eq!(plot.hit_test_bar_px(0.0, n), None);
        assert_eq!(plot.hit_test_bar_px(plot.left - 0.5, n), None);
        assert_eq!(plot.hit_test_bar_norm(0.0, canvas_w, n), None);

        // Right gutter outside plot must return None
        assert_eq!(plot.hit_test_bar_px(plot.right(), n), None);
        assert_eq!(plot.hit_test_bar_px(canvas_w, n), None);
        assert_eq!(plot.hit_test_bar_norm(1.0, canvas_w, n), None);

        // Every bar center hits its exact index
        for idx in 0..n {
            let cx = plot.bar_center_px(idx, n);
            assert_eq!(plot.hit_test_bar_px(cx, n), Some(idx));
            let norm = plot.bar_center_norm(idx, canvas_w, n);
            assert_eq!(plot.hit_test_bar_norm(norm, canvas_w, n), Some(idx));
        }

        // First bar left edge & last bar inner edge
        assert_eq!(plot.hit_test_bar_px(plot.left + 0.01, n), Some(0));
        assert_eq!(plot.hit_test_bar_px(plot.right() - 0.01, n), Some(n - 1));
    }
}
