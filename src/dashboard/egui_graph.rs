use crate::config::{RgbaColor, ThemePreset, UnitMode};
use crate::dashboard::chart_render::{catmull_rom_2d, PlotRect};
use crate::format::format_speed;
use crate::i18n::{extra_strings_for, strings_for, Language};
use egui::{
    epaint::{ImageData, Primitive, TextureId},
    Align2, Color32, Context, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Pos2,
    RawInput, Rect, Stroke as EguiStroke, Theme, ViewportId, ViewportInfo,
};
use slint::{Rgba8Pixel, SharedPixelBuffer};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use tiny_skia::{
    Color, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Paint, PathBuilder, Pixmap,
    Point, SpreadMode, Stroke, StrokeDash, Transform,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveGraphRange {
    Last60s,
    Last3Min,
    Last5Min,
    Last60Min,
    Custom(u32),
}

fn format_offset_label(secs_ago: u32) -> String {
    if secs_ago <= 60 {
        format!("-{secs_ago}s")
    } else if secs_ago % 60 == 0 {
        format!("-{}m", secs_ago / 60)
    } else {
        format!("-{}m{}s", secs_ago / 60, secs_ago % 60)
    }
}

impl LiveGraphRange {
    pub fn from_idx(idx: i32, custom_mins: u32) -> Self {
        match idx {
            1 => Self::Last3Min,
            2 => Self::Last5Min,
            3 => Self::Last60Min,
            4 => Self::Custom(custom_mins.clamp(1, 180)),
            _ => Self::Last60s,
        }
    }

    pub fn window_secs(self) -> usize {
        match self {
            Self::Last60s => 60,
            Self::Last3Min => 180,
            Self::Last5Min => 300,
            Self::Last60Min => 3600,
            Self::Custom(m) => (m.clamp(1, 180) as usize) * 60,
        }
    }

    pub fn x_tick_labels(self) -> [String; 5] {
        self.x_tick_labels_for("Now")
    }

    pub fn x_tick_labels_for(self, now_label: &str) -> [String; 5] {
        let total = self.window_secs() as u32;
        [
            format_offset_label(total),
            format_offset_label((total * 3) / 4),
            format_offset_label(total / 2),
            format_offset_label(total / 4),
            now_label.to_string(),
        ]
    }
}

struct RgbaTexture {
    width: usize,
    height: usize,
    /// Premultiplied sRGBA texels `[r, g, b, a]`
    pixels: Vec<[u8; 4]>,
}

pub struct EguiLiveGraphRenderer {
    ctx: Context,
    textures: HashMap<TextureId, RgbaTexture>,
    start_time: std::time::Instant,
    current_font_group: Option<u8>,
}

impl EguiLiveGraphRenderer {
    pub fn new() -> Self {
        let mut renderer = Self {
            ctx: Context::default(),
            textures: HashMap::new(),
            start_time: std::time::Instant::now(),
            current_font_group: None,
        };
        renderer.ensure_fonts_for_language(Language::En);
        renderer
    }

    fn font_group_key(lang: Language) -> u8 {
        match lang {
            Language::ZhCn => 1,
            Language::ZhTw => 2,
            Language::JaJp => 3,
            Language::KoKr => 4,
            Language::TaIn | Language::HiIn => 5,
            _ => 0,
        }
    }

    fn script_fallback_paths(lang: Language) -> &'static [&'static str] {
        match lang {
            Language::ZhCn => &[
                "C:\\Windows\\Fonts\\msyh.ttc",
                "C:\\Windows\\Fonts\\msyh.ttf",
                "C:\\Windows\\Fonts\\simsun.ttc",
            ],
            Language::ZhTw => &[
                "C:\\Windows\\Fonts\\msjh.ttc",
                "C:\\Windows\\Fonts\\msjh.ttf",
                "C:\\Windows\\Fonts\\mingliu.ttc",
            ],
            Language::JaJp => &[
                "C:\\Windows\\Fonts\\YuGothR.ttc",
                "C:\\Windows\\Fonts\\meiryo.ttc",
                "C:\\Windows\\Fonts\\msgothic.ttc",
            ],
            Language::KoKr => &[
                "C:\\Windows\\Fonts\\malgun.ttf",
                "C:\\Windows\\Fonts\\gulim.ttc",
            ],
            Language::TaIn | Language::HiIn => &[
                "C:\\Windows\\Fonts\\Nirmala.ttc",
                "C:\\Windows\\Fonts\\Nirmala.ttf",
                "C:\\Windows\\Fonts\\mangal.ttf",
                "C:\\Windows\\Fonts\\latha.ttf",
            ],
            _ => &[],
        }
    }

    pub fn ensure_fonts_for_language(&mut self, lang: Language) {
        let group = Self::font_group_key(lang);
        if self.current_font_group == Some(group) {
            return;
        }
        self.current_font_group = Some(group);

        let mut fonts = FontDefinitions::default();
        for path in [
            "C:\\Windows\\Fonts\\segoeui.ttf",
            "C:\\Windows\\Fonts\\arial.ttf",
            "C:\\Windows\\Fonts\\tahoma.ttf",
        ] {
            if let Ok(bytes) = std::fs::read(path) {
                fonts
                    .font_data
                    .insert("ui_sans".to_string(), Arc::new(FontData::from_owned(bytes)));
                fonts
                    .families
                    .entry(FontFamily::Proportional)
                    .or_default()
                    .insert(0, "ui_sans".to_string());
                fonts
                    .families
                    .entry(FontFamily::Monospace)
                    .or_default()
                    .insert(0, "ui_sans".to_string());
                break;
            }
        }
        for path in Self::script_fallback_paths(lang) {
            if let Ok(bytes) = std::fs::read(path) {
                fonts
                    .font_data
                    .insert("script_fallback".to_string(), Arc::new(FontData::from_owned(bytes)));
                let prop = fonts.families.entry(FontFamily::Proportional).or_default();
                prop.insert(1.min(prop.len()), "script_fallback".to_string());
                let mono = fonts.families.entry(FontFamily::Monospace).or_default();
                mono.insert(1.min(mono.len()), "script_fallback".to_string());
                break;
            }
        }
        self.ctx.set_fonts(fonts);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render_live_plot_buffer(
        &mut self,
        logical_w: u32,
        logical_h: u32,
        rx_hist: &VecDeque<f64>,
        tx_hist: &VecDeque<f64>,
        hover_norm: Option<(f32, f32)>,
        range: LiveGraphRange,
        unit_mode: UnitMode,
        theme: &ThemePreset,
        language: Language,
    ) -> SharedPixelBuffer<Rgba8Pixel> {
        self.ensure_fonts_for_language(language);
        let lw = logical_w.clamp(320, 1600) as f32;
        let lh = logical_h.clamp(160, 900) as f32;
        let ppp = 1.5f32;
        let phys_w = (lw * ppp).round() as usize;
        let phys_h = (lh * ppp).round() as usize;

        let dl_series = sample_range_series(rx_hist, range.window_secs(), 60);
        let ul_series = sample_range_series(tx_hist, range.window_secs(), 60);
        let n = dl_series.len().max(2);

        let raw_max_bps = dl_series
            .iter()
            .chain(ul_series.iter())
            .copied()
            .fold(0.0f64, f64::max);

        let (scale_div, unit_suffix, nice_max) = pick_speed_scale(raw_max_bps, unit_mode);

        // Shared logical PlotRect for BOTH curve drawing and exact cursor hover snapping.
        // 36px right margin prevents "Now" from clipping on any DPI or font scaling.
        let plot = PlotRect {
            left: 74.0,
            top: 14.0,
            width: (lw - 74.0 - 36.0).max(40.0),
            height: (lh - 46.0).max(40.0),
        };
        let base_y = plot.bottom();

        let dl_pts_log: Vec<(f32, f32)> = dl_series
            .iter()
            .enumerate()
            .map(|(i, &bps)| {
                let x = plot.left + plot.width * (i as f32 / (n - 1) as f32);
                let frac = ((bps / scale_div) / nice_max).clamp(0.0, 1.0) as f32;
                let y = base_y - frac * plot.height;
                (x, y)
            })
            .collect();
        let ul_pts_log: Vec<(f32, f32)> = ul_series
            .iter()
            .enumerate()
            .map(|(i, &bps)| {
                let x = plot.left + plot.width * (i as f32 / (n - 1) as f32);
                let frac = ((bps / scale_div) / nice_max).clamp(0.0, 1.0) as f32;
                let y = base_y - frac * plot.height;
                (x, y)
            })
            .collect();

        // Determine snapped hover sample strictly inside PlotRect
        let hovered_idx: Option<usize> = hover_norm.and_then(|(nx, ny)| {
            let mx = nx * lw;
            let my = ny * lh;
            if mx < plot.left || mx > plot.right() || my < plot.top - 6.0 || my > base_y + 12.0 {
                return None;
            }
            let frac = ((mx - plot.left) / plot.width).clamp(0.0, 1.0);
            Some(((frac * (n - 1) as f32).round() as usize).min(n - 1))
        });

        // 1. Render buttery-smooth glowing curves, vertical gradient fills, subtle axis lines,
        //    dashed hover guide line, and luminous hover dots with tiny-skia at physical resolution.
        let mut pixmap = Pixmap::new(phys_w as u32, phys_h as u32)
            .unwrap_or_else(|| Pixmap::new(16, 16).unwrap());

        let px = |v: f32| v * ppp;
        let dl_pts_px: Vec<(f32, f32)> = dl_pts_log.iter().map(|&(x, y)| (px(x), px(y))).collect();
        let ul_pts_px: Vec<(f32, f32)> = ul_pts_log.iter().map(|&(x, y)| (px(x), px(y))).collect();

        // Subtle horizontal guide lines (no boxy gridlines!) + crisp left Y-axis hairline
        let hairline_col = if theme.is_dark {
            RgbaColor::new(255, 255, 255, 13)
        } else {
            RgbaColor::new(15, 23, 42, 16)
        };
        let axis_col = if theme.is_dark {
            RgbaColor::new(255, 255, 255, 34)
        } else {
            RgbaColor::new(15, 23, 42, 34)
        };
        let mut line_paint = Paint::default();
        line_paint.anti_alias = true;

        // Horizontal faint hairlines at 0%, 25%, 50%, 75%, 100% (4 clean quarter intervals)
        line_paint.set_color(Color::from_rgba8(
            hairline_col.r,
            hairline_col.g,
            hairline_col.b,
            hairline_col.a,
        ));
        for i in 0..=4 {
            let y = px(plot.top + plot.height * (i as f32 / 4.0));
            let mut pb = PathBuilder::new();
            pb.move_to(px(plot.left), y);
            pb.line_to(px(plot.right()), y);
            if let Some(p) = pb.finish() {
                pixmap.stroke_path(
                    &p,
                    &line_paint,
                    &Stroke {
                        width: 1.0,
                        ..Default::default()
                    },
                    Transform::identity(),
                    None,
                );
            }
        }

        // Subtle left Y-axis line with tiny tick notches at quarter intervals
        line_paint.set_color(Color::from_rgba8(axis_col.r, axis_col.g, axis_col.b, axis_col.a));
        {
            let mut pb = PathBuilder::new();
            pb.move_to(px(plot.left), px(plot.top));
            pb.line_to(px(plot.left), px(base_y));
            for i in 0..=4 {
                let y = px(plot.top + plot.height * (i as f32 / 4.0));
                pb.move_to(px(plot.left - 4.0), y);
                pb.line_to(px(plot.left), y);
            }
            if let Some(p) = pb.finish() {
                pixmap.stroke_path(
                    &p,
                    &line_paint,
                    &Stroke {
                        width: 1.1,
                        ..Default::default()
                    },
                    Transform::identity(),
                    None,
                );
            }
        }

        // Draw smooth Download gradient area + glowing neon curve, then Upload gradient area + glowing curve
        draw_glowing_area_curve(
            &mut pixmap,
            &dl_pts_px,
            px(plot.top),
            px(base_y),
            theme.download_color,
            if theme.is_dark { 108 } else { 78 },
            ppp,
        );
        draw_glowing_area_curve(
            &mut pixmap,
            &ul_pts_px,
            px(plot.top),
            px(base_y),
            theme.upload_color,
            if theme.is_dark { 82 } else { 64 },
            ppp,
        );

        // Draw vertical dashed guide line & glowing curve intersection dots when hovered
        if let Some(idx) = hovered_idx {
            let hx = dl_pts_px[idx].0;
            let dl_y = dl_pts_px[idx].1;
            let ul_y = ul_pts_px[idx].1;

            let dash_col = if theme.is_dark {
                Color::from_rgba8(226, 232, 240, 145)
            } else {
                Color::from_rgba8(30, 41, 59, 130)
            };
            let mut dash_paint = Paint::default();
            dash_paint.set_color(dash_col);
            dash_paint.anti_alias = true;
            let mut pb = PathBuilder::new();
            pb.move_to(hx, px(plot.top));
            pb.line_to(hx, px(base_y));
            if let Some(p) = pb.finish() {
                pixmap.stroke_path(
                    &p,
                    &dash_paint,
                    &Stroke {
                        width: 1.2 * ppp,
                        dash: StrokeDash::new(vec![4.0 * ppp, 4.0 * ppp], 0.0),
                        ..Default::default()
                    },
                    Transform::identity(),
                    None,
                );
            }

            draw_glowing_dot(&mut pixmap, hx, dl_y, theme.download_color, ppp);
            draw_glowing_dot(&mut pixmap, hx, ul_y, theme.upload_color, ppp);
        }

        // Convert premultiplied tiny-skia pixmap into mutable framebuffer for egui crisp text overlay
        let mut fb: Vec<[u8; 4]> = pixmap
            .data()
            .chunks_exact(4)
            .map(|s| [s[0], s[1], s[2], s[3]])
            .collect();

        // 2. Render razor-sharp Y-axis labels, X-axis labels ("Now" in accent blue), and
        //    the sleek floating glass hover tooltip card via egui::Context + Segoe UI!
        let text_col = to_c32(theme.text_secondary, 225);
        let now_col = to_c32(theme.accent_primary, 255);
        let tooltip_bg = if theme.is_dark {
            Color32::from_rgba_unmultiplied(12, 18, 36, 238)
        } else {
            Color32::from_rgba_unmultiplied(255, 255, 255, 245)
        };
        let tooltip_border = if theme.is_dark {
            Color32::from_rgba_unmultiplied(148, 163, 184, 58)
        } else {
            Color32::from_rgba_unmultiplied(15, 23, 42, 34)
        };
        let tooltip_label_col = to_c32(theme.text_secondary, 235);
        let tooltip_val_col = to_c32(theme.text_primary, 255);
        let dl_c32 = to_c32(theme.download_color, 255);
        let ul_c32 = to_c32(theme.upload_color, 255);
        let zero_label = if matches!(
            unit_mode,
            UnitMode::AutoBytes | UnitMode::FixedKBps | UnitMode::FixedMBps
        ) {
            "0 B/s"
        } else {
            "0 bps"
        };
        let s = strings_for(language);
        let ex = extra_strings_for(language);
        let x_ticks = range.x_tick_labels_for(ex.now_label);

        let mut raw_input = RawInput {
            viewport_id: ViewportId::ROOT,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(lw, lh))),
            time: Some(self.start_time.elapsed().as_secs_f64()),
            predicted_dt: 1.0 / 60.0,
            system_theme: Some(if theme.is_dark { Theme::Dark } else { Theme::Light }),
            ..Default::default()
        };
        raw_input.viewports.insert(
            ViewportId::ROOT,
            ViewportInfo {
                native_pixels_per_point: Some(ppp),
                ..Default::default()
            },
        );

        let full_output = self.ctx.run_ui(raw_input, |ui| {
            let painter = ui.painter();
            let axis_font = FontId::proportional(11.5);
            let now_font = FontId::proportional(12.0);

            // Y-axis ticks (top -> bottom: 100%, 75%, 50%, 25%, 0)
            for i in 0..=4 {
                let y = plot.top + plot.height * (i as f32 / 4.0);
                let label = if i == 4 {
                    zero_label.to_string()
                } else {
                    let val = nice_max * (4 - i) as f64 / 4.0;
                    format_quarter_y_label(val, unit_suffix)
                };
                painter.text(
                    Pos2::new(plot.left - 10.0, y),
                    Align2::RIGHT_CENTER,
                    label,
                    axis_font.clone(),
                    text_col,
                );
            }

            // X-axis labels with generous vertical spacing and accent-highlighted unclipped "Now"
            let x_label_y = base_y + 12.0;
            for (i, lbl) in x_ticks.iter().enumerate() {
                let frac = i as f32 / (x_ticks.len() - 1) as f32;
                let x = plot.left + plot.width * frac;
                let is_now = i + 1 == x_ticks.len();
                let align = if i == 0 {
                    Align2::LEFT_TOP
                } else if is_now {
                    Align2::RIGHT_TOP
                } else {
                    Align2::CENTER_TOP
                };
                painter.text(
                    Pos2::new(x, x_label_y),
                    align,
                    lbl.as_str(),
                    if is_now {
                        now_font.clone()
                    } else {
                        axis_font.clone()
                    },
                    if is_now { now_col } else { text_col },
                );
            }

            // Sleek floating glass hover tooltip card matching image_cddc64.jpg
            if let Some(idx) = hovered_idx {
                let dl_str = format_speed(dl_series[idx], unit_mode, 1, false).compact();
                let ul_str = format_speed(ul_series[idx], unit_mode, 1, false).compact();

                let label_font = FontId::proportional(11.5);
                let val_font = FontId::proportional(12.0);
                let dl_lbl_w = painter
                    .layout_no_wrap(s.download.to_string(), label_font.clone(), tooltip_label_col)
                    .size()
                    .x;
                let ul_lbl_w = painter
                    .layout_no_wrap(s.upload.to_string(), label_font.clone(), tooltip_label_col)
                    .size()
                    .x;
                let dl_val_w = painter
                    .layout_no_wrap(dl_str.clone(), val_font.clone(), tooltip_val_col)
                    .size()
                    .x;
                let ul_val_w = painter
                    .layout_no_wrap(ul_str.clone(), val_font.clone(), tooltip_val_col)
                    .size()
                    .x;

                let card_w = (26.0 + dl_lbl_w.max(ul_lbl_w) + 16.0 + dl_val_w.max(ul_val_w) + 12.0)
                    .max(172.0);
                let card_h = 56.0f32;
                let hx_log = dl_pts_log[idx].0;
                let top_curve_y = dl_pts_log[idx].1.min(ul_pts_log[idx].1);

                let card_x = if hx_log + 14.0 + card_w <= plot.right() {
                    hx_log + 14.0
                } else {
                    (hx_log - 14.0 - card_w).max(plot.left + 6.0)
                };
                let card_y = (top_curve_y - card_h * 0.5)
                    .clamp(plot.top + 4.0, (base_y - card_h - 6.0).max(plot.top + 4.0));

                let rect = Rect::from_min_size(Pos2::new(card_x, card_y), egui::vec2(card_w, card_h));
                painter.rect(
                    rect,
                    CornerRadius::same(9),
                    tooltip_bg,
                    EguiStroke::new(1.0, tooltip_border),
                    egui::StrokeKind::Inside,
                );

                // Row 1: ● Download   48.7 KB/s
                let row1_y = card_y + 18.0;
                painter.circle_filled(Pos2::new(card_x + 15.0, row1_y), 4.2, dl_c32);
                painter.text(
                    Pos2::new(card_x + 26.0, row1_y),
                    Align2::LEFT_CENTER,
                    s.download,
                    label_font.clone(),
                    tooltip_label_col,
                );
                painter.text(
                    Pos2::new(card_x + card_w - 12.0, row1_y),
                    Align2::RIGHT_CENTER,
                    dl_str,
                    val_font.clone(),
                    tooltip_val_col,
                );

                // Row 2: ● Upload     12.3 KB/s
                let row2_y = card_y + 39.0;
                painter.circle_filled(Pos2::new(card_x + 15.0, row2_y), 4.2, ul_c32);
                painter.text(
                    Pos2::new(card_x + 26.0, row2_y),
                    Align2::LEFT_CENTER,
                    s.upload,
                    label_font,
                    tooltip_label_col,
                );
                painter.text(
                    Pos2::new(card_x + card_w - 12.0, row2_y),
                    Align2::RIGHT_CENTER,
                    ul_str,
                    val_font,
                    tooltip_val_col,
                );
            }
        });

        self.apply_texture_deltas(&full_output.textures_delta);
        let primitives = self.ctx.tessellate(full_output.shapes, ppp);

        for clipped in primitives {
            if let Primitive::Mesh(mesh) = clipped.primitive {
                self.rasterize_mesh(
                    &mesh,
                    clipped.clip_rect,
                    ppp,
                    &mut fb,
                    phys_w,
                    phys_h,
                );
            }
        }

        for id in &full_output.textures_delta.free {
            self.textures.remove(id);
        }

        let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(phys_w as u32, phys_h as u32);
        let dst = buf.make_mut_bytes();
        for (idx, &[pr, pg, pb, pa]) in fb.iter().enumerate() {
            let out = &mut dst[idx * 4..idx * 4 + 4];
            if pa == 0 {
                out.copy_from_slice(&[0, 0, 0, 0]);
            } else if pa == 255 {
                out.copy_from_slice(&[pr, pg, pb, 255]);
            } else {
                let af = pa as f32 / 255.0;
                out[0] = ((pr as f32 / af).min(255.0)) as u8;
                out[1] = ((pg as f32 / af).min(255.0)) as u8;
                out[2] = ((pb as f32 / af).min(255.0)) as u8;
                out[3] = pa;
            }
        }
        buf
    }

    fn apply_texture_deltas(&mut self, delta: &egui::TexturesDelta) {
        for (id, deltas) in &delta.set {
            for img_delta in deltas {
                let ImageData::Color(ref color_img) = img_delta.image;
                let w = color_img.width();
                let h = color_img.height();

                if let Some([px, py]) = img_delta.pos {
                    if let Some(existing) = self.textures.get_mut(id) {
                        for row in 0..h {
                            let dy = py + row;
                            if dy >= existing.height {
                                break;
                            }
                            for col in 0..w {
                                let dx = px + col;
                                if dx >= existing.width {
                                    break;
                                }
                                let c = color_img.pixels[row * w + col];
                                existing.pixels[dy * existing.width + dx] = c.to_array();
                            }
                        }
                    }
                } else {
                    let pixels = color_img.pixels.iter().map(|c| c.to_array()).collect();
                    self.textures.insert(
                        *id,
                        RgbaTexture {
                            width: w,
                            height: h,
                            pixels,
                        },
                    );
                }
            }
        }
    }

    fn rasterize_mesh(
        &self,
        mesh: &egui::Mesh,
        clip_rect: Rect,
        ppp: f32,
        fb: &mut [[u8; 4]],
        fb_w: usize,
        fb_h: usize,
    ) {
        let Some(tex) = self.textures.get(&mesh.texture_id) else {
            return;
        };
        if tex.width == 0 || tex.height == 0 {
            return;
        }

        let clip_x0 = (clip_rect.min.x * ppp).floor().max(0.0) as i32;
        let clip_y0 = (clip_rect.min.y * ppp).floor().max(0.0) as i32;
        let clip_x1 = (clip_rect.max.x * ppp).ceil().min(fb_w as f32) as i32;
        let clip_y1 = (clip_rect.max.y * ppp).ceil().min(fb_h as f32) as i32;
        if clip_x0 >= clip_x1 || clip_y0 >= clip_y1 {
            return;
        }

        for tri in mesh.indices.chunks_exact(3) {
            let v0 = mesh.vertices[tri[0] as usize];
            let v1 = mesh.vertices[tri[1] as usize];
            let v2 = mesh.vertices[tri[2] as usize];

            let x0 = v0.pos.x * ppp;
            let y0 = v0.pos.y * ppp;
            let x1 = v1.pos.x * ppp;
            let y1 = v1.pos.y * ppp;
            let x2 = v2.pos.x * ppp;
            let y2 = v2.pos.y * ppp;

            let area = (x1 - x0) * (y2 - y0) - (x2 - x0) * (y1 - y0);
            if area.abs() < 1e-4 {
                continue;
            }
            let inv_area = 1.0 / area;

            let min_x = (x0.min(x1).min(x2).floor() as i32).max(clip_x0);
            let max_x = (x0.max(x1).max(x2).ceil() as i32).min(clip_x1 - 1);
            let min_y = (y0.min(y1).min(y2).floor() as i32).max(clip_y0);
            let max_y = (y0.max(y1).max(y2).ceil() as i32).min(clip_y1 - 1);
            if min_x > max_x || min_y > max_y {
                continue;
            }

            let c0 = v0.color.to_array();
            let c1 = v1.color.to_array();
            let c2 = v2.color.to_array();
            let same_color = c0 == c1 && c1 == c2;

            for py in min_y..=max_y {
                let fy = py as f32 + 0.5;
                let row_off = py as usize * fb_w;
                for px in min_x..=max_x {
                    let fx = px as f32 + 0.5;

                    let w0 = ((x1 - fx) * (y2 - fy) - (y1 - fy) * (x2 - fx)) * inv_area;
                    let w1 = ((x2 - fx) * (y0 - fy) - (y2 - fy) * (x0 - fx)) * inv_area;
                    let w2 = 1.0 - w0 - w1;
                    if w0 < -1e-4 || w1 < -1e-4 || w2 < -1e-4 {
                        continue;
                    }

                    let (vr, vg, vb, va) = if same_color {
                        (c0[0] as f32, c0[1] as f32, c0[2] as f32, c0[3] as f32)
                    } else {
                        (
                            (w0 * c0[0] as f32 + w1 * c1[0] as f32 + w2 * c2[0] as f32)
                                .clamp(0.0, 255.0),
                            (w0 * c0[1] as f32 + w1 * c1[1] as f32 + w2 * c2[1] as f32)
                                .clamp(0.0, 255.0),
                            (w0 * c0[2] as f32 + w1 * c1[2] as f32 + w2 * c2[2] as f32)
                                .clamp(0.0, 255.0),
                            (w0 * c0[3] as f32 + w1 * c1[3] as f32 + w2 * c2[3] as f32)
                                .clamp(0.0, 255.0),
                        )
                    };

                    let u = (w0 * v0.uv.x + w1 * v1.uv.x + w2 * v2.uv.x).clamp(0.0, 1.0);
                    let v = (w0 * v0.uv.y + w1 * v1.uv.y + w2 * v2.uv.y).clamp(0.0, 1.0);
                    let [tr, tg, tb, ta] = sample_bilinear(tex, u, v);

                    let sr = (vr * tr) / (255.0 * 255.0);
                    let sg = (vg * tg) / (255.0 * 255.0);
                    let sb = (vb * tb) / (255.0 * 255.0);
                    let sa = (va * ta) / (255.0 * 255.0);

                    if sa <= 0.001 {
                        continue;
                    }

                    let dst = &mut fb[row_off + px as usize];
                    let inv_sa = 1.0 - sa;
                    let dr = dst[0] as f32 / 255.0;
                    let dg = dst[1] as f32 / 255.0;
                    let db = dst[2] as f32 / 255.0;
                    let da = dst[3] as f32 / 255.0;

                    dst[0] = ((sr + dr * inv_sa) * 255.0).round().clamp(0.0, 255.0) as u8;
                    dst[1] = ((sg + dg * inv_sa) * 255.0).round().clamp(0.0, 255.0) as u8;
                    dst[2] = ((sb + db * inv_sa) * 255.0).round().clamp(0.0, 255.0) as u8;
                    dst[3] = ((sa + da * inv_sa) * 255.0).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
}

fn draw_glowing_area_curve(
    pixmap: &mut Pixmap,
    pts: &[(f32, f32)],
    top_y: f32,
    base_y: f32,
    color: RgbaColor,
    fill_top_alpha: u8,
    ppp: f32,
) {
    if pts.len() < 2 {
        return;
    }
    let smooth = catmull_rom_2d(pts, 5, top_y, base_y);
    let mut stroke_pb = PathBuilder::new();
    let mut fill_pb = PathBuilder::new();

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
    if let Some(&(last_x, _)) = smooth.last() {
        fill_pb.line_to(last_x, base_y);
    }
    fill_pb.close();

    if let Some(fp) = fill_pb.finish() {
        let stops = vec![
            GradientStop::new(0.0, Color::from_rgba8(color.r, color.g, color.b, fill_top_alpha)),
            GradientStop::new(
                0.68,
                Color::from_rgba8(color.r, color.g, color.b, (fill_top_alpha as f32 * 0.28) as u8),
            ),
            GradientStop::new(1.0, Color::from_rgba8(color.r, color.g, color.b, 0)),
        ];
        if let Some(shader) = LinearGradient::new(
            Point::from_xy(0.0, top_y),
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
        // Outer luminous glow pass
        let mut outer = Paint::default();
        outer.set_color(Color::from_rgba8(color.r, color.g, color.b, 42));
        outer.anti_alias = true;
        pixmap.stroke_path(
            &sp,
            &outer,
            &Stroke {
                width: 6.4 * ppp,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Default::default()
            },
            Transform::identity(),
            None,
        );

        // Mid bloom pass
        let mut mid = Paint::default();
        mid.set_color(Color::from_rgba8(color.r, color.g, color.b, 108));
        mid.anti_alias = true;
        pixmap.stroke_path(
            &sp,
            &mid,
            &Stroke {
                width: 3.4 * ppp,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Default::default()
            },
            Transform::identity(),
            None,
        );

        // Crisp glowing core line
        let mut core = Paint::default();
        core.set_color(Color::from_rgba8(color.r, color.g, color.b, 255));
        core.anti_alias = true;
        pixmap.stroke_path(
            &sp,
            &core,
            &Stroke {
                width: 2.0 * ppp,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Default::default()
            },
            Transform::identity(),
            None,
        );
    }
}

fn draw_glowing_dot(pixmap: &mut Pixmap, cx: f32, cy: f32, color: RgbaColor, ppp: f32) {
    for (radius, col) in [
        (8.8 * ppp, Color::from_rgba8(color.r, color.g, color.b, 62)),
        (5.2 * ppp, Color::from_rgba8(color.r, color.g, color.b, 235)),
        (2.4 * ppp, Color::from_rgba8(255, 255, 255, 255)),
    ] {
        if let Some(circle) = PathBuilder::from_circle(cx, cy, radius) {
            let mut p = Paint::default();
            p.set_color(col);
            p.anti_alias = true;
            pixmap.fill_path(&circle, &p, FillRule::Winding, Transform::identity(), None);
        }
    }
}

/// Extracts the last `window_secs` samples from a rolling buffer and downsamples into `out_points`
/// using peak-preserving buckets so transient bursts stay clearly visible at 5m / 1h ranges.
pub fn sample_range_series(hist: &VecDeque<f64>, window_secs: usize, out_points: usize) -> Vec<f64> {
    let out_points = out_points.max(2);
    let win = window_secs.max(out_points);
    let len = hist.len();

    let mut window_vals = vec![0.0f64; win];
    if len >= win {
        let start = len - win;
        for (i, v) in hist.iter().skip(start).take(win).enumerate() {
            window_vals[i] = v.max(0.0);
        }
    } else {
        let pad = win - len;
        for (i, &v) in hist.iter().enumerate() {
            window_vals[pad + i] = v.max(0.0);
        }
    }

    if win == out_points {
        return window_vals;
    }

    let step = win as f64 / out_points as f64;
    let mut result = Vec::with_capacity(out_points);
    for i in 0..out_points {
        let s = (i as f64 * step).floor() as usize;
        let e = (((i + 1) as f64 * step).ceil() as usize).min(win).max(s + 1);
        let peak = window_vals[s..e]
            .iter()
            .copied()
            .fold(0.0f64, f64::max);
        result.push(peak);
    }
    result
}

fn sample_bilinear(tex: &RgbaTexture, u: f32, v: f32) -> [f32; 4] {
    let fx = u * (tex.width as f32 - 1.0);
    let fy = v * (tex.height as f32 - 1.0);
    let x0 = (fx.floor() as usize).min(tex.width - 1);
    let y0 = (fy.floor() as usize).min(tex.height - 1);
    let x1 = (x0 + 1).min(tex.width - 1);
    let y1 = (y0 + 1).min(tex.height - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;

    let p00 = tex.pixels[y0 * tex.width + x0];
    let p10 = tex.pixels[y0 * tex.width + x1];
    let p01 = tex.pixels[y1 * tex.width + x0];
    let p11 = tex.pixels[y1 * tex.width + x1];

    let mut out = [0.0f32; 4];
    for c in 0..4 {
        let top = p00[c] as f32 + tx * (p10[c] as f32 - p00[c] as f32);
        let bot = p01[c] as f32 + tx * (p11[c] as f32 - p01[c] as f32);
        out[c] = top + ty * (bot - top);
    }
    out
}

fn to_c32(c: RgbaColor, alpha_override: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r, c.g, c.b, alpha_override)
}

fn format_quarter_y_label(val: f64, unit_suffix: &str) -> String {
    if val >= 100.0 || (val - val.round()).abs() < 1e-3 {
        format!("{:.0} {unit_suffix}", val.round())
    } else if ((val * 10.0) - (val * 10.0).round()).abs() < 1e-2 {
        format!("{val:.1} {unit_suffix}")
    } else {
        format!("{val:.2} {unit_suffix}")
    }
}

pub fn pick_speed_scale(max_bps: f64, mode: UnitMode) -> (f64, &'static str, f64) {
    let (div, unit, floor_ceil) = match mode {
        UnitMode::AutoBits => {
            let bits = max_bps * 8.0;
            if bits >= 1_000_000_000.0 {
                (125_000_000.0, "Gbps", 1.0)
            } else if bits < 1_000_000.0 && bits > 1_000.0 {
                (125.0, "Kbps", 200.0)
            } else {
                (125_000.0, "Mbps", 1.0)
            }
        }
        UnitMode::AutoBytes => {
            if max_bps >= 1024.0 * 1024.0 {
                (1024.0 * 1024.0, "MB/s", 1.0)
            } else {
                (1024.0, "KB/s", 200.0)
            }
        }
        UnitMode::FixedKbps => (125.0, "Kbps", 200.0),
        UnitMode::FixedMbps => (125_000.0, "Mbps", 1.0),
        UnitMode::FixedKBps => (1024.0, "KB/s", 200.0),
        UnitMode::FixedMBps => (1024.0 * 1024.0, "MB/s", 1.0),
    };

    let raw_scaled = (max_bps / div).max(0.0);
    let target = (raw_scaled * 1.15).max(floor_ceil * 0.9);
    const NICE_CEILS: &[f64] = &[
        0.4, 1.0, 2.0, 4.0, 8.0, 10.0, 20.0, 40.0, 50.0, 100.0, 200.0, 400.0, 500.0, 1000.0,
        2000.0, 4000.0, 5000.0, 10000.0,
    ];
    let nice_max = NICE_CEILS
        .iter()
        .copied()
        .find(|&s| s >= target)
        .unwrap_or_else(|| (target / 1000.0).ceil() * 1000.0);
    (div, unit, nice_max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_graph_ranges_and_ticks_include_now() {
        let ticks_60 = LiveGraphRange::Last60s.x_tick_labels();
        assert_eq!(ticks_60, ["-60s", "-45s", "-30s", "-15s", "Now"]);

        let ticks_3m = LiveGraphRange::Last3Min.x_tick_labels();
        assert_eq!(ticks_3m, ["-3m", "-2m15s", "-1m30s", "-45s", "Now"]);

        let custom = LiveGraphRange::from_idx(4, 20);
        assert_eq!(custom.window_secs(), 1200);
        assert_eq!(custom.x_tick_labels(), ["-20m", "-15m", "-10m", "-5m", "Now"]);
    }

    #[test]
    fn pick_speed_scale_uses_clean_quarter_intervals() {
        let (_div, unit, max) = pick_speed_scale(700_000.0, UnitMode::FixedMBps);
        assert_eq!(unit, "MB/s");
        assert!((max - 1.0).abs() < 1e-6);
        assert_eq!(format_quarter_y_label(max * 0.25, unit), "0.25 MB/s");
        assert_eq!(format_quarter_y_label(max * 0.50, unit), "0.5 MB/s");
        assert_eq!(format_quarter_y_label(max * 0.75, unit), "0.75 MB/s");
        assert_eq!(format_quarter_y_label(max * 1.00, unit), "1 MB/s");

        let (_div2, unit2, max2) = pick_speed_scale(150_000.0, UnitMode::FixedKBps);
        assert_eq!(unit2, "KB/s");
        assert!((max2 - 200.0).abs() < 1e-6);
        assert_eq!(format_quarter_y_label(max2 * 0.25, unit2), "50 KB/s");
        assert_eq!(format_quarter_y_label(max2 * 0.50, unit2), "100 KB/s");
        assert_eq!(format_quarter_y_label(max2 * 0.75, unit2), "150 KB/s");
    }
}
