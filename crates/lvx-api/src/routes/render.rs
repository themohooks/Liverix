//! Graphics render: a draft graphics configuration drawn by the same
//! compositor the encoder uses, so editors see the exact result.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};

use lvx_core::Ms;
use lvx_core::config::Role;
use lvx_core::graphics::{GraphicsConfig, ProgramClock};
use lvx_gfx::{Compositor, FrameContext};

use super::channel;
use crate::AppState;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};

/// Largest frame side accepted (guards memory on odd channel settings).
const MAX_SIDE: u32 = 4096;

struct CachedRenderer {
    root: PathBuf,
    width: u32,
    height: u32,
    interactive: bool,
    compositor: Arc<Mutex<Compositor>>,
}

fn renderer(
    root: &std::path::Path,
    width: u32,
    height: u32,
    cfg: &GraphicsConfig,
    interactive: bool,
    refresh: bool,
) -> Arc<Mutex<Compositor>> {
    static CACHE: OnceLock<Mutex<Vec<CachedRenderer>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let mut entries = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(index) =
        entries.iter().position(|e| e.root == root && e.width == width && e.height == height && e.interactive == interactive)
    {
        let entry = entries.remove(index);
        if !refresh {
            let comp = entry.compositor.clone();
            entries.push(entry);
            return comp;
        }
    }
    let compositor = Arc::new(Mutex::new(Compositor::new(width, height, cfg.clone(), root)));
    if entries.len() >= 4 {
        entries.remove(0);
    }
    entries.push(CachedRenderer { root: root.into(), width, height, interactive, compositor: compositor.clone() });
    compositor
}

/// Below this a line is hard to read (WCAG, large text).
const MIN_CONTRAST: f32 = 3.0;

/// A box (x y w h) inside the title-safe area: 90 % of the frame.
fn inside_title_safe([x, y, w, h]: [f32; 4], fw: f32, fh: f32) -> bool {
    let (mx, my) = (fw * 0.05, fh * 0.05);
    x >= mx - 0.5 && y >= my - 0.5 && x + w <= fw - mx + 0.5 && y + h <= fh - my + 0.5
}

#[derive(Deserialize)]
pub struct RenderBody {
    /// Configuration to draw (usually an unsaved draft).
    pub config: GraphicsConfig,
    /// Extra template variables, on top of the live ones.
    #[serde(default)]
    pub vars: HashMap<String, String>,
    /// Time since the elements appeared (in-animation); default: fully shown.
    #[serde(default)]
    pub t_ms: Option<Ms>,
    /// Time since the elements began to leave (a plate's video outro, its
    /// lines going out, the out-animation); default: not leaving.
    #[serde(default)]
    pub hiding_ms: Option<Ms>,
    /// Output width (scaled down, aspect kept); default: channel frame width.
    #[serde(default)]
    pub width: Option<u32>,
    /// Frame to lay the graphics out in (a frame format such as 1080×1920);
    /// default: the channel frame.
    #[serde(default)]
    pub frame: Option<(u32, u32)>,
    /// Elements to draw; default: every top-level element (not a group child).
    #[serde(default)]
    pub elements: Option<Vec<String>>,
    /// Interactive atlas for local move/resize; three vertically stacked planes.
    #[serde(default)]
    pub edit_layer: Option<String>,
    /// With a single plate in `elements`: its whole picture alone, also what
    /// is outside the frame, instead of the frame (`width` is not used).
    #[serde(default)]
    pub whole: bool,
    #[serde(default)]
    pub interactive: bool,
    #[serde(default)]
    pub refresh: bool,
}

/// What the preview draws besides the configuration: template variables
/// and the clocks of the air. Also served on its own
/// (`GET /graphics/live`), so an operator GUI on the same computer can draw
/// drafts itself with the same compositor.
#[derive(Serialize)]
pub struct Live {
    pub width: u32,
    pub height: u32,
    pub vars: HashMap<String, String>,
    pub remaining_ms: Ms,
    pub next_program_ms: Option<Ms>,
    pub program: ProgramClock,
}

fn live(h: &lvx_engine::channel::ChannelHandle, extra: &HashMap<String, String>) -> Live {
    let st = h.status();
    let (width, height, vars) = h.read(|d| {
        let on_air = st.on_air.as_ref().map(|o| &o.item);
        let vars = lvx_engine::channel::vars::build(d, on_air, st.next.as_ref(), st.next_program.as_ref(), extra);
        (d.config.video.width, d.config.video.height, vars)
    });
    let remaining = st.on_air.as_ref().map(|o| o.remaining_ms).unwrap_or(60_000);
    // the editor preview: the programme of the item on air as aired so far
    // (half a minute shown when nothing is on air)
    let program = match &st.program {
        Some(p) => p.clone(),
        None => ProgramClock { current: Some((lvx_core::media::MediaKind::Program, remaining * 2)), ..Default::default() },
    };
    Live { width, height, vars, remaining_ms: remaining, next_program_ms: st.time_to_next_program_ms, program }
}

/// Variables and clocks of the air for a local preview.
pub async fn live_state(State(s): State<AppState>, c: Caller, Path(id): Path<String>) -> ApiResult<Json<Live>> {
    c.require(Role::Viewer)?;
    let h = channel(&s, &id)?;
    Ok(Json(live(&h, &HashMap::new())))
}

/// Transparent PNG of the given elements at the channel frame size.
pub async fn render(State(s): State<AppState>, c: Caller, Path(id): Path<String>, Json(b): Json<RenderBody>) -> ApiResult<Response> {
    c.require(Role::Viewer)?;
    let h = channel(&s, &id)?;
    let root = h.shared.root.clone();
    let Live { width: w, height: hgt, vars, remaining_ms: remaining, next_program_ms: next_ms, program } = live(&h, &b.vars);
    let (w, hgt) = b.frame.unwrap_or((w, hgt));
    if w == 0 || hgt == 0 || w > MAX_SIDE || hgt > MAX_SIDE {
        return Err(ApiError::bad_request(format!("unsupported frame size {w}x{hgt}")));
    }
    let (png, pending, plate_box) = tokio::task::spawn_blocking(move || {
        let mut active = lvx_gfx::preview::active_set(&b.config, b.elements.as_deref(), b.t_ms);
        let cached = renderer(&root, w, hgt, &b.config, b.interactive, b.refresh);
        let mut comp = cached.lock().unwrap_or_else(|e| e.into_inner());
        comp.set_config(b.config);
        comp.set_editing(b.interactive);
        // Editing must never wait for a browser to start or resize. The next
        // refresh can use its latest frame; exact/animation previews still wait.
        if !b.interactive {
            comp.prepare_web(std::time::Duration::from_secs(15))?;
        }
        // videos are read once per file and size; editing waits a little
        let video_pending = comp.prepare_video(std::time::Duration::from_secs(if b.interactive { 2 } else { 15 }));
        let now = chrono::Local::now().naive_local();
        // the active set is finished below (leave times need the context)
        let none = Vec::new();
        let ctx = FrameContext {
            now,
            active: &none,
            vars: &vars,
            item_remaining_ms: remaining,
            next_program_ms: next_ms,
            program: Some(&program),
            stats: None,
        };
        if let Some(h) = b.hiding_ms {
            let leave: Vec<Ms> = active.iter().map(|a| comp.leave_ms(&a.element, &ctx)).collect();
            for (a, leave) in active.iter_mut().zip(leave) {
                a.hide_in_ms = Some((leave - h.max(0)).max(0));
            }
        }
        let ctx = FrameContext { active: &active, ..ctx };
        if let Some(selected) = &b.edit_layer {
            if let Some(atlas) = comp.png_edit_layers(&ctx, selected, b.width.unwrap_or(w)) {
                return Ok((Some(atlas), comp.pending_web() || video_pending, None));
            }
        }
        comp.plate_boxes_clear();
        comp.render(&ctx);
        // one plate drawn: where its whole picture is, in output pixels
        let out_w = b.width.unwrap_or(w).min(w).max(1);
        let scale = out_w as f32 / w as f32;
        // and what to watch for: lines hard to read, out of title safe
        let mut alone = None;
        let plate_box = match b.elements.as_deref() {
            Some([id]) => comp.plate_box(id).map(|r| {
                let [x, y, bw, bh] = r.map(|v| (v * scale).round() as i64);
                let mut v = format!("{x},{y},{bw},{bh}");
                for (field, ratio) in comp.plate_hard_to_read(id, &ctx, MIN_CONTRAST) {
                    v.push_str(&format!(";low={field}:{ratio:.1}"));
                }
                if comp.plate_frame(id).is_some_and(|f| !inside_title_safe(f, w as f32, hgt as f32)) {
                    v.push_str(";unsafe");
                }
                // drawn last: the notes are about the plate in the frame
                if b.whole
                    && let Some((png, w, h)) = comp.png_plate(id, &ctx)
                {
                    let notes = v.split_once(';').map_or(String::new(), |(_, n)| format!(";{n}"));
                    v = format!("0,0,{w},{h}{notes}");
                    alone = Some(png);
                }
                v
            }),
            _ => None,
        };
        let png = alone.or_else(|| comp.png_scaled(b.width.unwrap_or(w)));
        Ok::<_, String>((png, comp.pending_web() || video_pending, plate_box))
    })
    .await
    .map_err(|e| ApiError::new(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(ApiError::bad_request)?;
    let png = png.ok_or_else(|| ApiError::new(axum::http::StatusCode::INTERNAL_SERVER_ERROR, "render failed"))?;
    let mut resp = (
        [
            (header::CONTENT_TYPE, "image/png"),
            (header::CACHE_CONTROL, "no-store"),
            (header::HeaderName::from_static("x-lvx-preview-pending"), if pending { "1" } else { "0" }),
        ],
        png,
    )
        .into_response();
    if let Some(v) = plate_box
        && let Ok(v) = header::HeaderValue::from_str(&v)
    {
        resp.headers_mut().insert(header::HeaderName::from_static("x-lvx-plate-box"), v);
    }
    Ok(resp)
}

#[derive(Deserialize)]
pub struct VideoQuery {
    /// Video of a plate, as the configuration names it.
    pub path: String,
}

/// What the plate editor needs of a chosen video.
#[derive(Serialize)]
pub struct VideoAbout {
    pub width: u32,
    pub height: u32,
    pub duration_ms: u32,
    pub fps: f64,
    pub codec: String,
    /// Where the picture is not transparent in the middle frame (x, y, w,
    /// h in video pixels): the text area offered by default.
    pub area: [f32; 4],
}

/// Size, length and visible part of a video for a plate.
pub async fn video(
    State(s): State<AppState>,
    c: Caller,
    Path(id): Path<String>,
    Query(q): Query<VideoQuery>,
) -> ApiResult<Json<VideoAbout>> {
    c.require(Role::Viewer)?;
    let h = channel(&s, &id)?;
    let path = lvx_core::project::paths::resolve(&h.shared.root, &q.path);
    let about = tokio::task::spawn_blocking(move || {
        let info = lvx_gfx::video::probe(&path)?;
        let area = lvx_gfx::video::visible_area(&path, info.duration_ms / 2)?;
        Ok::<_, String>(VideoAbout {
            width: info.width,
            height: info.height,
            duration_ms: info.duration_ms,
            fps: info.fps,
            codec: info.codec,
            area,
        })
    })
    .await
    .map_err(|e| ApiError::new(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
    .map_err(ApiError::bad_request)?;
    Ok(Json(about))
}
