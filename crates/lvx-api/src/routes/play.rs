//! Preview of a library file for operators (the library's player): ffmpeg
//! decodes the file from a position and streams it for as long as the
//! client reads; a client that stops reading holds ffmpeg back, one that
//! disconnects ends it.
//!
//! * `GET /channels/{id}/media/{media}/play/audio.pcm?at=ms` — the sound as
//!   raw PCM (s16le, 48 kHz, stereo), the format of `monitor.pcm`;
//! * `GET …/play/video.mjpeg?at=ms&w=640&fps=12` — the picture as JPEG
//!   frames one after another (no container), `fps` frames a second;
//! * `GET …/play/waveform.png` — the sound's waveform for the seek bar of
//!   music and other audio-only files.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use tokio::io::AsyncReadExt;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use lvx_core::config::Role;
use lvx_core::media::{MediaItem, MediaKind};
use lvx_core::project::paths;

use super::channel;
use crate::AppState;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};

/// ffmpeg processes previewing at once (a viewer uses two: sound and picture).
const PLAYERS: usize = 8;
const RATE: u32 = 48_000;
const WAVE_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Deserialize, Default)]
pub struct PlayQuery {
    /// Start, ms from the beginning of the file.
    #[serde(default)]
    pub at: i64,
    /// Picture width (default 640, 64…1280); the height keeps the aspect.
    pub w: Option<u32>,
    /// Frames a second (default 12, 1…25).
    pub fps: Option<u32>,
}

/// The file behind `media` (a scene: its background clip) and the audio
/// track the channel would air.
fn source(s: &AppState, id: &str, media: &str) -> ApiResult<(MediaItem, PathBuf, u32)> {
    let h = channel(s, id)?;
    let (item, lang) = h
        .read(|d| d.library.get(media).cloned().map(|m| (super::thumbs::scene_picture(d, m), d.config.audio.preferred_lang.clone())))
        .ok_or_else(|| ApiError::not_found(format!("media '{media}'")))?;
    if item.kind == MediaKind::Stream || item.is_url() {
        return Err(ApiError::not_found("streams have no preview"));
    }
    if item.is_scene() {
        return Err(ApiError::not_found("scene on a colour background"));
    }
    let src = paths::resolve(&h.shared.root, &item.path);
    if !src.is_file() {
        return Err(ApiError::not_found("media file not found"));
    }
    let track = item.audio_index(lang.as_deref());
    Ok((item, src, track))
}

async fn slot() -> ApiResult<OwnedSemaphorePermit> {
    static SLOTS: OnceLock<Arc<Semaphore>> = OnceLock::new();
    SLOTS
        .get_or_init(|| Arc::new(Semaphore::new(PLAYERS)))
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| ApiError::new(axum::http::StatusCode::SERVICE_UNAVAILABLE, "preview service is shutting down"))
}

fn ffmpeg(s: &AppState, src: &std::path::Path, at: i64) -> tokio::process::Command {
    let mut cmd = lvx_media::process::command(&s.engine.app.ffmpeg.ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin"]);
    if at > 0 {
        cmd.args(["-ss", &lvx_media::args::secs(at)]);
    }
    cmd.arg("-i").arg(src);
    cmd
}

/// Stream the output of `cmd` (killed when the client goes away).
fn stream(
    mut cmd: tokio::process::Command,
    permit: OwnedSemaphorePermit,
    headers: [(header::HeaderName, String); 2],
) -> ApiResult<Response> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = cmd.spawn().map_err(|e| ApiError::new(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let out = child.stdout.take().ok_or_else(|| ApiError::new(axum::http::StatusCode::INTERNAL_SERVER_ERROR, "no ffmpeg output"))?;
    let state = (child, out, permit);
    let body = futures_util::stream::unfold(state, |(child, mut out, permit)| async move {
        let mut buf = vec![0u8; 64 * 1024];
        match out.read(&mut buf).await {
            Ok(0) | Err(_) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok::<_, std::io::Error>(Bytes::from(buf)), (child, out, permit)))
            }
        }
    });
    let [(h1, v1), (h2, v2)] = headers;
    Ok(([(header::CACHE_CONTROL, "no-store".to_string()), (h1, v1), (h2, v2)], Body::from_stream(body)).into_response())
}

pub async fn audio(
    State(s): State<AppState>,
    c: Caller,
    Path((id, media)): Path<(String, String)>,
    Query(q): Query<PlayQuery>,
) -> ApiResult<Response> {
    c.require(Role::Viewer)?;
    let (item, src, track) = source(&s, &id, &media)?;
    if !item.probe.has_audio || item.kind == MediaKind::Image {
        return Err(ApiError::not_found("no sound in this media"));
    }
    let permit = slot().await?;
    let mut cmd = ffmpeg(&s, &src, q.at.max(0));
    cmd.args(["-map", &format!("0:a:{track}?"), "-vn", "-sn", "-dn", "-ac", "2", "-ar", &RATE.to_string(), "-f", "s16le", "pipe:1"]);
    stream(
        cmd,
        permit,
        [
            (header::CONTENT_TYPE, "application/octet-stream".into()),
            (header::HeaderName::from_static("x-lvx-pcm"), format!("s16le;rate={RATE};channels=2")),
        ],
    )
}

pub async fn video(
    State(s): State<AppState>,
    c: Caller,
    Path((id, media)): Path<(String, String)>,
    Query(q): Query<PlayQuery>,
) -> ApiResult<Response> {
    c.require(Role::Viewer)?;
    let (item, src, _) = source(&s, &id, &media)?;
    if item.probe.video.is_none() && item.kind != MediaKind::Image {
        return Err(ApiError::not_found("no picture in this media"));
    }
    let w = q.w.unwrap_or(640).clamp(64, 1280);
    let fps = q.fps.unwrap_or(12).clamp(1, 25);
    let permit = slot().await?;
    let mut cmd = ffmpeg(&s, &src, q.at.max(0));
    let vf = format!("fps={fps},scale={w}:-2");
    cmd.args([
        "-map",
        "0:v:0",
        "-an",
        "-sn",
        "-dn",
        "-vf",
        &vf,
        "-q:v",
        "5",
        "-pix_fmt",
        "yuvj420p",
        "-c:v",
        "mjpeg",
        "-f",
        "image2pipe",
        "pipe:1",
    ]);
    stream(
        cmd,
        permit,
        [(header::CONTENT_TYPE, "application/octet-stream".into()), (header::HeaderName::from_static("x-lvx-mjpeg"), format!("fps={fps}"))],
    )
}

/// The waveform of the sound (any file with sound, not only videos).
pub async fn waveform(State(s): State<AppState>, c: Caller, Path((id, media)): Path<(String, String)>) -> ApiResult<Response> {
    c.require(Role::Viewer)?;
    let (item, src, track) = source(&s, &id, &media)?;
    if !item.probe.has_audio {
        return Err(ApiError::not_found("no sound in this media"));
    }
    static SLOTS: OnceLock<Semaphore> = OnceLock::new();
    let _slot = SLOTS.get_or_init(|| Semaphore::new(1)).acquire().await.map_err(|_| ApiError::not_found("shutting down"))?;
    let filter = format!(
        "[0:a:{track}]aformat=channel_layouts=stereo,showwavespic=s=1600x160:split_channels=1:colors=0xf3bdc7:scale=sqrt:filter=peak:draw=full"
    );
    let mut cmd = lvx_media::process::command(&s.engine.app.ffmpeg.ffmpeg);
    cmd.args(["-v", "error", "-nostdin", "-i"])
        .arg(&src)
        .args(["-filter_complex", &filter, "-frames:v", "1", "-c:v", "png", "-f", "image2pipe", "pipe:1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let out = tokio::time::timeout(WAVE_TIMEOUT, cmd.output())
        .await
        .map_err(|_| ApiError::bad_request("waveform timed out"))?
        .map_err(|e| ApiError::bad_request(e.to_string()))?;
    if !out.status.success() || out.stdout.is_empty() {
        return Err(ApiError::bad_request("could not draw the waveform"));
    }
    Ok(([(header::CONTENT_TYPE, "image/png"), (header::CACHE_CONTROL, "max-age=300")], out.stdout).into_response())
}
