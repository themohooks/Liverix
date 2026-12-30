//! Read-only status endpoints.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use lvx_core::config::{EpgMode, Role};
use lvx_core::rules::RuleSet;
use lvx_core::rundown::Rundown;
use lvx_core::schedule::ScheduleSet;
use lvx_engine::mirror::remote;
use lvx_engine::{ChannelHandle, ChannelStatus};

use super::channel;
use crate::AppState;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};

/// What this API offers beyond the first version, for clients that work
/// with older servers.
pub const FEATURES: &[&str] = &[
    "uploads",
    "fs_browse",
    "downloads",
    "templates",
    "revisions",
    "preview_resize",
    "epg",
    "smart_playlists",
    "watch_folders",
    "channel_mirror",
];

/// File in the project root keeping the server's id.
const SERVER_ID_FILE: &str = ".server_id";

/// A stable id of this project (generated on first use), so a client can
/// tell whether it talks to the program on its own computer.
fn server_id(root: &std::path::Path) -> String {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        let file = root.join(SERVER_ID_FILE);
        if let Ok(s) = std::fs::read_to_string(&file)
            && !s.trim().is_empty()
        {
            return s.trim().to_string();
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        if let Err(e) = std::fs::write(&file, &id) {
            tracing::warn!("{}: {e}", file.display());
        }
        id
    })
    .clone()
}

pub async fn version(State(s): State<AppState>) -> Json<serde_json::Value> {
    let mut features: Vec<&str> = FEATURES.to_vec();
    // operators sign in (`POST /auth/login`, served by the host of the API)
    if s.authority.is_some() {
        features.push("login");
    }
    Json(serde_json::json!({
        "name": "liverix",
        "version": env!("CARGO_PKG_VERSION"),
        "api": 1,
        "api_level": 2,
        "server_id": server_id(&s.engine.project_root),
        "features": features,
    }))
}

/// Application process-tree metrics and instrumented payload traffic.
pub async fn system(c: Caller) -> ApiResult<Json<lvx_engine::system::SystemInfo>> {
    c.require(Role::Viewer)?;
    let info = tokio::task::spawn_blocking(lvx_engine::system::snapshot)
        .await
        .map_err(|e| ApiError::new(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(info))
}

pub async fn channels(State(s): State<AppState>, c: Caller) -> ApiResult<Json<Vec<ListedChannel>>> {
    c.require(Role::Viewer)?;
    let list = s.engine.channels().into_iter().filter(|h| c.sees(h.id()));
    Ok(Json(list.map(|h| ListedChannel { remote: remote::load(&h.read(|d| d.state_dir())), status: h.status() }).collect()))
}

/// A channel in the list.
#[derive(serde::Serialize)]
pub struct ListedChannel {
    #[serde(flatten)]
    pub status: ChannelStatus,
    /// The server it was moved to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote: Option<remote::Remote>,
}

#[derive(Deserialize)]
pub struct NewChannel {
    pub id: String,
    #[serde(default)]
    pub name: String,
    /// Copy settings (video, encoder, …; not outputs) from this channel.
    #[serde(default)]
    pub copy_from: Option<String>,
    #[serde(default)]
    pub directory: Option<std::path::PathBuf>,
    /// Without the ready-made backgrounds: the content comes from another
    /// server (see [`super::mirror`]).
    #[serde(default)]
    pub empty: bool,
}

/// Create a channel while running (admin).
pub async fn create_channel(State(s): State<AppState>, c: Caller, Json(v): Json<NewChannel>) -> ApiResult<Json<ChannelStatus>> {
    c.require(Role::Admin)?;
    let h = s.engine.create_channel_at(v.id.trim(), &v.name, v.copy_from.as_deref().filter(|x| !x.is_empty()), v.directory.as_deref())?;
    // every channel comes with ready-made backgrounds (copied in the background)
    if !v.empty {
        lvx_engine::library::backgrounds::spawn(&s.engine, h.clone());
    }
    Ok(Json(h.status()))
}

#[derive(Deserialize)]
pub struct ChannelMeta {
    /// New display name (empty = unchanged).
    #[serde(default)]
    pub name: String,
    /// New id / folder name (empty = unchanged; channel must be stopped).
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub autostart: Option<bool>,
}

/// Rename a channel, change its id or autostart (admin).
pub async fn update_channel(
    State(s): State<AppState>,
    c: Caller,
    Path(id): Path<String>,
    Json(v): Json<ChannelMeta>,
) -> ApiResult<Json<ChannelStatus>> {
    c.require(Role::Admin)?;
    let h = s.engine.rename_channel(&id, &v.id, &v.name).await?;
    if let Some(a) = v.autostart {
        h.modify(move |d| {
            d.config.autostart = a;
            Ok(())
        })
        .await?;
    }
    Ok(Json(h.status()))
}

#[derive(Deserialize)]
pub struct Duplicate {
    pub id: String,
    #[serde(default)]
    pub name: String,
}

/// Copy a channel with all its content (admin).
pub async fn duplicate_channel(
    State(s): State<AppState>,
    c: Caller,
    Path(id): Path<String>,
    Json(v): Json<Duplicate>,
) -> ApiResult<Json<ChannelStatus>> {
    c.require(Role::Admin)?;
    let h = s.engine.duplicate_channel(&id, v.id.trim(), &v.name).await?;
    Ok(Json(h.status()))
}

#[derive(Deserialize)]
pub struct DeleteQuery {
    /// Erase the folder instead of moving it to `deleted/`.
    #[serde(default)]
    pub purge: bool,
}

/// Remove a channel (admin).
pub async fn delete_channel(
    State(s): State<AppState>,
    c: Caller,
    Path(id): Path<String>,
    Query(q): Query<DeleteQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    c.require(Role::Admin)?;
    let moved = s.engine.delete_channel(&id, q.purge).await?;
    Ok(Json(serde_json::json!({ "ok": true, "moved_to": moved.map(|p| p.to_string_lossy().into_owned()) })))
}

pub async fn status(State(s): State<AppState>, c: Caller, Path(id): Path<String>) -> ApiResult<Json<ChannelStatus>> {
    c.require(Role::Viewer)?;
    Ok(Json(channel(&s, &id)?.status()))
}

#[derive(Deserialize)]
pub struct RundownQuery {
    /// Limit number of items.
    pub limit: Option<usize>,
}

pub async fn rundown(
    State(s): State<AppState>,
    c: Caller,
    Path(id): Path<String>,
    Query(q): Query<RundownQuery>,
) -> ApiResult<Json<Rundown>> {
    c.require(Role::Viewer)?;
    let mut r = (*channel(&s, &id)?.rundown()).clone();
    if let Some(l) = q.limit {
        r.items.truncate(l);
    }
    Ok(Json(r))
}

#[derive(Deserialize)]
pub struct PreviewQuery {
    /// Largest width, px (the frame is never enlarged).
    pub w: Option<u32>,
    /// JPEG quality 10–95.
    pub q: Option<u8>,
}

pub async fn preview(State(s): State<AppState>, c: Caller, Path(id): Path<String>, Query(q): Query<PreviewQuery>) -> ApiResult<Response> {
    c.require(Role::Viewer)?;
    let frame = channel(&s, &id)?.preview().ok_or_else(|| ApiError::not_found("no preview frame yet"))?;
    let data = if q.w.is_some() || q.q.is_some() {
        let src = frame.to_vec();
        tokio::task::spawn_blocking(move || shrink_jpeg(&src, q.w, q.q).unwrap_or(src))
            .await
            .map_err(|e| ApiError::bad_request(e.to_string()))?
    } else {
        frame.to_vec()
    };
    Ok(([(header::CONTENT_TYPE, "image/jpeg"), (header::CACHE_CONTROL, "no-store")], data).into_response())
}

/// Re-encode a JPEG no wider than `width`, with `quality`.
fn shrink_jpeg(data: &[u8], width: Option<u32>, quality: Option<u8>) -> Option<Vec<u8>> {
    let mut img = image::load_from_memory_with_format(data, image::ImageFormat::Jpeg).ok()?;
    if let Some(w) = width.filter(|w| *w >= 16 && *w < img.width()) {
        let h = (img.height() as u64 * w as u64 / img.width() as u64).max(1) as u32;
        img = img.resize_exact(w, h, image::imageops::FilterType::Triangle);
    }
    let mut out = Vec::new();
    let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality.unwrap_or(80).clamp(10, 95));
    img.to_rgb8().write_with_encoder(enc).ok()?;
    Some(out)
}

#[derive(Deserialize)]
pub struct PlanQuery {
    /// Start (default: now), `YYYY-MM-DDTHH:MM:SS`.
    pub from: Option<lvx_core::WallTime>,
    /// Hours ahead (default 24, max 24*14).
    pub hours: Option<i64>,
}

/// Plan preview for an arbitrary window (independent of the live rundown).
pub async fn plan_preview(
    State(s): State<AppState>,
    c: Caller,
    Path(id): Path<String>,
    Query(q): Query<PlanQuery>,
) -> ApiResult<Json<Rundown>> {
    c.require(Role::Viewer)?;
    let h = channel(&s, &id)?;
    Ok(Json(plan_with(&h, q.from, q.hours, PlanDraft::default()).await))
}

/// The newest morning report of the nightly check (`null`: none yet).
pub async fn night_report(
    State(s): State<AppState>,
    c: Caller,
    Path(id): Path<String>,
) -> ApiResult<Json<Option<lvx_engine::night::Report>>> {
    c.require(Role::Viewer)?;
    let dir = channel(&s, &id)?.read(|d| d.dir.clone());
    Ok(Json(tokio::task::spawn_blocking(move || lvx_engine::night::latest(&dir)).await.unwrap_or_default()))
}

/// Run the nightly check now: library files and the next day's plan.
pub async fn night_check(State(s): State<AppState>, c: Caller, Path(id): Path<String>) -> ApiResult<Json<lvx_engine::night::Report>> {
    c.require(Role::Operator)?;
    let h = channel(&s, &id)?;
    Ok(Json(lvx_engine::night::run(&h).await))
}

/// Unsaved documents substituted for the stored ones when planning.
#[derive(Deserialize, Default)]
pub struct PlanDraft {
    #[serde(default)]
    pub rules: Option<RuleSet>,
    #[serde(default)]
    pub schedules: Option<ScheduleSet>,
}

#[derive(Deserialize)]
pub struct PlanBody {
    #[serde(default)]
    pub from: Option<lvx_core::WallTime>,
    #[serde(default)]
    pub hours: Option<i64>,
    #[serde(flatten)]
    pub draft: PlanDraft,
}

/// Plan preview with draft rules and/or schedules (nothing is stored), so
/// editors can check their changes before saving.
pub async fn plan_draft(State(s): State<AppState>, c: Caller, Path(id): Path<String>, Json(b): Json<PlanBody>) -> ApiResult<Json<Rundown>> {
    c.require(Role::Viewer)?;
    let h = channel(&s, &id)?;
    Ok(Json(plan_with(&h, b.from, b.hours, b.draft).await))
}

/// Plan `hours` from `from` (default: now, 24 h, max 14 days) on a blocking
/// thread so long windows do not stall the API.
async fn plan_with(h: &ChannelHandle, from: Option<lvx_core::WallTime>, hours: Option<i64>, draft: PlanDraft) -> Rundown {
    let from = from.unwrap_or_else(|| chrono::Local::now().naive_local());
    let hours = hours.unwrap_or(24).clamp(1, 24 * 14);
    let h = h.clone();
    let job = move || {
        h.read(|d| {
            let to = lvx_core::add_ms(from, hours * 3_600_000);
            lvx_engine::epg::plan_window(d, from, to, draft.schedules.as_ref(), draft.rules.as_ref())
        })
    };
    tokio::task::spawn_blocking(job).await.unwrap_or_default()
}

#[derive(Deserialize)]
pub struct EpgQuery {
    /// Days ahead (default: the channel setting, 1–14).
    pub days: Option<u32>,
    /// `xmltv` (default) or `json`.
    pub format: Option<String>,
    /// `blocks`, `items` or `auto` (default: the channel setting).
    pub mode: Option<EpgMode>,
}

/// Programme guide: today's aired programmes and the plan ahead.
pub async fn epg(State(s): State<AppState>, c: Caller, Path(id): Path<String>, Query(q): Query<EpgQuery>) -> ApiResult<Response> {
    c.require(Role::Viewer)?;
    let json = match q.format.as_deref().map(str::to_ascii_lowercase).as_deref() {
        None | Some("xmltv") | Some("xml") => false,
        Some("json") => true,
        Some(f) => return Err(ApiError::bad_request(format!("unknown format '{f}' (xmltv, json)"))),
    };
    Ok(epg_response(channel(&s, &id)?, q.days, q.mode, json).await)
}

/// Build the guide on a blocking thread.
pub async fn epg_response(h: ChannelHandle, days: Option<u32>, mode: Option<EpgMode>, json: bool) -> Response {
    let job = move || {
        h.read(|d| {
            let now = chrono::Local::now().naive_local();
            let progs = lvx_engine::epg::build(d, now, days.unwrap_or(d.config.epg.days), mode);
            lvx_engine::epg::render(d, &progs, json)
        })
    };
    let body = tokio::task::spawn_blocking(job).await.unwrap_or_default();
    let ctype = if json { "application/json" } else { "application/xml; charset=utf-8" };
    ([(header::CONTENT_TYPE, ctype), (header::CACHE_CONTROL, "no-store")], body).into_response()
}

pub async fn validate(State(s): State<AppState>, c: Caller, Path(id): Path<String>) -> ApiResult<Json<lvx_core::validate::Report>> {
    c.require(Role::Viewer)?;
    let h = channel(&s, &id)?;
    let root = h.shared.root.clone();
    Ok(Json(h.read(|d| lvx_core::validate::validate_channel_full(d, &root))))
}
