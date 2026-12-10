//! Video editor: preview frames with the hidden areas drawn, and the job
//! rendering the edited video into the library.

use std::sync::OnceLock;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use lvx_core::config::Role;
use lvx_core::media::edit::EditSpec;
use lvx_core::project::paths;
use lvx_engine::edit;

use super::channel;
use crate::AppState;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};

const TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Deserialize)]
pub struct FrameQuery {
    /// Source time in ms.
    #[serde(default)]
    pub at: i64,
    /// Width in pixels (default 960, 64…1920).
    pub w: Option<u32>,
}

/// One frame of the source at `at` with the hidden areas of the body drawn
/// (no crop: the frame keeps the source coordinates). Not cached.
pub async fn frame(
    State(s): State<AppState>,
    c: Caller,
    Path((id, media)): Path<(String, String)>,
    Query(q): Query<FrameQuery>,
    Json(spec): Json<EditSpec>,
) -> ApiResult<Response> {
    c.require(Role::Viewer)?;
    let h = channel(&s, &id)?;
    let item = h.read(|d| d.library.get(&media).cloned()).ok_or_else(|| ApiError::not_found(format!("media '{media}'")))?;
    let req = edit::Request { media: media.clone(), spec: EditSpec::default(), replace: false, title: None };
    edit::check(&item, h.id(), &req).map_err(ApiError::bad_request)?;
    let src = paths::resolve(&h.shared.root, &item.path);
    if !src.exists() {
        return Err(ApiError::not_found("media file not found"));
    }
    let w = q.w.unwrap_or(960).clamp(64, 1920);
    let at = q.at.clamp(0, (item.duration.ms() - 40).max(0));
    let args = lvx_media::args::edit::frame_args(&src.to_string_lossy(), &spec, &edit::source(&item, None), at, w);
    static SLOTS: OnceLock<Semaphore> = OnceLock::new();
    let _slot = SLOTS.get_or_init(|| Semaphore::new(2)).acquire().await.map_err(|_| ApiError::not_found("shutting down"))?;
    let mut cmd = lvx_media::process::command(&s.engine.app.ffmpeg.ffmpeg);
    cmd.args(&args).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    let out = match tokio::time::timeout(TIMEOUT, cmd.output()).await {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => return Err(ApiError::bad_request(e.to_string())),
        Err(_) => return Err(ApiError::bad_request("ffmpeg timed out")),
    };
    if !out.status.success() || out.stdout.is_empty() {
        let err = String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("could not extract a frame").to_string();
        return Err(ApiError::bad_request(err));
    }
    Ok(([(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, "no-store")], out.stdout).into_response())
}

/// Source waveform, decoded by FFmpeg with the same duration as the video lane.
pub async fn waveform(State(s): State<AppState>, c: Caller, Path((id, media)): Path<(String, String)>) -> ApiResult<Response> {
    c.require(Role::Viewer)?;
    let h = channel(&s, &id)?;
    let item = h.read(|d| d.library.get(&media).cloned()).ok_or_else(|| ApiError::not_found("media"))?;
    let req = edit::Request { media, spec: EditSpec::default(), replace: false, title: None };
    edit::check(&item, h.id(), &req).map_err(ApiError::bad_request)?;
    if !item.probe.has_audio {
        return Err(ApiError::not_found("no audio"));
    }
    let src = paths::resolve(&h.shared.root, &item.path);
    static SLOTS: OnceLock<Semaphore> = OnceLock::new();
    let _slot = SLOTS.get_or_init(|| Semaphore::new(1)).acquire().await.map_err(|_| ApiError::not_found("shutting down"))?;
    let mut cmd = lvx_media::process::command(&s.engine.app.ffmpeg.ffmpeg);
    let lang = h.read(|d| d.config.audio.preferred_lang.clone());
    let filter = format!(
        "[0:a:{}]aformat=channel_layouts=stereo,apad,atrim=duration={},showwavespic=s=1600x96:split_channels=1:colors=0xf3bdc7:scale=sqrt:filter=peak:draw=full",
        item.audio_index(lang.as_deref()),
        item.duration.ms().max(1) as f64 / 1000.0
    );
    cmd.args(["-v", "error", "-i"])
        .arg(&src)
        .args(["-filter_complex", &filter, "-frames:v", "1", "-c:v", "png", "-f", "image2pipe", "pipe:1"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let out = tokio::time::timeout(TIMEOUT, cmd.output())
        .await
        .map_err(|_| ApiError::bad_request("waveform timed out"))?
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    if !out.status.success() || out.stdout.is_empty() {
        return Err(ApiError::bad_request("could not extract waveform"));
    }
    Ok(([(header::CONTENT_TYPE, "image/png"), (header::CACHE_CONTROL, "no-store")], out.stdout).into_response())
}

#[derive(Deserialize)]
pub struct RenderBody {
    #[serde(default)]
    pub spec: EditSpec,
    #[serde(default)]
    pub replace: bool,
    #[serde(default)]
    pub title: Option<String>,
}

/// Render the edited video (a background job); the reply is `{"job": id}`.
pub async fn render(
    State(s): State<AppState>,
    c: Caller,
    Path((id, media)): Path<(String, String)>,
    Json(b): Json<RenderBody>,
) -> ApiResult<Json<Value>> {
    c.require(Role::Operator)?;
    let h = channel(&s, &id)?;
    let item = h.read(|d| d.library.get(&media).cloned()).ok_or_else(|| ApiError::not_found(format!("media '{media}'")))?;
    let req = edit::Request { media, spec: b.spec, replace: b.replace, title: b.title };
    edit::check(&item, h.id(), &req).map_err(ApiError::bad_request)?;
    let ffmpeg = s.engine.app.ffmpeg.ffmpeg.clone();
    let ffprobe = s.engine.app.ffmpeg.ffprobe.clone();
    let title = format!("Монтаж: {}", item.title);
    let job = s.engine.jobs.spawn("edit_media", &title, Some(&id), move |ctl| edit::run(h, ffmpeg, ffprobe, req, ctl));
    Ok(Json(json!({ "job": job })))
}
