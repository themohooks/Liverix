//! The stats element: a panel of live broadcast figures with graphs of
//! their recent history, for engineers watching the output.

use tiny_skia::{FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, PixmapPaint, Stroke, Transform};

use lvx_core::graphics::{LiveStats, StatField, TextStyle};

use crate::color::parse_color;
use crate::fonts::FontStore;
use crate::layout::rounded_rect;
use crate::text::render_text;

pub struct StatsLook<'a> {
    pub w: f32,
    pub h: f32,
    pub fields: &'a [StatField],
    pub graphs: &'a [StatField],
    pub style: &'a TextStyle,
    pub background: &'a str,
    pub accent: &'a str,
    pub radius: f32,
    /// Seconds of history in a graph.
    pub window_s: u32,
}

/// What changes the picture: the shown values and the drawn history.
pub fn stats_key(look: &StatsLook, stats: &LiveStats) -> String {
    let mut k = String::new();
    for f in look.fields {
        k.push_str(&stats.value(*f));
        k.push('|');
    }
    if !look.graphs.is_empty() {
        k.push_str(&stats.samples.len().to_string());
        k.push('|');
        for f in look.graphs {
            k.push_str(&stats.value(*f));
            k.push('|');
        }
    }
    k
}

pub fn render_stats(look: &StatsLook, stats: &LiveStats, fonts: &mut FontStore) -> Option<Pixmap> {
    let (w, h) = (look.w.max(8.0), look.h.max(8.0));
    let mut pm = Pixmap::new(w.ceil() as u32, h.ceil() as u32)?;
    let mut paint = Paint { anti_alias: true, ..Default::default() };
    paint.set_color(parse_color(look.background));
    if let Some(p) = rounded_rect(0.0, 0.0, w, h, look.radius) {
        pm.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), None);
    }

    let size = look.style.size.clamp(6.0, 200.0);
    let pad = (size * 0.6).max(4.0);
    let value_style = TextStyle { background: None, padding: 0.0, uppercase: false, ..look.style.clone() };
    let label_style = TextStyle { size: size * 0.7, color: look.accent.to_string(), bold: true, ..value_style.clone() };
    let font = fonts.get_styled(look.style.font.as_deref(), look.style.bold, look.style.italic);
    let label_font = fonts.get_styled(look.style.font.as_deref(), true, false).or_else(|| font.clone());

    // figures: label on the left, value on the right; two columns when wide
    let row_h = size * 1.35;
    let cols = if w >= size * 22.0 && look.fields.len() > 3 { 2 } else { 1 };
    let col_w = (w - pad * (cols as f32 + 1.0)) / cols as f32;
    let rows = look.fields.len().div_ceil(cols);
    for (i, f) in look.fields.iter().enumerate() {
        let (col, row) = (i % cols, i / cols);
        let x = pad + col as f32 * (col_w + pad);
        let y = pad + row as f32 * row_h;
        if let Some(lf) = &label_font
            && let Some(t) = render_text(lf, &label_style, f.label())
        {
            draw(&mut pm, &t, x, y + (row_h - t.height() as f32) / 2.0);
        }
        if let Some(vf) = &font
            && let Some(t) = render_text(vf, &value_style, &stats.value(*f))
        {
            draw(&mut pm, &t, x + col_w - t.width() as f32, y + (row_h - t.height() as f32) / 2.0);
        }
    }

    // graphs share the rest of the height
    let graphs: Vec<StatField> = look.graphs.iter().copied().filter(|g| g.graphable()).collect();
    if graphs.is_empty() {
        return Some(pm);
    }
    let top = pad + rows as f32 * row_h + if rows > 0 { pad * 0.5 } else { 0.0 };
    let avail = h - top - pad;
    let gap = pad * 0.5;
    let gh = (avail - gap * (graphs.len() as f32 - 1.0)) / graphs.len() as f32;
    if gh < size {
        return Some(pm);
    }
    let accent = parse_color(look.accent);
    for (i, g) in graphs.iter().enumerate() {
        let y = top + i as f32 * (gh + gap);
        let gw = w - pad * 2.0;
        // frame
        let mut frame = accent;
        frame.apply_opacity(0.12);
        paint.set_color(frame);
        if let Some(p) = rounded_rect(pad, y, gw, gh, (look.radius * 0.5).min(gh / 4.0)) {
            pm.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), None);
        }
        let series = stats.series(*g, look.window_s.max(10) as usize);
        if series.len() >= 2 {
            let (mut lo, mut hi) = series.iter().fold((f32::MAX, f32::MIN), |(a, b), v| (a.min(*v), b.max(*v)));
            if *g == StatField::Fps || *g == StatField::Cpu {
                lo = lo.min(0.0);
            }
            if hi - lo < 1e-3 {
                hi = lo + 1.0;
            }
            let inner_top = y + size * 0.9;
            let inner_h = (gh - size * 0.9 - 2.0).max(2.0);
            let n = look.window_s.max(10) as f32;
            let step = gw / (n - 1.0);
            let x0 = pad + gw - step * (series.len() as f32 - 1.0);
            let pt = |j: usize, v: f32| (x0 + j as f32 * step, inner_top + inner_h * (1.0 - (v - lo) / (hi - lo)));
            let mut line = PathBuilder::new();
            let mut area = PathBuilder::new();
            let (fx, _) = pt(0, series[0]);
            area.move_to(fx, y + gh);
            for (j, v) in series.iter().enumerate() {
                let (px, py) = pt(j, *v);
                if j == 0 {
                    line.move_to(px, py);
                } else {
                    line.line_to(px, py);
                }
                area.line_to(px, py);
            }
            area.line_to(pad + gw, y + gh);
            area.close();
            if let Some(p) = area.finish() {
                let mut fill = accent;
                fill.apply_opacity(0.25);
                paint.set_color(fill);
                pm.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), None);
            }
            if let Some(p) = line.finish() {
                paint.set_color(accent);
                let stroke =
                    Stroke { width: (size / 10.0).max(1.5), line_cap: LineCap::Round, line_join: LineJoin::Round, ..Default::default() };
                pm.stroke_path(&p, &paint, &stroke, Transform::identity(), None);
            }
        }
        // caption over the graph
        let cap_style = TextStyle { size: size * 0.6, ..label_style.clone() };
        if let Some(lf) = &label_font
            && let Some(t) = render_text(lf, &cap_style, &format!("{}  {}", g.label(), stats.value(*g)))
        {
            draw(&mut pm, &t, pad * 1.5, y + 2.0);
        }
    }
    Some(pm)
}

fn draw(dst: &mut Pixmap, src: &Pixmap, x: f32, y: f32) {
    dst.draw_pixmap(x.round() as i32, y.round() as i32, src.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_the_panel_without_fonts() {
        let mut fonts = FontStore::new(std::path::Path::new("."));
        let look = StatsLook {
            w: 400.0,
            h: 300.0,
            fields: &[StatField::Fps, StatField::Bitrate],
            graphs: &[StatField::Bitrate, StatField::Resolution],
            style: &TextStyle::default(),
            background: "#000000B0",
            accent: "#4FC3F7",
            radius: 8.0,
            window_s: 60,
        };
        let s = LiveStats::demo();
        let pm = render_stats(&look, &s, &mut fonts).unwrap();
        assert_eq!((pm.width(), pm.height()), (400, 300));
        // the graph area is painted in the accent colour somewhere low in the panel
        let lit = (200..290).any(|y| pm.pixel(390 - 10, y).is_some_and(|p| p.blue() > p.red()));
        assert!(lit);
        assert_ne!(stats_key(&look, &s), stats_key(&look, &LiveStats::default()));
    }
}

/// Sample pictures of the stats element and a Telegram card for review:
/// `LVX_PREVIEW_DIR=… cargo test -p lvx-gfx write_previews -- --ignored`.
#[cfg(test)]
mod previews {
    use super::*;
    use std::collections::HashMap;

    #[test]
    #[ignore]
    fn write_previews() {
        let Ok(dir) = std::env::var("LVX_PREVIEW_DIR") else { return };
        let dir = std::path::PathBuf::from(dir);
        let mut fonts = FontStore::new(&dir);
        let stats = LiveStats::demo();
        // a picture standing in for the broadcast
        let mut frame = Pixmap::new(1280, 720).unwrap();
        let grad = tiny_skia::LinearGradient::new(
            tiny_skia::Point::from_xy(0.0, 0.0),
            tiny_skia::Point::from_xy(1280.0, 720.0),
            vec![
                tiny_skia::GradientStop::new(0.0, tiny_skia::Color::from_rgba8(30, 60, 110, 255)),
                tiny_skia::GradientStop::new(1.0, tiny_skia::Color::from_rgba8(120, 40, 70, 255)),
            ],
            tiny_skia::SpreadMode::Pad,
            Transform::identity(),
        )
        .unwrap();
        let paint = Paint { shader: grad, ..Default::default() };
        frame.fill_rect(tiny_skia::Rect::from_xywh(0.0, 0.0, 1280.0, 720.0).unwrap(), &paint, Transform::identity(), None);
        let style = lvx_core::graphics::stats_style();
        let all = [
            StatField::Fps,
            StatField::Bitrate,
            StatField::Speed,
            StatField::Dropped,
            StatField::Loudness,
            StatField::Cpu,
            StatField::Resolution,
            StatField::Uptime,
        ];
        let look = StatsLook {
            w: 520.0,
            h: 420.0,
            fields: &all,
            graphs: &[StatField::Bitrate, StatField::Fps, StatField::Cpu],
            style: &style,
            background: &lvx_core::graphics::stats_background(),
            accent: &lvx_core::graphics::stats_accent(),
            radius: 10.0,
            window_s: 120,
        };
        let panel = render_stats(&look, &stats, &mut fonts).unwrap();
        frame.draw_pixmap(40, 40, panel.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
        frame.save_png(dir.join("stats-element.png")).unwrap();

        let mut images = crate::images::ImageCache::new(&dir);
        let f = crate::card::Frame { width: 1280, height: 720, rgba: frame.data().to_vec() };
        let vars = HashMap::from([
            ("title".to_string(), "Вечерние новости".to_string()),
            ("channel".to_string(), "Liverix TV".to_string()),
            ("time".to_string(), "19:00".to_string()),
        ]);
        let card = crate::card::render_card(&lvx_core::config::TelegramCard::default(), &vars, Some(&f), &mut fonts, &mut images).unwrap();
        card.save_png(dir.join("telegram-card.png")).unwrap();
    }
}
