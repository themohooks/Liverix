//! Graphics canvas geometry: element boxes in frame pixels (mirrors
//! `lvx_gfx::layout::place` / `fit_size`), inverse mapping for drag and
//! resize, snapping to frame edges, centre and the safe area.

use std::collections::BTreeMap;
use std::sync::RwLock;

use lvx_core::graphics::{Anchor, Element, ElementKind, GraphicsConfig, Placement, PlateVideo, SafeZone, TextStyle};

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Snap result: adjusted rect plus guide lines to draw (frame px).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Snapped {
    pub rect: Rect,
    pub vguides: Vec<f32>,
    pub hguides: Vec<f32>,
}

fn anchor_factors(a: Anchor) -> (f32, f32) {
    match a {
        Anchor::TopLeft => (0.0, 0.0),
        Anchor::TopCenter => (0.5, 0.0),
        Anchor::TopRight => (1.0, 0.0),
        Anchor::CenterLeft => (0.0, 0.5),
        Anchor::Center => (0.5, 0.5),
        Anchor::CenterRight => (1.0, 0.5),
        Anchor::BottomLeft => (0.0, 1.0),
        Anchor::BottomCenter => (0.5, 1.0),
        Anchor::BottomRight => (1.0, 1.0),
    }
}

pub const ANCHORS: [Anchor; 9] = [
    Anchor::TopLeft,
    Anchor::TopCenter,
    Anchor::TopRight,
    Anchor::CenterLeft,
    Anchor::Center,
    Anchor::CenterRight,
    Anchor::BottomLeft,
    Anchor::BottomCenter,
    Anchor::BottomRight,
];

fn text_box(sample: &str, st: &TextStyle) -> (f32, f32) {
    let chars = sample.chars().count().max(1) as f32;
    // like the renderer: the padding belongs to the background plate
    let pad = if st.background.as_deref().is_some_and(|b| !b.trim().is_empty()) { 2.0 * st.padding } else { 0.0 };
    (chars * st.size * 0.55 + pad, st.size * 1.25 + pad)
}

/// Approximate natural size inside `region` (exact sizes come from the
/// server render).
fn natural_size(e: &Element, region: Rect) -> (f32, f32) {
    match &e.kind {
        ElementKind::Text { text, style } => text_box(text, style),
        ElementKind::Ticker { style, width, .. } => (width.unwrap_or(region.w - 2.0 * e.placement.x).max(1.0), text_box("x", style).1),
        ElementKind::Clock { format, style, .. } => text_box(&format.replace("%H", "00").replace("%M", "00").replace("%S", "00"), style),
        ElementKind::Countdown { style, prefix, .. } => text_box(&format!("{prefix}00:00:00"), style),
        ElementKind::Rect { width, height, .. }
        | ElementKind::Progress { width, height, .. }
        | ElementKind::Stats { width, height, .. } => (*width, *height),
        ElementKind::Plate { fields, width, min_width, padding_x, padding_y, spacing, shape, video, .. } => {
            if let Some(size) = video.as_ref().and_then(video_plate_size) {
                return size;
            }
            let lines: Vec<(f32, f32)> = fields.iter().filter(|f| !f.text.trim().is_empty()).map(|f| text_box(&f.text, &f.style)).collect();
            let accent = shape.accent.as_ref().map_or(0.0, |a| a.size);
            let w = width.unwrap_or(lines.iter().map(|l| l.0).fold(0.0, f32::max) + 2.0 * padding_x + accent).max(*min_width);
            let h = lines.iter().map(|l| l.1).sum::<f32>() + spacing * lines.len().saturating_sub(1) as f32 + 2.0 * padding_y;
            (w, h)
        }
        ElementKind::Image { .. } => (320.0, 180.0),
        // a group without a size fills its region, like the compositor
        ElementKind::Group { .. } => (region.w, region.h),
    }
}

/// Sizes of the plates' videos as the server read them, by path.
static VIDEO_SIZES: RwLock<BTreeMap<String, (u32, u32)>> = RwLock::new(BTreeMap::new());

/// Remember the size of the video `path`; whether it was not known.
pub fn set_video_size(path: &str, size: (u32, u32)) -> bool {
    VIDEO_SIZES.write().unwrap_or_else(|e| e.into_inner()).insert(path.to_string(), size) != Some(size)
}

/// Size of a plate drawn over its video: the video's own, scaled. The text
/// and the placement's width and height do not change it (the same in
/// `lvx_gfx::plate::video_size`). `None`: the video is not read yet.
fn video_plate_size(video: &PlateVideo) -> Option<(f32, f32)> {
    let (w, h) = *VIDEO_SIZES.read().unwrap_or_else(|e| e.into_inner()).get(video.path.trim())?;
    let scale = if video.scale > 0.0 { video.scale } else { 1.0 };
    let side = |v: u32| (v as f32 * scale).round().clamp(1.0, 4096.0);
    Some((side(w), side(h)))
}

/// The video of a plate whose size is known.
pub fn sized_video(e: &Element) -> Option<&PlateVideo> {
    match &e.kind {
        ElementKind::Plate { video: Some(v), .. } => video_plate_size(v).map(|_| v),
        _ => None,
    }
}

/// Element box in the frame.
#[cfg(test)]
pub fn rect_of(e: &Element, frame_w: f32, frame_h: f32) -> Rect {
    rect_in(e, Rect { x: 0.0, y: 0.0, w: frame_w, h: frame_h })
}

/// Element box inside `region` (the frame, or the box of its group).
pub fn rect_in(e: &Element, region: Rect) -> Rect {
    let (nw, nh) = natural_size(e, region);
    let p = &e.placement;
    let (w, h) = match (&e.kind, p.width, p.height) {
        (ElementKind::Group { .. }, w, h) => (w.unwrap_or(nw), h.unwrap_or(nh)),
        (ElementKind::Ticker { .. }, _, _) => (nw, nh),
        _ if sized_video(e).is_some() => (nw, nh),
        // shapes take a set size as it is (no aspect ratio to keep)
        (ElementKind::Rect { .. } | ElementKind::Plate { .. } | ElementKind::Progress { .. } | ElementKind::Stats { .. }, w, h) => {
            (w.unwrap_or(nw), h.unwrap_or(nh).max(if matches!(e.kind, ElementKind::Plate { .. }) { nh } else { 0.0 }))
        }
        (_, Some(w), Some(h)) => (w, h),
        (_, Some(w), None) if nw > 0.0 => (w, nh * w / nw),
        (_, None, Some(h)) if nh > 0.0 => (nw * h / nh, h),
        _ => (nw, nh),
    };
    let (fx, fy) = anchor_factors(p.anchor);
    let dx = if fx == 1.0 { -p.x } else { p.x };
    let dy = if fy == 1.0 { -p.y } else { p.y };
    Rect { x: region.x + (region.w - w) * fx + dx, y: region.y + (region.h - h) * fy + dy, w, h }
}

/// Give a newly selected raster image explicit dimensions shared by the
/// selection box and server renderer, without changing its aspect ratio.
pub fn fit_image_size(natural: (u32, u32), bounds: Rect) -> (f32, f32) {
    let (w, h) = (natural.0.max(1) as f32, natural.1.max(1) as f32);
    let scale = (bounds.w.max(1.0) / w).min(bounds.h.max(1.0) / h);
    ((w * scale).floor().max(1.0), (h * scale).floor().max(1.0))
}

/// Region an element is placed in: the box of the group listing it as a
/// child (groups nest, at most 8 deep like the compositor), else the frame
/// or the safe area the outermost one counts its margins from.
pub fn region_of(cfg: &GraphicsConfig, id: &str, frame_w: f32, frame_h: f32) -> Rect {
    let mut frame = Rect { x: 0.0, y: 0.0, w: frame_w, h: frame_h };
    let mut chain = Vec::new();
    let mut cur = id;
    while chain.len() < 8 {
        let parent = cfg.elements.iter().find(|g| matches!(&g.kind, ElementKind::Group { children } if children.iter().any(|c| c == cur)));
        match parent {
            Some(g) if !chain.iter().any(|x: &&Element| x.id == g.id) && g.id != id => {
                chain.push(g);
                cur = &g.id;
            }
            _ => break,
        }
    }
    let top = chain.last().copied().or_else(|| cfg.element(id));
    if let Some(z) = top.and_then(|e| e.placement.safe) {
        let (x, y, w, h) = z.area(frame_w, frame_h);
        frame = Rect { x, y, w, h };
    }
    chain.iter().rev().fold(frame, |region, g| rect_in(g, region))
}

/// Placement x/y that puts the box's top-left at `r` for the given anchor.
#[cfg(test)]
pub fn placement_for(p: Placement, r: Rect, frame_w: f32, frame_h: f32) -> Placement {
    placement_in(p, r, Rect { x: 0.0, y: 0.0, w: frame_w, h: frame_h })
}

/// Inverse of [`rect_in`]: placement putting the box at `r` inside `region`.
pub fn placement_in(mut p: Placement, r: Rect, region: Rect) -> Placement {
    let (fx, fy) = anchor_factors(p.anchor);
    let base_x = region.x + (region.w - r.w) * fx;
    let base_y = region.y + (region.h - r.h) * fy;
    p.x = if fx == 1.0 { base_x - r.x } else { r.x - base_x };
    p.y = if fy == 1.0 { base_y - r.y } else { r.y - base_y };
    p.x = (p.x * 10.0).round() / 10.0;
    p.y = (p.y * 10.0).round() / 10.0;
    p
}

/// Lines (frame px) along one axis of `len` a box of size `size` snaps to:
/// (guide, resulting start).
fn snap_lines(len: f32, size: f32, grid: Option<f32>) -> Vec<(f32, f32)> {
    let mut v = vec![(0.0, 0.0), (len / 2.0, (len - size) / 2.0), (len, len - size)];
    for z in SafeZone::ALL {
        let m = len * z.margin();
        v.push((m, m));
        v.push((len - m, len - m - size));
    }
    if let Some(step) = grid.filter(|s| *s >= 4.0) {
        let mut g = step;
        while g < len {
            v.push((g, g));
            v.push((g, g - size));
            g += step;
        }
    }
    v
}

/// Snap a box to frame edges, centre, the safe areas (action 3.5 %, titles
/// 5 %) and, when on, the lines of a grid of `grid` px.
pub fn snap(r: Rect, frame_w: f32, frame_h: f32, threshold: f32, grid: Option<f32>) -> Snapped {
    let mut out = Snapped { rect: r, ..Default::default() };
    // candidate (guide, resulting x)
    let xs = snap_lines(frame_w, r.w, grid);
    let ys = snap_lines(frame_h, r.h, grid);
    if let Some((g, x)) = xs.iter().copied().min_by(|a, b| (a.1 - r.x).abs().total_cmp(&(b.1 - r.x).abs()))
        && (x - r.x).abs() <= threshold
    {
        out.rect.x = x;
        out.vguides.push(g);
    }
    if let Some((g, y)) = ys.iter().copied().min_by(|a, b| (a.1 - r.y).abs().total_cmp(&(b.1 - r.y).abs()))
        && (y - r.y).abs() <= threshold
    {
        out.rect.y = y;
        out.hguides.push(g);
    }
    out
}

/// Resize from a handle (0 tl, 1 t, 2 tr, 3 r, 4 br, 5 b, 6 bl, 7 l) by (dx, dy).
pub fn resize(r: Rect, handle: i32, dx: f32, dy: f32, min: f32) -> Rect {
    let (mut l, mut t, mut rr, mut b) = (r.x, r.y, r.x + r.w, r.y + r.h);
    match handle {
        0 => {
            l += dx;
            t += dy;
        }
        1 => t += dy,
        2 => {
            rr += dx;
            t += dy;
        }
        3 => rr += dx,
        4 => {
            rr += dx;
            b += dy;
        }
        5 => b += dy,
        6 => {
            l += dx;
            b += dy;
        }
        _ => l += dx,
    }
    if rr - l < min {
        if matches!(handle, 0 | 6 | 7) { l = rr - min } else { rr = l + min }
    }
    if b - t < min {
        if matches!(handle, 0..=2) { t = b - min } else { b = t + min }
    }
    Rect { x: l, y: t, w: rr - l, h: b - t }
}

/// [`resize`] with modifier keys: `keep_aspect` (Shift) holds the ratio of
/// the box, `from_center` (Ctrl) resizes it symmetrically around its centre.
pub fn resize_with(r: Rect, handle: i32, dx: f32, dy: f32, min: f32, keep_aspect: bool, from_center: bool) -> Rect {
    let base = resize(r, handle, dx, dy, min);
    if (!keep_aspect && !from_center) || r.w <= 0.0 || r.h <= 0.0 {
        return base;
    }
    let (left, right) = (matches!(handle, 0 | 6 | 7), matches!(handle, 2..=4));
    let (top, bottom) = (matches!(handle, 0..=2), matches!(handle, 4..=6));
    let (horizontal, vertical) = (left || right, top || bottom);
    let (mut w, mut h) = (base.w, base.h);
    if from_center {
        if horizontal {
            w = (r.w + 2.0 * (w - r.w)).max(min);
        }
        if vertical {
            h = (r.h + 2.0 * (h - r.h)).max(min);
        }
    }
    if keep_aspect {
        let ratio = r.w / r.h;
        if horizontal && vertical {
            let (sw, sh) = (w / r.w, h / r.h);
            let s = if (sw - 1.0).abs() >= (sh - 1.0).abs() { sw } else { sh };
            w = (r.w * s).max(min);
            h = w / ratio;
            if h < min {
                h = min;
                w = h * ratio;
            }
        } else if horizontal {
            h = (w / ratio).max(min);
        } else {
            w = (h * ratio).max(min);
        }
    }
    let (cx, cy) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
    let x = if from_center || !(left || right) {
        cx - w / 2.0
    } else if left {
        r.x + r.w - w
    } else {
        r.x
    };
    let y = if from_center || !(top || bottom) {
        cy - h / 2.0
    } else if top {
        r.y + r.h - h
    } else {
        r.y
    };
    Rect { x, y, w, h }
}

/// Resize a video plate from a handle: only its scale changes, so the ratio
/// always stays. `scale`: the scale at the start; returns the box and the
/// new scale (within what the field takes, in tenths of a percent).
pub fn rescale(r: Rect, handle: i32, dx: f32, dy: f32, scale: f32, from_center: bool) -> (Rect, f32) {
    let want = resize_with(r, handle, dx, dy, 1.0, true, from_center);
    let next = ((scale * want.w / r.w.max(1.0)).clamp(0.05, 4.0) * 1000.0).round() / 1000.0;
    let k = next / scale.max(0.001);
    let (w, h) = ((r.w * k).round(), (r.h * k).round());
    // the edge opposite to the handle stays
    let at = |start: f32, len: f32, new: f32, near: bool, far: bool| match (near, far) {
        (true, _) if !from_center => start + len - new,
        (_, true) if !from_center => start,
        _ => start + (len - new) / 2.0,
    };
    let x = at(r.x, r.w, w, matches!(handle, 0 | 6 | 7), matches!(handle, 2..=4));
    let y = at(r.y, r.h, h, matches!(handle, 0..=2), matches!(handle, 4..=6));
    (Rect { x, y, w, h }, next)
}

/// `#RRGGBB` / `#RRGGBBAA` check for colour fields.
pub fn valid_color(s: &str) -> bool {
    let h = s.trim().trim_start_matches('#');
    s.trim().starts_with('#') && (h.len() == 6 || h.len() == 8) && h.chars().all(|c| c.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_images_fit_their_canvas_box() {
        let bounds = Rect { x: 0.0, y: 0.0, w: 320.0, h: 180.0 };
        assert_eq!(fit_image_size((1200, 1200), bounds), (180.0, 180.0));
        assert_eq!(fit_image_size((1920, 1080), bounds), (320.0, 180.0));
        assert_eq!(fit_image_size((600, 1200), bounds), (90.0, 180.0));
        assert_eq!(fit_image_size((2400, 600), bounds), (320.0, 80.0));
        let mut e: Element = serde_json::from_value(serde_json::json!({
            "id": "image", "type": "image", "path": "portrait.png",
            "placement": { "anchor": "top_right", "x": 60.0, "y": 50.0 }
        }))
        .unwrap();
        let frame = Rect { w: 1280.0, h: 720.0, ..Default::default() };
        let before = rect_in(&e, frame);
        let (w, h) = fit_image_size((600, 1200), before);
        e.placement.width = Some(w);
        e.placement.height = Some(h);
        let after = rect_in(&e, frame);
        assert_eq!((after.w, after.h), (90.0, 180.0));
        assert_eq!(after.x + after.w, before.x + before.w);
        assert_eq!(after.y, before.y);
    }

    fn rect_el(anchor: Anchor, x: f32, y: f32) -> Element {
        serde_json::from_value(serde_json::json!({
            "id": "r", "type": "rect", "color": "#ffffff", "width": 100.0, "height": 50.0,
            "placement": { "anchor": serde_json::to_value(anchor).unwrap(), "x": x, "y": y }
        }))
        .unwrap()
    }

    #[test]
    fn matches_server_layout() {
        // same expectations as lvx_gfx::layout tests (1000x500 frame)
        assert_eq!(rect_of(&rect_el(Anchor::TopRight, 10.0, 20.0), 1000.0, 500.0), Rect { x: 890.0, y: 20.0, w: 100.0, h: 50.0 });
        assert_eq!(rect_of(&rect_el(Anchor::BottomRight, 10.0, 20.0), 1000.0, 500.0), Rect { x: 890.0, y: 430.0, w: 100.0, h: 50.0 });
        assert_eq!(rect_of(&rect_el(Anchor::Center, 0.0, 0.0), 1000.0, 500.0), Rect { x: 450.0, y: 225.0, w: 100.0, h: 50.0 });
    }

    #[test]
    fn placement_roundtrip_for_every_anchor() {
        for a in ANCHORS {
            let e = rect_el(a, 0.0, 0.0);
            let target = Rect { x: 123.0, y: 77.0, w: 100.0, h: 50.0 };
            let mut e2 = e.clone();
            e2.placement = placement_for(e.placement.clone(), target, 1920.0, 1080.0);
            assert_eq!(rect_of(&e2, 1920.0, 1080.0), target, "{a:?}");
        }
    }

    #[test]
    fn a_video_plate_is_as_large_as_its_video() {
        let mut e: Element = serde_json::from_value(serde_json::json!({
            "id": "p", "type": "plate", "fields": [{ "text": "НАЗВАНИЕ" }],
            "video": { "path": "size-test/next.webm", "scale": 0.5 },
            // left from resizing: a video plate does not use them
            "placement": { "anchor": "bottom_left", "x": 10.0, "y": 20.0, "width": 1142.0, "height": 165.0 }
        }))
        .unwrap();
        assert!(sized_video(&e).is_none(), "not read yet");
        assert!(set_video_size("size-test/next.webm", (1920, 560)));
        assert!(!set_video_size("size-test/next.webm", (1920, 560)), "nothing new");
        assert_eq!(rect_of(&e, 1280.0, 720.0), Rect { x: 10.0, y: 420.0, w: 960.0, h: 280.0 });
        // moving keeps the box where the server draws it
        let r = Rect { x: 40.0, y: 300.0, w: 960.0, h: 280.0 };
        e.placement = placement_for(e.placement.clone(), r, 1280.0, 720.0);
        assert_eq!(rect_of(&e, 1280.0, 720.0), r);
    }

    #[test]
    fn resizing_a_video_plate_changes_its_scale() {
        let r = Rect { x: 100.0, y: 200.0, w: 960.0, h: 280.0 };
        // the corner: twice as small, the top-left stays
        assert_eq!(rescale(r, 4, -480.0, 0.0, 0.5, false), (Rect { x: 100.0, y: 200.0, w: 480.0, h: 140.0 }, 0.25));
        // from the top-left the bottom-right stays
        assert_eq!(rescale(r, 0, 480.0, 0.0, 0.5, false), (Rect { x: 580.0, y: 340.0, w: 480.0, h: 140.0 }, 0.25));
        // a side handle scales too; the scale has limits
        assert_eq!(rescale(r, 5, 0.0, 280.0, 0.5, false), (Rect { x: -380.0, y: 200.0, w: 1920.0, h: 560.0 }, 1.0));
        assert_eq!(rescale(r, 3, 99_999.0, 0.0, 0.5, false).1, 4.0);
        assert_eq!(rescale(r, 3, -5000.0, 0.0, 0.5, false).1, 0.05);
    }

    fn close(a: Rect, b: Rect) -> bool {
        [(a.x, b.x), (a.y, b.y), (a.w, b.w), (a.h, b.h)].iter().all(|(p, q)| (p - q).abs() < 0.01)
    }

    #[test]
    fn snapping_and_resizing() {
        let s = snap(Rect { x: 5.0, y: 537.0, w: 100.0, h: 10.0 }, 1920.0, 1080.0, 8.0, None);
        assert_eq!(s.rect.x, 0.0);
        assert_eq!(s.rect.y, 535.0);
        assert_eq!(s.hguides, vec![540.0]);
        // action safe (3.5 %) and the grid
        let a = snap(Rect { x: 70.0, y: 300.0, w: 100.0, h: 10.0 }, 1920.0, 1080.0, 8.0, None);
        assert_eq!(a.rect.x, 67.2);
        let g = snap(Rect { x: 236.0, y: 300.0, w: 100.0, h: 10.0 }, 1920.0, 1080.0, 8.0, Some(60.0));
        assert_eq!((g.rect.x, g.vguides.clone()), (240.0, vec![240.0]));
        assert_eq!(g.rect.y, 300.0);
        // a safe-zone placement counts from the safe area
        let mut e = rect_el(Anchor::TopLeft, 0.0, 0.0);
        e.placement.safe = Some(SafeZone::Title);
        let cfg = GraphicsConfig { elements: vec![e], ..Default::default() };
        let reg = region_of(&cfg, "r", 1920.0, 1080.0);
        assert_eq!((reg.x, reg.y, reg.w, reg.h), (96.0, 54.0, 1728.0, 972.0));
        let r = resize(Rect { x: 10.0, y: 10.0, w: 100.0, h: 100.0 }, 0, 200.0, 0.0, 20.0);
        assert_eq!((r.x, r.w), (90.0, 20.0));
        // Shift keeps the ratio, Ctrl grows around the centre
        let sq = Rect { x: 100.0, y: 100.0, w: 200.0, h: 100.0 };
        let a = resize_with(sq, 4, 100.0, 5.0, 8.0, true, false);
        assert!(close(a, Rect { x: 100.0, y: 100.0, w: 300.0, h: 150.0 }), "{a:?}");
        let l = resize_with(sq, 0, -40.0, 0.0, 8.0, true, false);
        assert!(close(l, Rect { x: 60.0, y: 80.0, w: 240.0, h: 120.0 }), "{l:?}");
        let c = resize_with(sq, 3, 20.0, 0.0, 8.0, false, true);
        assert!(close(c, Rect { x: 80.0, y: 100.0, w: 240.0, h: 100.0 }), "{c:?}");
        let e = resize_with(sq, 3, 20.0, 0.0, 8.0, true, true);
        assert!(close(e, Rect { x: 80.0, y: 90.0, w: 240.0, h: 120.0 }), "{e:?}");
        assert_eq!(resize_with(sq, 4, 7.0, 9.0, 8.0, false, false), resize(sq, 4, 7.0, 9.0, 8.0));
        assert!(valid_color("#FF00aa80") && !valid_color("red"));
    }

    #[test]
    fn group_children_are_placed_in_the_group_box() {
        let mut g = rect_el(Anchor::BottomLeft, 40.0, 60.0);
        g.id = "grp".into();
        g.kind = ElementKind::Group { children: vec!["kid".into()] };
        g.placement.width = Some(600.0);
        g.placement.height = Some(120.0);
        let mut kid = rect_el(Anchor::TopRight, 10.0, 20.0);
        kid.id = "kid".into();
        let cfg = GraphicsConfig { elements: vec![g.clone(), kid.clone()], ..Default::default() };
        let region = region_of(&cfg, "kid", 1920.0, 1080.0);
        assert_eq!(region, Rect { x: 40.0, y: 900.0, w: 600.0, h: 120.0 });
        assert_eq!(rect_in(&kid, region), Rect { x: 530.0, y: 920.0, w: 100.0, h: 50.0 });
        assert_eq!(region_of(&cfg, "grp", 1920.0, 1080.0), Rect { x: 0.0, y: 0.0, w: 1920.0, h: 1080.0 });
        // inverse inside the region
        let p = placement_in(kid.placement.clone(), Rect { x: 500.0, y: 910.0, w: 100.0, h: 50.0 }, region);
        assert_eq!((p.x, p.y), (40.0, 10.0));
    }
}
