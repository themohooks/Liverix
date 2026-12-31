//! Frame assembly: draws active elements by layer onto a transparent canvas.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::Arc;

use tiny_skia::{FilterQuality, IntRect, Pixmap, PixmapPaint, Transform};

use lvx_core::graphics::{ActiveGraphic, AnimKind, Element, ElementKind, GraphicsConfig, ProgramClock, render_template};
use lvx_core::{Ms, WallTime};

use crate::anim;
use crate::elements::SpriteFactory;
use crate::fonts::FontStore;
use crate::images::ImageCache;
use crate::layout::{Bx, place};
use crate::plate::PlatePhase;

/// Everything a frame depends on.
pub struct FrameContext<'a> {
    pub now: WallTime,
    pub active: &'a [ActiveGraphic],
    /// Template variables (`{title}`, `{next_title}`, …).
    pub vars: &'a HashMap<String, String>,
    pub item_remaining_ms: Ms,
    pub next_program_ms: Option<Ms>,
    /// The programme on air (programme countdown and progress bar); `None`
    /// — they follow the item.
    pub program: Option<&'a ProgramClock>,
    /// Live figures of the output for stats elements; `None` — sample
    /// figures (editor previews).
    pub stats: Option<&'a lvx_core::graphics::LiveStats>,
}

pub struct Compositor {
    canvas: Pixmap,
    /// As given (`set_config` compares with it).
    given: Arc<GraphicsConfig>,
    /// What is drawn: the layout of the frame format of the canvas.
    cfg: Arc<GraphicsConfig>,
    sprites: SpriteFactory,
    /// Where each plate was drawn last (its whole picture, x y w h).
    plate_boxes: HashMap<String, [f32; 4]>,
    /// The plate itself (without shadow room), x y w h in frame pixels.
    plate_frames: HashMap<String, [f32; 4]>,
    /// Whether the last frame was empty (lets callers skip work).
    empty: bool,
    /// Straight-alpha copy of the canvas handed to the encoder.
    out: Vec<u8>,
    /// Tickers on screen: element id → (scroll origin, still visible).
    /// Scrolling runs from the moment a ticker appears, not from the rule's
    /// window (that restarts with every item, and is constant for manual
    /// shows), so the text keeps moving across item changes.
    tickers: HashMap<String, (WallTime, bool)>,
    live: bool,
    /// Editor preview: tickers stand at the start of their text.
    editing: bool,
    visibility: HashMap<String, Visibility>,
}

struct Visibility {
    element: Element,
    active: ActiveGraphic,
    appeared: WallTime,
    last_seen: WallTime,
    hiding: Option<WallTime>,
}

impl Compositor {
    pub fn new(width: u32, height: u32, cfg: GraphicsConfig, root: &Path) -> Self {
        Compositor {
            canvas: Pixmap::new(width.max(1), height.max(1)).expect("canvas size"),
            cfg: Arc::new(cfg.for_frame(width.max(1), height.max(1)).into_owned()),
            given: Arc::new(cfg),
            sprites: SpriteFactory::new(FontStore::new(root), ImageCache::new(root)),
            plate_boxes: HashMap::new(),
            plate_frames: HashMap::new(),
            empty: true,
            out: vec![0; (width.max(1) * height.max(1) * 4) as usize],
            tickers: HashMap::new(),
            live: false,
            editing: false,
            visibility: HashMap::new(),
        }
    }

    /// Replace the graphics configuration, retaining sprites for placement-only edits.
    pub fn set_config(&mut self, cfg: GraphicsConfig) {
        if *self.given == cfg {
            return;
        }
        let drawn = cfg.for_frame(self.canvas.width(), self.canvas.height()).into_owned();
        // Position, layer, opacity and animation are applied when drawing,
        // not baked into sprites. Dragging must not reload images/fonts.
        self.sprites.update_elements(&self.cfg.elements, &drawn.elements);
        self.cfg = Arc::new(drawn);
        self.given = Arc::new(cfg);
    }

    /// The last rendered frame (straight-alpha RGBA).
    pub fn last_frame(&self) -> &[u8] {
        &self.out
    }

    /// Reset to a fully transparent frame and return it.
    pub fn clear(&mut self) -> &[u8] {
        self.canvas.fill(tiny_skia::Color::TRANSPARENT);
        self.out.fill(0);
        self.empty = true;
        &self.out
    }

    pub fn mix_audio(&self, out: &mut [f32]) {
        self.sprites.images.mix_audio(out);
    }

    pub fn audio_sources(&self) -> Vec<Arc<crate::web::WebSource>> {
        self.sprites.images.audio_sources()
    }

    pub fn pending_web(&self) -> bool {
        self.sprites.images.substituted() || self.sprites.images.audio_sources().iter().any(|s| s.is_pending())
    }

    /// Editor renders: web pages are not reloaded for every size of a box
    /// being resized, tickers show the start of their text.
    pub fn set_editing(&mut self, on: bool) {
        self.editing = on;
        self.sprites.images.set_editing(on);
    }

    pub fn width(&self) -> u32 {
        self.canvas.width()
    }

    pub fn height(&self) -> u32 {
        self.canvas.height()
    }

    /// Prepare browser assets for an editor snapshot. Live frames use the
    /// asynchronous path in SpriteFactory and never wait for a browser.
    pub fn prepare_web(&self, timeout: std::time::Duration) -> Result<(), String> {
        let started = std::time::Instant::now();
        let sources: Vec<_> = self
            .cfg
            .elements
            .iter()
            .filter_map(|el| {
                let ElementKind::Image { path } = &el.kind else { return None };
                if !crate::web::is_web(path) {
                    return None;
                }
                Some(self.sprites.images.web(
                    path,
                    el.placement.width.unwrap_or(640.0).clamp(1.0, 4096.0) as u32,
                    el.placement.height.unwrap_or(360.0).clamp(1.0, 4096.0) as u32,
                ))
            })
            .collect();
        for source in sources {
            source.wait(timeout.saturating_sub(started.elapsed()))?;
        }
        Ok(())
    }

    /// Decode the videos of plates for an editor snapshot (at most
    /// `timeout` in all). Live frames never wait for a video. `true`: a
    /// video is still being read (the snapshot shows what is ready).
    pub fn prepare_video(&self, timeout: std::time::Duration) -> bool {
        let started = std::time::Instant::now();
        let mut pending = false;
        for el in &self.cfg.elements {
            let ElementKind::Plate { video: Some(v), .. } = &el.kind else { continue };
            let path = self.sprites.images.resolve(&v.path);
            let Ok(info) = crate::video::probe(&path) else { continue };
            let (w, h) = crate::plate::video_size(v, &info);
            // the entrance and exit of their own are decoded at the same size
            let parts = [&v.intro, &v.outro].into_iter().filter(|p| !p.trim().is_empty()).map(|p| self.sprites.images.resolve(p));
            for p in std::iter::once(path).chain(parts) {
                let clip = crate::video::VideoClip::get(&p, w, h);
                clip.wait(timeout.saturating_sub(started.elapsed()));
                pending |= !clip.is_done();
            }
        }
        pending
    }

    /// Forget where plates were drawn (before a snapshot).
    pub fn plate_boxes_clear(&mut self) {
        self.plate_boxes.clear();
        self.plate_frames.clear();
    }

    /// The plate `id` itself as last drawn, x y w h in frame pixels.
    pub fn plate_frame(&self, id: &str) -> Option<[f32; 4]> {
        self.plate_frames.get(id).copied()
    }

    /// Lines of plate `id` hard to read: (field index, contrast) below `min`.
    pub fn plate_hard_to_read(&mut self, id: &str, ctx: &FrameContext, min: f32) -> Vec<(usize, f32)> {
        let Some(el) = self.cfg.elements.iter().find(|e| e.id == id).cloned() else { return Vec::new() };
        let ElementKind::Plate { fields, .. } = &el.kind else { return Vec::new() };
        match self.sprites.plate_parts(&el, ctx) {
            Some((_, parts)) => crate::plate::hard_to_read(&parts, fields, min),
            None => Vec::new(),
        }
    }

    /// Where plate `id` was drawn in the last frame: its whole picture
    /// (a video plate's whole video frame), x y w h in frame pixels.
    pub fn plate_box(&self, id: &str) -> Option<[f32; 4]> {
        self.plate_boxes.get(id).copied()
    }

    /// How long element `id` takes to leave once hidden: the plate's own
    /// outro (video, lines one by one) and then its out-animation.
    pub fn leave_ms(&mut self, id: &str, ctx: &FrameContext) -> Ms {
        let Some(el) = self.cfg.elements.iter().find(|e| e.id == id).cloned() else { return 0 };
        out_anim_ms(&el) + self.outro_ms(&el, ctx)
    }

    /// Render a frame; returns straight (non-premultiplied) RGBA bytes, as
    /// expected by ffmpeg's `overlay` filter on YUV video.
    pub fn render(&mut self, ctx: &FrameContext) -> &[u8] {
        self.sprites.images.begin_frame();
        let was_empty = self.empty;
        self.render_premultiplied(ctx);
        if self.empty {
            if !was_empty {
                self.out.fill(0);
            }
            return &self.out;
        }
        demultiply_into(self.canvas.data(), &mut self.out);
        &self.out
    }

    /// Live visibility transitions also animate when conditions change
    /// unexpectedly (ad starts, manual hide), and keep a logo steady
    /// across consecutive matching programmes.
    pub fn render_live(&mut self, ctx: &FrameContext) -> &[u8] {
        self.live = true;
        self.render(ctx);
        self.live = false;
        &self.out
    }

    /// Render into the internal premultiplied canvas.
    fn render_premultiplied(&mut self, ctx: &FrameContext) {
        let cfg = self.cfg.clone();
        let mut draws = Vec::new();
        for a in ctx.active {
            if let Some(el) = cfg.element(&a.element) {
                // the rule that shows it may give it its own text
                let applied = a.rule.as_deref().and_then(|id| cfg.rules.iter().find(|r| r.id == id)).and_then(|r| r.apply_texts(el));
                let mut el = applied.unwrap_or_else(|| el.clone());
                // and its own values ({next_title} of its category …)
                if let Some(id) = a.rule.as_deref() {
                    lvx_core::graphics::scope_texts(&mut el, ctx.vars, id);
                }
                let mut active = a.clone();
                if self.live {
                    let v = self.visibility.entry(el.id.clone()).or_insert_with(|| Visibility {
                        element: el.clone(),
                        active: a.clone(),
                        appeared: ctx.now,
                        last_seen: ctx.now,
                        hiding: None,
                    });
                    if v.hiding.take().is_some() {
                        v.appeared = ctx.now;
                    }
                    active.shown_ms = lvx_core::diff_ms(ctx.now, v.appeared).max(0);
                    v.element = el.clone();
                    v.active = active.clone();
                    v.last_seen = ctx.now;
                }
                draws.push((active, el));
            }
        }
        if self.live {
            // a plate leaves with its own outro before the out-animation
            let gone: Vec<Element> = self
                .visibility
                .values()
                .filter(|v| !ctx.active.iter().any(|a| a.element == v.element.id))
                .map(|v| v.element.clone())
                .collect();
            let outros: HashMap<String, Ms> = gone.iter().map(|e| (e.id.clone(), self.outro_ms(e, ctx))).collect();
            self.visibility.retain(|_, v| {
                if ctx.active.iter().any(|a| a.element == v.element.id) {
                    return true;
                }
                let duration = out_anim_ms(&v.element) + outros.get(&v.element.id).copied().unwrap_or(0);
                if duration <= 0 {
                    return false;
                }
                // A scheduled out-animation already finished before this
                // frame: do not play a second one after the window closes.
                if v.hiding.is_none() && v.active.hide_in_ms.is_some_and(|left| left <= lvx_core::diff_ms(ctx.now, v.last_seen)) {
                    return false;
                }
                let hiding = *v.hiding.get_or_insert(ctx.now);
                let left = duration - lvx_core::diff_ms(ctx.now, hiding);
                if left <= 0 {
                    return false;
                }
                let mut a = v.active.clone();
                a.shown_ms = lvx_core::diff_ms(ctx.now, v.appeared).max(duration);
                a.hide_in_ms = Some(left);
                draws.push((a, v.element.clone()));
                true
            });
        }
        // as on the editor's canvas: by layer, then by the element list
        // (later on top), elements fading out included
        let pos = |id: &str| cfg.elements.iter().position(|e| e.id == id).unwrap_or(usize::MAX);
        draws.sort_by_key(|(a, e)| (a.layer, pos(&e.id)));
        if !self.empty || !draws.is_empty() {
            self.canvas.fill(tiny_skia::Color::TRANSPARENT);
        }
        self.empty = draws.is_empty();
        let region = Bx::new(0.0, 0.0, self.canvas.width() as f32, self.canvas.height() as f32);
        self.tickers.values_mut().for_each(|t| t.1 = false);
        for (a, el) in draws {
            let drawn = catch_unwind(AssertUnwindSafe(|| self.draw(&cfg, &el, region, ctx, a.shown_ms, a.hide_in_ms, 1.0, 0)));
            if drawn.is_err() {
                tracing::warn!(element = %el.id, "graphics element failed to render");
            }
        }
        self.tickers.retain(|_, t| t.1);
    }

    /// Current canvas as straight-alpha RGBA PNG (for thumbnails / tests).
    pub fn png(&self) -> Option<Vec<u8>> {
        self.canvas.encode_png().ok()
    }

    /// Scale the premultiplied canvas before encoding, avoiding a full-size
    /// PNG encode/decode round trip for every interactive editor frame.
    pub fn png_scaled(&self, width: u32) -> Option<Vec<u8>> {
        if width == 0 || width >= self.width() {
            return self.png();
        }
        let scale = width as f32 / self.width() as f32;
        let height = (self.height() as f32 * scale).round().max(1.0) as u32;
        let mut small = Pixmap::new(width, height)?;
        let paint = PixmapPaint { quality: FilterQuality::Bilinear, ..Default::default() };
        small.draw_pixmap(0, 0, self.canvas.as_ref(), &paint, Transform::from_scale(scale, scale), None);
        small.encode_png().ok()
    }

    /// One PNG atlas: below selection, selection, above selection. The editor
    /// transforms the middle plane locally while preserving occlusion.
    /// Nested children fall back to a normal exact render.
    pub fn png_edit_layers(&mut self, ctx: &FrameContext, selected: &str, width: u32) -> Option<Vec<u8>> {
        let index = ctx.active.iter().position(|a| a.element == selected)?;
        let width = width.clamp(1, self.width());
        let scale = width as f32 / self.width() as f32;
        let height = (self.height() as f32 * scale).round().max(1.0) as u32;
        let mut atlas = Pixmap::new(width, height * 3)?;
        self.sprites.images.begin_frame();
        for (plane, active) in [&ctx.active[..index], &ctx.active[index..index + 1], &ctx.active[index + 1..]].iter().enumerate() {
            self.render_premultiplied(&FrameContext { active, ..*ctx });
            atlas.draw_pixmap(
                0,
                0,
                self.canvas.as_ref(),
                &PixmapPaint { quality: FilterQuality::Bilinear, ..Default::default() },
                Transform::from_translate(0.0, (height * plane as u32) as f32).pre_scale(scale, scale),
                None,
            );
        }
        atlas.encode_png().ok()
    }

    /// Plate `id` alone, its whole picture with what the frame would cut off,
    /// as last drawn in the frame: PNG and its size.
    pub fn png_plate(&mut self, id: &str, ctx: &FrameContext) -> Option<(Vec<u8>, u32, u32)> {
        let [x, y, w, h] = self.plate_box(id)?;
        let a = ctx.active.iter().find(|a| a.element == id)?;
        let cfg = self.cfg.clone();
        let el = cfg.element(id)?;
        let own = Pixmap::new(w.round().max(1.0) as u32, h.round().max(1.0) as u32)?;
        // the same frame, moved so that the plate starts at 0, 0
        let region = Bx::new(-x, -y, self.canvas.width() as f32, self.canvas.height() as f32);
        let frame = std::mem::replace(&mut self.canvas, own);
        let drawn = catch_unwind(AssertUnwindSafe(|| self.draw(&cfg, el, region, ctx, a.shown_ms, a.hide_in_ms, 1.0, 0)));
        let own = std::mem::replace(&mut self.canvas, frame);
        drawn.ok()?;
        Some((own.encode_png().ok()?, own.width(), own.height()))
    }

    #[allow(clippy::too_many_arguments)]
    fn draw(
        &mut self,
        cfg: &GraphicsConfig,
        el: &Element,
        region: Bx,
        ctx: &FrameContext,
        shown: Ms,
        hide_in: Option<Ms>,
        parent_alpha: f32,
        depth: u32,
    ) {
        if depth > 8 {
            return; // protect against cyclic groups
        }
        // in the frame, margins may count from a safe area
        let region = match el.placement.safe {
            Some(z) if depth == 0 => {
                let (x, y, w, h) = z.area(region.w, region.h);
                Bx::new(region.x + x, region.y + y, w, h)
            }
            _ => region,
        };
        match &el.kind {
            ElementKind::Group { children } => {
                let w = el.placement.width.unwrap_or(region.w);
                let h = el.placement.height.unwrap_or(region.h);
                let st = anim::state(&el.animation, shown, hide_in, w, h);
                let (x, y) = place(&el.placement, region, w, h);
                let gbox = Bx::new(x + st.dx, y + st.dy, w, h);
                for c in children {
                    if let Some(child) = cfg.element(c) {
                        self.draw(cfg, child, gbox, ctx, shown, hide_in, parent_alpha * el.opacity * st.alpha, depth + 1);
                    }
                }
            }
            ElementKind::Ticker { text, style, speed, width } => {
                let s = render_template(text, ctx.vars);
                let Some(sprite) = self.sprites.text(&el.id, style, &s) else { return };
                let band_w = width.unwrap_or(region.w - 2.0 * el.placement.x).max(1.0);
                let h = sprite.height() as f32;
                let (x, y) = place(&el.placement, region, band_w, h);
                let st = anim::state(&el.animation, shown, hide_in, band_w, h);
                let Some(mut band) = Pixmap::new(band_w as u32, h as u32) else { return };
                let cycle = sprite.width() as f32 + band_w;
                let origin = self.tickers.entry(el.id.clone()).or_insert((lvx_core::add_ms(ctx.now, -shown.max(0)), true));
                origin.1 = true;
                let scrolled = lvx_core::diff_ms(ctx.now, origin.0).max(0);
                let offset = if self.editing { band_w as f64 } else { ((scrolled as f64 / 1000.0) * *speed as f64) % cycle as f64 };
                // sub-pixel position: whole-pixel steps alternate between
                // two distances per frame and look jerky
                let sx = band_w as f64 - offset;
                let whole = sx.floor();
                let paint = PixmapPaint { quality: FilterQuality::Bilinear, ..Default::default() };
                band.draw_pixmap(
                    whole as i32,
                    0,
                    Pixmap::as_ref(&sprite),
                    &paint,
                    Transform::from_translate((sx - whole) as f32, 0.0),
                    None,
                );
                self.blit_anim(&band, x, y, parent_alpha * el.opacity, &st);
            }
            ElementKind::Plate { .. } => {
                let phase = self.plate_phase(el, ctx, shown, hide_in);
                let Some(sprite) = self.sprites.plate(el, ctx, phase) else { return };
                let (x, y) = place(&el.placement, region, sprite.w, sprite.h);
                let st = anim::state(&el.animation, shown, hide_in, sprite.w, sprite.h);
                let (px, py) = (x - sprite.ox, y - sprite.oy);
                self.plate_boxes.insert(el.id.clone(), [px, py, sprite.pixmap.width() as f32, sprite.pixmap.height() as f32]);
                self.plate_frames.insert(el.id.clone(), [x, y, sprite.w, sprite.h]);
                self.blit_anim(&sprite.pixmap, px, py, parent_alpha * el.opacity, &st);
            }
            _ => {
                let Some(sprite) = self.sprites.sprite(el, ctx) else { return };
                let (x, y) = place(&el.placement, region, sprite.w, sprite.h);
                let st = anim::state(&el.animation, shown, hide_in, sprite.w, sprite.h);
                self.blit_anim(&sprite.pixmap, x - sprite.ox, y - sprite.oy, parent_alpha * el.opacity, &st);
            }
        }
    }

    /// How long plate `el` takes to leave before its out-animation.
    fn outro_ms(&mut self, el: &Element, ctx: &FrameContext) -> Ms {
        let ElementKind::Plate { cascade, .. } = &el.kind else { return 0 };
        self.sprites.plate_parts(el, ctx).map_or(0, |(_, p)| p.outro_ms(cascade.as_ref()) as Ms)
    }

    /// The moment of a plate's life: its content starts once the element
    /// came in, and leaves (video outro, lines one by one) before the
    /// element's out-animation.
    fn plate_phase(&mut self, el: &Element, ctx: &FrameContext, shown: Ms, hide_in: Option<Ms>) -> PlatePhase {
        let a = &el.animation;
        let d_in = if a.anim_in == AnimKind::None { 0 } else { a.duration.ms().max(0) };
        let t_ms = (shown - d_in).max(0) as u64;
        let hiding_ms = hide_in.and_then(|left| {
            let outro = self.outro_ms(el, ctx);
            let before_anim = left - out_anim_ms(el);
            (before_anim < outro).then(|| (outro - before_anim.max(0)) as u64)
        });
        PlatePhase { t_ms, hiding_ms }
    }

    /// Draw `p` at (x, y) through an animation state: offset, scale and
    /// rotation around its centre, the visible part only.
    fn blit_anim(&mut self, p: &Pixmap, x: f32, y: f32, alpha: f32, st: &anim::AnimState) {
        if st.is_simple() {
            return self.blit(p, x + st.dx, y + st.dy, alpha * st.alpha);
        }
        let alpha = alpha * st.alpha;
        if alpha <= 0.001 {
            return;
        }
        let (w, h) = (p.width() as f32, p.height() as f32);
        let part;
        let (src, ox, oy) = match st.clip {
            Some([x0, y0, x1, y1]) => {
                let (l, t) = ((x0 * w).floor() as i32, (y0 * h).floor() as i32);
                let (r, b) = ((x1 * w).ceil() as i32, (y1 * h).ceil() as i32);
                let Some(rect) = IntRect::from_xywh(l, t, (r - l).max(0) as u32, (b - t).max(0) as u32) else { return };
                let Some(p) = p.clone_rect(rect) else { return };
                part = p;
                (&part, l as f32, t as f32)
            }
            None => (p, 0.0, 0.0),
        };
        let t = Transform::from_translate(x + st.dx + w / 2.0, y + st.dy + h / 2.0)
            .pre_rotate(st.rotate)
            .pre_scale(st.sx, st.sy)
            .pre_translate(ox - w / 2.0, oy - h / 2.0);
        let paint = PixmapPaint { opacity: alpha.min(1.0), quality: FilterQuality::Bilinear, ..Default::default() };
        self.canvas.draw_pixmap(0, 0, src.as_ref(), &paint, t, None);
    }

    fn blit(&mut self, p: &Pixmap, x: f32, y: f32, alpha: f32) {
        if alpha <= 0.001 {
            return;
        }
        let paint = PixmapPaint { opacity: alpha.min(1.0), ..Default::default() };
        self.canvas.draw_pixmap(x.round() as i32, y.round() as i32, p.as_ref(), &paint, Transform::identity(), None);
    }
}

/// Length of the element's out-animation (0 without one).
fn out_anim_ms(el: &Element) -> Ms {
    if el.animation.anim_out == AnimKind::None { 0 } else { el.animation.duration.ms().max(0) }
}

/// Convert premultiplied RGBA to straight alpha.
fn demultiply_into(src: &[u8], dst: &mut [u8]) {
    for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
        let a = s[3] as u32;
        match a {
            0 => d.copy_from_slice(&[0, 0, 0, 0]),
            255 => d.copy_from_slice(s),
            _ => {
                d[0] = ((s[0] as u32 * 255 + a / 2) / a).min(255) as u8;
                d[1] = ((s[1] as u32 * 255 + a / 2) / a).min(255) as u8;
                d[2] = ((s[2] as u32 * 255 + a / 2) / a).min(255) as u8;
                d[3] = a as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lvx_core::graphics::{Anchor, Animation, Placement, TextStyle};

    fn rect(id: &str, color: &str, anchor: Anchor) -> Element {
        Element {
            id: id.into(),
            name: id.into(),
            kind: ElementKind::Rect { color: color.into(), width: 10.0, height: 10.0, radius: 0.0, shape: Default::default() },
            placement: Placement { anchor, x: 0.0, y: 0.0, width: None, height: None, safe: None },
            opacity: 1.0,
            layer: 0,
            animation: Animation::default(),
            profiles: vec![],
        }
    }

    fn active(id: &str) -> ActiveGraphic {
        ActiveGraphic { element: id.into(), layer: 0, rule: None, priority: 0, shown_ms: 10_000, hide_in_ms: None }
    }

    fn now() -> WallTime {
        chrono::NaiveDate::from_ymd_opt(2026, 10, 21).unwrap().and_hms_opt(12, 34, 0).unwrap()
    }

    fn px(c: &Compositor, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * c.width() + x) * 4) as usize;
        let d = &c.out;
        [d[i], d[i + 1], d[i + 2], d[i + 3]]
    }

    #[test]
    fn output_is_straight_alpha() {
        let mut r = rect("a", "#C0182B80", Anchor::TopLeft);
        r.opacity = 1.0;
        let cfg = GraphicsConfig { layers: vec![], elements: vec![r], rules: vec![], vars: Default::default(), formats: vec![] };
        let mut c = Compositor::new(20, 20, cfg, Path::new("."));
        let vars = HashMap::new();
        c.render(&FrameContext {
            now: now(),
            active: &[active("a")],
            vars: &vars,
            item_remaining_ms: 0,
            next_program_ms: None,
            program: None,
            stats: None,
        });
        let p = px(&c, 2, 2);
        assert!(p[0].abs_diff(0xC0) <= 1 && p[1].abs_diff(0x18) <= 1 && p[3] == 0x80, "{p:?}");
        let small = image::load_from_memory(&c.png_scaled(10).unwrap()).unwrap().to_rgba8();
        assert_eq!(small.dimensions(), (10, 10));
        let p = small.get_pixel(2, 2).0;
        assert!(p[0].abs_diff(0xC0) <= 1 && p[1].abs_diff(0x18) <= 1 && p[3] == 0x80, "{p:?}");
        assert_eq!(small.get_pixel(8, 8).0, [0, 0, 0, 0]);
    }

    #[test]
    fn edit_atlas_keeps_lower_selected_upper_planes_separate_after_scaling() {
        let cfg = GraphicsConfig {
            elements: vec![
                rect("low", "#FF0000", Anchor::TopLeft),
                rect("selected", "#00FF00", Anchor::TopLeft),
                rect("high", "#0000FF", Anchor::TopLeft),
            ],
            ..Default::default()
        };
        let mut c = Compositor::new(40, 40, cfg, Path::new("."));
        let vars = HashMap::new();
        let active = [active("low"), active("selected"), active("high")];
        let ctx = FrameContext {
            now: now(),
            active: &active,
            vars: &vars,
            item_remaining_ms: 0,
            next_program_ms: None,
            program: None,
            stats: None,
        };
        let atlas = image::load_from_memory(&c.png_edit_layers(&ctx, "selected", 20).unwrap()).unwrap().to_rgba8();
        assert_eq!(atlas.dimensions(), (20, 60));
        assert_eq!(atlas.get_pixel(2, 2).0, [255, 0, 0, 255]);
        assert_eq!(atlas.get_pixel(2, 22).0, [0, 255, 0, 255]);
        assert_eq!(atlas.get_pixel(2, 42).0, [0, 0, 255, 255]);
        for y in [15, 35, 55] {
            assert_eq!(atlas.get_pixel(15, y).0, [0, 0, 0, 0]);
        }
        assert!(c.png_edit_layers(&ctx, "unknown", 20).is_none());
    }

    #[test]
    fn moving_retains_sprite_cache_but_changing_style_invalidates_it() {
        let cfg = GraphicsConfig { elements: vec![rect("a", "#FF0000", Anchor::TopLeft)], ..Default::default() };
        let mut c = Compositor::new(50, 50, cfg.clone(), Path::new("."));
        let vars = HashMap::new();
        let active = [active("a")];
        let ctx = FrameContext {
            now: now(),
            active: &active,
            vars: &vars,
            item_remaining_ms: 0,
            next_program_ms: None,
            program: None,
            stats: None,
        };
        let sprite = c.sprites.sprite(&cfg.elements[0], &ctx).unwrap();
        let mut moved = cfg;
        moved.elements[0].placement.x = 20.0;
        c.set_config(moved.clone());
        let reused = c.sprites.sprite(&moved.elements[0], &ctx).unwrap();
        assert!(Arc::ptr_eq(&sprite.pixmap, &reused.pixmap));
        if let ElementKind::Rect { color, .. } = &mut moved.elements[0].kind {
            *color = "#00FF00".into();
        }
        c.set_config(moved.clone());
        let changed = c.sprites.sprite(&moved.elements[0], &ctx).unwrap();
        assert!(!Arc::ptr_eq(&sprite.pixmap, &changed.pixmap));
        c.render(&ctx);
        assert_eq!(px(&c, 22, 2), [0, 255, 0, 255]);
    }

    #[test]
    fn draws_anchored_rects_and_clears() {
        let cfg = GraphicsConfig {
            layers: vec![],
            elements: vec![rect("a", "#FF0000", Anchor::TopLeft), rect("b", "#0000FF", Anchor::BottomRight)],
            rules: vec![],
            vars: Default::default(),
            formats: vec![],
        };
        let mut c = Compositor::new(100, 50, cfg, Path::new("."));
        let vars = HashMap::new();
        let act = vec![active("a"), active("b")];
        c.render(&FrameContext {
            now: now(),
            active: &act,
            vars: &vars,
            item_remaining_ms: 0,
            next_program_ms: None,
            program: None,
            stats: None,
        });
        assert_eq!(px(&c, 2, 2), [255, 0, 0, 255]);
        assert_eq!(px(&c, 97, 47), [0, 0, 255, 255]);
        assert_eq!(px(&c, 50, 25), [0, 0, 0, 0]);
        c.render(&FrameContext {
            now: now(),
            active: &[],
            vars: &vars,
            item_remaining_ms: 0,
            next_program_ms: None,
            program: None,
            stats: None,
        });
        assert_eq!(px(&c, 2, 2), [0, 0, 0, 0]);
    }

    #[test]
    fn group_offsets_children() {
        let mut child = rect("c", "#00FF00", Anchor::TopLeft);
        child.placement.x = 5.0;
        let group = Element {
            id: "g".into(),
            name: "g".into(),
            kind: ElementKind::Group { children: vec!["c".into()] },
            placement: Placement { anchor: Anchor::TopLeft, x: 20.0, y: 10.0, width: Some(40.0), height: Some(20.0), safe: None },
            opacity: 1.0,
            layer: 0,
            animation: Animation::default(),
            profiles: vec![],
        };
        let cfg = GraphicsConfig { layers: vec![], elements: vec![group, child], rules: vec![], vars: Default::default(), formats: vec![] };
        let mut c = Compositor::new(100, 50, cfg, Path::new("."));
        let vars = HashMap::new();
        c.render(&FrameContext {
            now: now(),
            active: &[active("g")],
            vars: &vars,
            item_remaining_ms: 0,
            next_program_ms: None,
            program: None,
            stats: None,
        });
        assert_eq!(px(&c, 26, 12), [0, 255, 0, 255]);
        assert_eq!(px(&c, 22, 12), [0, 0, 0, 0]);
    }

    #[test]
    fn live_logo_stays_steady_between_clips_and_fades_on_condition_change() {
        let mut el = rect("logo", "#FF0000", Anchor::TopLeft);
        el.animation = Animation {
            anim_in: lvx_core::graphics::AnimKind::Fade,
            anim_out: lvx_core::graphics::AnimKind::Fade,
            duration: lvx_core::Dur(500),
        };
        let mut c = Compositor::new(100, 50, GraphicsConfig { elements: vec![el], ..Default::default() }, Path::new("."));
        let vars = HashMap::new();
        let start = now();
        let show = [ActiveGraphic { shown_ms: 0, ..active("logo") }];
        let frame = |at, active| FrameContext {
            now: at,
            active,
            vars: &vars,
            item_remaining_ms: 1000,
            next_program_ms: None,
            program: None,
            stats: None,
        };
        c.render_live(&frame(start, &show));
        c.render_live(&frame(lvx_core::add_ms(start, 600), &show));
        assert_eq!(px(&c, 2, 2)[3], 255, "the new clip must not restart the logo animation");
        c.render_live(&frame(lvx_core::add_ms(start, 700), &[]));
        c.render_live(&frame(lvx_core::add_ms(start, 950), &[]));
        assert!(px(&c, 2, 2)[3] > 0 && px(&c, 2, 2)[3] < 255, "fade out while an ad starts");
        c.render_live(&frame(lvx_core::add_ms(start, 1250), &[]));
        assert_eq!(px(&c, 2, 2)[3], 0);
    }

    #[test]
    fn video_plate_plays_its_outro_before_it_goes() {
        let dir = std::env::temp_dir().join(format!("lvx-video-plate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("plate.webm");
        let made = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "color=c=red:s=64x32:d=2:r=10,format=rgba"])
            .args(["-vf", "geq=r=255:g=0:b=0:a='if(between(X,8,23)*between(Y,8,15),255,0)'"])
            .args(["-c:v", "libvpx-vp9", "-pix_fmt", "yuva420p", "-auto-alt-ref", "0"])
            .arg(&file)
            .output();
        if !made.is_ok_and(|o| o.status.success()) {
            eprintln!("no ffmpeg with libvpx-vp9: skipped");
            return;
        }
        let mut video = lvx_core::graphics::PlateVideo::new(file.to_string_lossy().as_ref());
        video.mode = lvx_core::graphics::VideoMode::IntroHoldOutro;
        video.mark_a_ms = 500;
        video.mark_b_ms = 1000;
        let mut el = rect("plate", "#000000", Anchor::TopLeft);
        el.kind = serde_json::from_value(serde_json::json!({ "type": "plate", "fields": [] })).unwrap();
        if let ElementKind::Plate { video: v, .. } = &mut el.kind {
            *v = Some(video);
        }
        let mut c = Compositor::new(100, 50, GraphicsConfig { elements: vec![el], ..Default::default() }, &dir);
        assert!(!c.prepare_video(std::time::Duration::from_secs(20)), "decoded");
        let vars = HashMap::new();
        let start = now();
        let show = [ActiveGraphic { shown_ms: 0, ..active("plate") }];
        let frame = |at, active| FrameContext {
            now: at,
            active,
            vars: &vars,
            item_remaining_ms: 1000,
            next_program_ms: None,
            program: None,
            stats: None,
        };
        c.render_live(&frame(start, &show));
        c.render_live(&frame(lvx_core::add_ms(start, 3000), &show));
        assert_eq!(px(&c, 10, 10)[3], 255, "held on the frame at A");
        assert_eq!(px(&c, 2, 2)[3], 0, "transparent around the box");
        c.render_live(&frame(lvx_core::add_ms(start, 3100), &[]));
        c.render_live(&frame(lvx_core::add_ms(start, 3600), &[]));
        assert_eq!(px(&c, 10, 10)[3], 255, "the outro plays after the plate is hidden");
        c.render_live(&frame(lvx_core::add_ms(start, 4200), &[]));
        assert_eq!(px(&c, 10, 10)[3], 0, "gone after the outro");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_plate_past_the_frame_is_drawn_whole_with_its_text_in_the_area() {
        let dir = std::env::temp_dir().join(format!("lvx-whole-plate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("wide.webm");
        let made = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "color=c=blue:s=960x280:d=0.4:r=10,format=yuva420p"])
            .args(["-c:v", "libvpx-vp9", "-pix_fmt", "yuva420p", "-auto-alt-ref", "0"])
            .arg(&file)
            .output();
        if !made.is_ok_and(|o| o.status.success()) {
            eprintln!("no ffmpeg with libvpx-vp9: skipped");
            return;
        }
        let area = [300.0, 160.0, 640.0, 100.0];
        for (scale, anchor, x) in [(1.0, Anchor::BottomLeft, 129.0), (0.5, Anchor::TopLeft, -100.0), (1.5, Anchor::BottomRight, -200.0)] {
            for (align, valign) in [("left", "top"), ("center", "center"), ("right", "bottom")] {
                let mut el = rect("plate", "#000000", anchor);
                el.kind = serde_json::from_value(serde_json::json!({
                    "type": "plate", "align": align, "valign": valign,
                    "fields": [{ "text": "НАЗВАНИЕ", "style": { "size": 30.0, "color": "#FFFFFF" } }],
                    "video": { "path": file, "scale": scale, "text_area": area, "text_in": { "delay_ms": 0, "duration_ms": 0 } }
                }))
                .unwrap();
                el.placement.x = x;
                let mut c = Compositor::new(640, 360, GraphicsConfig { elements: vec![el], ..Default::default() }, &dir);
                assert!(!c.prepare_video(std::time::Duration::from_secs(20)), "decoded");
                let vars = HashMap::new();
                let show = [active("plate")];
                let ctx = FrameContext {
                    now: now(),
                    active: &show,
                    vars: &vars,
                    item_remaining_ms: 0,
                    next_program_ms: None,
                    program: None,
                    stats: None,
                };
                c.render(&ctx);
                let (png, w, h) = c.png_plate("plate", &ctx).unwrap();
                assert_eq!((w, h), ((960.0 * scale) as u32, (280.0 * scale) as u32));
                assert_eq!((c.width(), c.height()), (640, 360), "the frame is back");
                let img = image::load_from_memory(&png).unwrap().to_rgba8();
                assert_eq!(img.get_pixel(w - 2, h - 2).0[3], 255, "the video to its last corner");
                let white: Vec<(u32, u32)> =
                    img.enumerate_pixels().filter(|(_, _, p)| p.0[0] > 150 && p.0[1] > 150).map(|(x, y, _)| (x, y)).collect();
                assert!(!white.is_empty(), "the text is drawn");
                let [ax, ay, aw, ah] = area.map(|v| v * scale);
                for (x, y) in white {
                    let (x, y) = (x as f32, y as f32);
                    assert!(x >= ax && x < ax + aw && y >= ay && y < ay + ah, "{x},{y} outside the area, scale {scale} {align} {valign}");
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ticker_scrolls_across_item_changes() {
        let el = Element {
            id: "tk".into(),
            name: "tk".into(),
            kind: ElementKind::Ticker {
                text: "TICKER TEXT".into(),
                style: TextStyle { background: Some("#FFFFFF".into()), ..Default::default() },
                speed: 100.0,
                width: None,
            },
            placement: Placement::default(),
            opacity: 1.0,
            layer: 0,
            animation: Animation::default(),
            profiles: vec![],
        };
        let cfg = GraphicsConfig { layers: vec![], elements: vec![el], rules: vec![], vars: Default::default(), formats: vec![] };
        let mut c = Compositor::new(400, 100, cfg, Path::new("."));
        if c.sprites.fonts.get(None).is_none() {
            return;
        }
        let vars = HashMap::new();
        // leftmost opaque column of the band
        let left_edge = |c: &mut Compositor, at: WallTime, shown: Ms| {
            let act = [ActiveGraphic { shown_ms: shown, ..active("tk") }];
            c.render(&FrameContext {
                now: at,
                active: &act,
                vars: &vars,
                item_remaining_ms: 0,
                next_program_ms: None,
                program: None,
                stats: None,
            });
            (0..c.width()).find(|x| (0..c.height()).any(|y| px(c, *x, y)[3] > 0)).unwrap_or(c.width())
        };
        let t0 = now();
        let a = left_edge(&mut c, t0, 1_000);
        // a new item started: the rule's window restarts, the text must not
        let b = left_edge(&mut c, lvx_core::add_ms(t0, 1_000), 0);
        assert!(b + 50 < a, "ticker should keep moving left: {a} -> {b}");
        // manual show: constant window, still moving
        let d = left_edge(&mut c, lvx_core::add_ms(t0, 1_500), 0);
        assert!(d < b, "{b} -> {d}");
    }

    #[test]
    fn text_renders_when_fonts_available() {
        let el = Element {
            id: "t".into(),
            name: "t".into(),
            kind: ElementKind::Clock {
                format: "%H:%M".into(),
                style: TextStyle { background: Some("#000000".into()), ..Default::default() },
                tz: None,
            },
            placement: Placement::default(),
            opacity: 1.0,
            layer: 0,
            animation: Animation::default(),
            profiles: vec![],
        };
        let cfg = GraphicsConfig { layers: vec![], elements: vec![el], rules: vec![], vars: Default::default(), formats: vec![] };
        let mut c = Compositor::new(300, 100, cfg, Path::new("."));
        let vars = HashMap::new();
        c.render(&FrameContext {
            now: now(),
            active: &[active("t")],
            vars: &vars,
            item_remaining_ms: 0,
            next_program_ms: None,
            program: None,
            stats: None,
        });
        if c.sprites.fonts.get(None).is_some() {
            let opaque = c.out.chunks_exact(4).filter(|p| p[3] == 255).count();
            assert!(opaque > 100, "clock with background should draw pixels");
        }
    }
}
