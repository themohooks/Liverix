//! Pictures for Telegram messages: the card constructor's layers (text with
//! variables, pictures, rectangles, the frame on air) drawn on a canvas.

use std::collections::HashMap;

use tiny_skia::{FillRule, FilterQuality, Paint, Pixmap, PixmapPaint, Transform};

use lvx_core::config::{CardAlign, CardLayerKind, TelegramCard};
use lvx_core::graphics::{TextStyle, render_template};

use crate::color::parse_color;
use crate::fonts::FontStore;
use crate::images::ImageCache;
use crate::layout::rounded_rect;
use crate::text::render_text;

/// The frame on air, decoded (straight RGBA).
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Frame {
    /// From an encoded picture (the JPEG of the preview).
    pub fn decode(data: &[u8]) -> Option<Frame> {
        let img = image::load_from_memory(data).ok()?.to_rgba8();
        Some(Frame { width: img.width(), height: img.height(), rgba: img.into_raw() })
    }

    fn pixmap(&self) -> Option<Pixmap> {
        let mut pm = Pixmap::new(self.width, self.height)?;
        for (dst, src) in pm.pixels_mut().iter_mut().zip(self.rgba.as_chunks::<4>().0) {
            *dst = tiny_skia::ColorU8::from_rgba(src[0], src[1], src[2], src[3]).premultiply();
        }
        Some(pm)
    }
}

pub fn render_card(
    card: &TelegramCard,
    vars: &HashMap<String, String>,
    frame: Option<&Frame>,
    fonts: &mut FontStore,
    images: &mut ImageCache,
) -> Option<Pixmap> {
    let (w, h) = (card.width.clamp(16, 4096), card.height.clamp(16, 4096));
    let mut pm = Pixmap::new(w, h)?;
    pm.fill(parse_color(&card.background));
    let mut paint = Paint { anti_alias: true, ..Default::default() };
    for l in card.layers.iter().filter(|l| !l.hidden && l.opacity > 0.0) {
        let alpha = l.opacity.clamp(0.0, 1.0);
        let lw = if l.w > 0.0 { l.w } else { w as f32 - l.x };
        let lh = if l.h > 0.0 { l.h } else { h as f32 - l.y };
        match l.kind {
            CardLayerKind::Rect => {
                let mut c = parse_color(&l.color);
                c.apply_opacity(alpha);
                paint.set_color(c);
                if let Some(p) = rounded_rect(l.x, l.y, lw, lh, l.radius) {
                    pm.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), None);
                }
            }
            CardLayerKind::Frame => {
                if let Some(src) = frame.and_then(Frame::pixmap) {
                    draw_cover(&mut pm, &src, l.x, l.y, lw, lh, alpha);
                }
            }
            CardLayerKind::Image => {
                if let Some(src) = images.original(&l.path) {
                    let (sw, sh) = (src.width() as f32, src.height() as f32);
                    // natural size when no box is given, else fitted inside
                    let (dw, dh) = if l.w <= 0.0 && l.h <= 0.0 {
                        (sw, sh)
                    } else {
                        let k = (lw / sw).min(lh / sh);
                        (sw * k, sh * k)
                    };
                    let t = Transform::from_row(dw / sw, 0.0, 0.0, dh / sh, l.x, l.y);
                    let paint = PixmapPaint { quality: FilterQuality::Bicubic, opacity: alpha, ..Default::default() };
                    pm.draw_pixmap(0, 0, src.as_ref().as_ref(), &paint, t, None);
                }
            }
            CardLayerKind::Text => {
                let text = render_template(&l.text, vars);
                if text.trim().is_empty() {
                    continue;
                }
                let style = TextStyle {
                    font: l.font.clone(),
                    bold: l.bold,
                    size: l.size.clamp(4.0, 400.0),
                    color: l.color.clone(),
                    padding: 0.0,
                    shadow_color: None,
                    ..Default::default()
                };
                let Some(font) = fonts.get_styled(l.font.as_deref(), l.bold, false) else { continue };
                // each line under the previous one
                let mut y = l.y;
                for line in text.lines() {
                    let Some(t) = render_text(&font, &style, line) else {
                        y += style.size * 1.2;
                        continue;
                    };
                    let tw = t.width() as f32;
                    let x = text_x(l.align, l.x, l.w, tw);
                    let paint = PixmapPaint { opacity: alpha, ..Default::default() };
                    pm.draw_pixmap(x.round() as i32, y.round() as i32, t.as_ref(), &paint, Transform::identity(), None);
                    y += t.height() as f32;
                }
            }
        }
    }
    Some(pm)
}

/// Fill the box with the picture, cropping what sticks out.
fn draw_cover(dst: &mut Pixmap, src: &Pixmap, x: f32, y: f32, w: f32, h: f32, alpha: f32) {
    let (sw, sh) = (src.width() as f32, src.height() as f32);
    let k = (w / sw).max(h / sh);
    let (dw, dh) = (sw * k, sh * k);
    let t = Transform::from_row(k, 0.0, 0.0, k, x + (w - dw) / 2.0, y + (h - dh) / 2.0);
    let Some(clip) = tiny_skia::Rect::from_xywh(x, y, w, h) else { return };
    let mut mask = tiny_skia::Mask::new(dst.width(), dst.height()).expect("canvas size");
    mask.fill_path(&tiny_skia::PathBuilder::from_rect(clip), FillRule::Winding, false, Transform::identity());
    let paint = PixmapPaint { quality: FilterQuality::Bilinear, opacity: alpha, ..Default::default() };
    dst.draw_pixmap(0, 0, src.as_ref(), &paint, t, Some(&mask));
}

/// Left edge of a text line `tw` wide: inside the layer's box when it has
/// a width, else around `x` (left, centre or right edge at `x`).
pub fn text_x(align: CardAlign, x: f32, w: f32, tw: f32) -> f32 {
    match (align, w > 0.0) {
        (CardAlign::Left, _) => x,
        (CardAlign::Center, true) => x + (w - tw) / 2.0,
        (CardAlign::Right, true) => x + w - tw,
        (CardAlign::Center, false) => x - tw / 2.0,
        (CardAlign::Right, false) => x - tw,
    }
}

/// PNG of the card for sending.
pub fn encode_png(pm: &Pixmap) -> Option<Vec<u8>> {
    pm.encode_png().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_the_default_card_with_a_frame() {
        let dir = std::env::temp_dir();
        let mut fonts = FontStore::new(&dir);
        let mut images = ImageCache::new(&dir);
        let frame = Frame { width: 4, height: 2, rgba: [255u8, 0, 0, 255].repeat(8) };
        let vars = HashMap::from([("title".to_string(), "Новости".to_string())]);
        let card = TelegramCard::default();
        let pm = render_card(&card, &vars, Some(&frame), &mut fonts, &mut images).unwrap();
        assert_eq!((pm.width(), pm.height()), (1280, 720));
        // the frame covers the top of the card
        let p = pm.pixel(640, 100).unwrap();
        assert!(p.red() > 200 && p.green() < 30);
        assert!(encode_png(&pm).is_some_and(|b| b.starts_with(b"\x89PNG")));
    }
}
