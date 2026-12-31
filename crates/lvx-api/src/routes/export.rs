//! Video files: saved videos made of a playlist with graphics over it, and
//! any stretch of the air. Both are background jobs (`render_video`,
//! `export_air`) that write into the channel's `exports` folder; the
//! result is `{"file", "path", "media", "warnings"}`.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use lvx_core::config::Role;
use lvx_core::project::ChannelData;
use lvx_core::rundown::Origin;
use lvx_core::validate::{Report, Severity, validate_channel};
use lvx_core::video::VideoProject;
use lvx_core::{CoreError, WallTime};
use lvx_engine::ChannelHandle;
use lvx_engine::export::{self, ExportFile, air::AirRequest, air::Preview};

use super::channel;
use crate::AppState;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};

fn saved(h: &ChannelHandle, video: &str) -> ApiResult<VideoProject> {
    h.read(|d| d.video(video).cloned()).ok_or_else(|| ApiError::not_found(format!("video '{video}'")))
}

/// `GET /channels/{id}/videos`.
pub async fn list(State(s): State<AppState>, c: Caller, Path(id): Path<String>) -> ApiResult<Json<Vec<VideoProject>>> {
    c.require(Role::Viewer)?;
    Ok(Json(channel(&s, &id)?.read(|d| d.videos.clone())))
}

pub async fn get_one(State(s): State<AppState>, c: Caller, Path((id, video)): Path<(String, String)>) -> ApiResult<Json<VideoProject>> {
    c.require(Role::Viewer)?;
    Ok(Json(saved(&channel(&s, &id)?, &video)?))
}

/// Errors the change brings in; the ones already there do not count.
fn new_errors(before: &Report, after: &Report) -> Option<String> {
    let new: Vec<String> = after
        .issues
        .iter()
        .filter(|i| i.severity == Severity::Error && !before.issues.contains(i))
        .map(|i| format!("{}: {}", i.location, i.message))
        .collect();
    (!new.is_empty()).then(|| new.join("; "))
}

/// Copy the files of its graphics into the channel folder and store it.
async fn store(
    h: ChannelHandle,
    mut v: VideoProject,
    put: impl FnOnce(&mut ChannelData, VideoProject) -> lvx_core::Result<()>,
) -> ApiResult<Json<VideoProject>> {
    let (root, dir) = (h.shared.root.clone(), h.read(|d| d.dir.clone()));
    let v = tokio::task::spawn_blocking(move || {
        lvx_engine::channel::assets::adopt_graphics(&root, &dir, &mut v.graphics);
        v
    })
    .await
    .map_err(|e| ApiError::bad_request(e.to_string()))?;
    let out = v.clone();
    h.modify(move |d| {
        // checked on a copy: a refused change leaves nothing behind
        let mut copy = d.clone();
        put(&mut copy, v)?;
        if let Some(e) = new_errors(&validate_channel(d), &validate_channel(&copy)) {
            return Err(CoreError::Invalid(e).into());
        }
        *d = copy;
        Ok(())
    })
    .await?;
    Ok(Json(out))
}

/// `POST /channels/{id}/videos`.
pub async fn create(
    State(s): State<AppState>,
    c: Caller,
    Path(id): Path<String>,
    Json(v): Json<VideoProject>,
) -> ApiResult<Json<VideoProject>> {
    c.require(Role::Operator)?;
    store(channel(&s, &id)?, v, |d, v| {
        if d.video(&v.id).is_some() {
            return Err(CoreError::Invalid(format!("video '{}' exists", v.id)));
        }
        d.videos.push(v);
        Ok(())
    })
    .await
}

pub async fn replace(
    State(s): State<AppState>,
    c: Caller,
    Path((id, video)): Path<(String, String)>,
    Json(mut v): Json<VideoProject>,
) -> ApiResult<Json<VideoProject>> {
    c.require(Role::Operator)?;
    v.id = video;
    store(channel(&s, &id)?, v, |d, v| {
        match d.videos.iter_mut().find(|x| x.id == v.id) {
            Some(x) => *x = v,
            None => d.videos.push(v),
        }
        Ok(())
    })
    .await
}

pub async fn remove(State(s): State<AppState>, c: Caller, Path((id, video)): Path<(String, String)>) -> ApiResult<Json<Value>> {
    c.require(Role::Operator)?;
    channel(&s, &id)?
        .modify(move |d| {
            let before = d.videos.len();
            d.videos.retain(|v| v.id != video);
            if d.videos.len() == before {
                return Err(CoreError::NotFound(format!("video '{video}'")).into());
            }
            Ok(())
        })
        .await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Serialize)]
pub struct PlanLine {
    pub media: String,
    pub title: String,
    /// `main`: of the playlist; else what a rule put there.
    pub origin: Origin,
    pub at_ms: i64,
    pub duration_ms: i64,
}

#[derive(Serialize)]
pub struct VideoPlan {
    pub start: WallTime,
    pub duration_ms: i64,
    pub items: Vec<PlanLine>,
    pub warnings: Vec<String>,
}

fn plan_of(h: &ChannelHandle, v: &VideoProject) -> ApiResult<Json<VideoPlan>> {
    let start = v.start_at(chrono::Local::now().naive_local());
    let r = h.read(|d| v.plan(d, start))?;
    let items: Vec<PlanLine> = r
        .items
        .into_iter()
        .map(|i| PlanLine {
            at_ms: lvx_core::diff_ms(i.start, start),
            duration_ms: i.duration_ms,
            origin: i.origin,
            media: i.media,
            title: i.title,
        })
        .collect();
    let duration_ms = items.last().map_or(0, |i| i.at_ms + i.duration_ms);
    Ok(Json(VideoPlan { start, duration_ms, items, warnings: r.warnings.into_iter().map(|w| w.message).collect() }))
}

/// `GET …/videos/{video}/plan`: what the video is made of now.
pub async fn plan(State(s): State<AppState>, c: Caller, Path((id, video)): Path<(String, String)>) -> ApiResult<Json<VideoPlan>> {
    c.require(Role::Viewer)?;
    let h = channel(&s, &id)?;
    plan_of(&h, &saved(&h, &video)?)
}

/// The project of a request made with changes not saved yet.
fn draft(mut v: VideoProject, video: String) -> ApiResult<VideoProject> {
    v.id = video;
    v.check()?;
    Ok(v)
}

/// `POST …/videos/{video}/plan`: the same for the project in the body.
pub async fn plan_draft(
    State(s): State<AppState>,
    c: Caller,
    Path((id, video)): Path<(String, String)>,
    Json(v): Json<VideoProject>,
) -> ApiResult<Json<VideoPlan>> {
    c.require(Role::Operator)?;
    plan_of(&channel(&s, &id)?, &draft(v, video)?)
}

#[derive(Deserialize)]
pub struct FrameQuery {
    /// Moment of the video, ms.
    #[serde(default)]
    pub at: i64,
    pub w: Option<u32>,
}

async fn frame_of(h: &ChannelHandle, v: &VideoProject, q: FrameQuery) -> ApiResult<Response> {
    let jpg = export::video::frame(h, v, q.at, q.w.unwrap_or(960).clamp(32, 1920)).await.map_err(ApiError::bad_request)?;
    Ok(([(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, "no-store")], jpg).into_response())
}

/// `GET …/videos/{video}/frame.jpg?at=&w=`: the picture with its graphics.
pub async fn frame(
    State(s): State<AppState>,
    c: Caller,
    Path((id, video)): Path<(String, String)>,
    Query(q): Query<FrameQuery>,
) -> ApiResult<Response> {
    c.require(Role::Viewer)?;
    let h = channel(&s, &id)?;
    let v = saved(&h, &video)?;
    frame_of(&h, &v, q).await
}

/// `POST …/videos/{video}/frame.jpg?at=&w=`: the same for the project in
/// the body.
pub async fn frame_draft(
    State(s): State<AppState>,
    c: Caller,
    Path((id, video)): Path<(String, String)>,
    Query(q): Query<FrameQuery>,
    Json(v): Json<VideoProject>,
) -> ApiResult<Response> {
    c.require(Role::Operator)?;
    frame_of(&channel(&s, &id)?, &draft(v, video)?, q).await
}

/// `POST …/videos/{video}/render` → `{"job"}`.
pub async fn render(State(s): State<AppState>, c: Caller, Path((id, video)): Path<(String, String)>) -> ApiResult<Json<Value>> {
    c.require(Role::Operator)?;
    let h = channel(&s, &id)?;
    let v = saved(&h, &video)?;
    // say at once what cannot be made
    h.read(|d| v.plan(d, v.start_at(chrono::Local::now().naive_local())))?;
    let title = format!("Видеоролик: {}", if v.name.trim().is_empty() { &v.id } else { &v.name });
    let job = s.engine.jobs.spawn("render_video", &title, Some(&id), move |ctl| export::video::run(h, v, ctl));
    Ok(Json(json!({ "job": job })))
}

/// `POST /channels/{id}/export/air/preview`: where every part of the
/// stretch would come from.
pub async fn air_preview(
    State(s): State<AppState>,
    c: Caller,
    Path(id): Path<String>,
    Json(r): Json<AirRequest>,
) -> ApiResult<Json<Preview>> {
    c.require(Role::Viewer)?;
    r.check().map_err(ApiError::bad_request)?;
    Ok(Json(export::air::preview(&channel(&s, &id)?, &r).await.map_err(ApiError::bad_request)?))
}

/// `POST /channels/{id}/export/air` → `{"job"}`.
pub async fn air(State(s): State<AppState>, c: Caller, Path(id): Path<String>, Json(r): Json<AirRequest>) -> ApiResult<Json<Value>> {
    c.require(Role::Operator)?;
    let h = channel(&s, &id)?;
    r.check().map_err(ApiError::bad_request)?;
    let title = format!("Экспорт эфира: {} – {}", r.from.format("%d.%m %H:%M"), r.to.format("%d.%m %H:%M"));
    let job = s.engine.jobs.spawn("export_air", &title, Some(&id), move |ctl| export::air::run(h, r, ctl));
    Ok(Json(json!({ "job": job })))
}

/// `GET /channels/{id}/exports`: finished files, new ones first.
pub async fn files(State(s): State<AppState>, c: Caller, Path(id): Path<String>) -> ApiResult<Json<Vec<ExportFile>>> {
    c.require(Role::Viewer)?;
    Ok(Json(export::list(&channel(&s, &id)?.read(|d| d.dir.clone()))))
}

/// `GET /channels/{id}/exports/{file}`: the file itself.
pub async fn download(State(s): State<AppState>, c: Caller, Path((id, file)): Path<(String, String)>) -> ApiResult<Response> {
    c.require(Role::Viewer)?;
    let dir = channel(&s, &id)?.read(|d| d.dir.clone());
    let path = export::file(&dir, &file).ok_or_else(|| ApiError::not_found("no such download"))?;
    let mime = match path.extension().and_then(|e| e.to_str()) {
        Some("mp4") => "video/mp4",
        Some("mov") => "video/quicktime",
        _ => "video/x-matroska",
    };
    super::files::send_file(&path, mime).await
}

pub async fn delete_file(State(s): State<AppState>, c: Caller, Path((id, file)): Path<(String, String)>) -> ApiResult<Json<Value>> {
    c.require(Role::Operator)?;
    let h = channel(&s, &id)?;
    if h.read(|d| export::file(&d.dir, &file)).is_none() {
        return Err(ApiError::not_found("no such download"));
    }
    let root = h.shared.root.clone();
    h.read(|d| export::delete(d, &root, &file)).map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "ok": true })))
}
