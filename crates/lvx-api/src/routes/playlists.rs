//! Playlist endpoints.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::header;
use axum::response::IntoResponse;
use serde::Deserialize;

use lvx_core::CoreError;
use lvx_core::config::Role;
use lvx_core::playlist::{Playlist, PlaylistEntry};
use lvx_core::project::m3u;

use super::channel;
use crate::AppState;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};

#[derive(serde::Serialize)]
pub struct PlaylistSummary {
    pub id: String,
    pub name: String,
    pub entries: usize,
    pub duration_ms: i64,
    #[serde(rename = "loop")]
    pub looped: bool,
    pub shuffle: bool,
    /// Smart playlist: `entries` / `duration_ms` count the media matching now.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub smart: bool,
}

pub async fn list(State(s): State<AppState>, c: Caller, Path(id): Path<String>) -> ApiResult<Json<Vec<PlaylistSummary>>> {
    c.require(Role::Viewer)?;
    Ok(Json(channel(&s, &id)?.read(|d| {
        let hist = d.playlists.iter().any(|p| p.smart.is_some()).then(|| lvx_engine::library::smart::history(d));
        let now = chrono::Local::now().naive_local();
        d.playlists
            .iter()
            .map(|p| match (&p.smart, &hist) {
                (Some(_), Some(h)) => std::borrow::Cow::Owned(lvx_core::smart::expand(p, &d.library, now, h)),
                _ => std::borrow::Cow::Borrowed(p),
            })
            .map(|p| PlaylistSummary {
                id: p.id.clone(),
                name: p.name.clone(),
                entries: p.entries.len(),
                duration_ms: p.total_duration(&d.library),
                looped: p.looped,
                shuffle: p.shuffle,
                smart: p.smart.is_some(),
            })
            .collect()
    })))
}

pub async fn get_one(State(s): State<AppState>, c: Caller, Path((id, pl)): Path<(String, String)>) -> ApiResult<Json<Playlist>> {
    c.require(Role::Viewer)?;
    channel(&s, &id)?.read(|d| d.playlist(&pl).cloned()).map(Json).ok_or_else(|| ApiError::not_found(format!("playlist '{pl}'")))
}

fn check_media(d: &lvx_core::project::ChannelData, p: &Playlist) -> lvx_core::Result<()> {
    match p.entries.iter().find(|e| !d.library.contains(&e.media)) {
        Some(e) => Err(CoreError::Invalid(format!("unknown media '{}'", e.media))),
        None => Ok(()),
    }
}

pub async fn create(State(s): State<AppState>, c: Caller, Path(id): Path<String>, Json(p): Json<Playlist>) -> ApiResult<Json<Playlist>> {
    c.require(Role::Operator)?;
    let out = p.clone();
    channel(&s, &id)?
        .modify(move |d| {
            lvx_core::playlist::check_id(&p.id)?;
            if d.playlist(&p.id).is_some() {
                return Err(CoreError::Invalid(format!("playlist '{}' exists", p.id)).into());
            }
            check_media(d, &p)?;
            d.playlists.push(p);
            Ok(())
        })
        .await?;
    Ok(Json(out))
}

pub async fn replace(
    State(s): State<AppState>,
    c: Caller,
    Path((id, pl)): Path<(String, String)>,
    Json(mut p): Json<Playlist>,
) -> ApiResult<Json<Playlist>> {
    c.require(Role::Operator)?;
    p.id = pl.clone();
    let out = p.clone();
    channel(&s, &id)?
        .modify(move |d| {
            if d.playlist(&pl).is_none() {
                lvx_core::playlist::check_id(&pl)?;
            }
            check_media(d, &p)?;
            match d.playlist_mut(&pl) {
                Some(x) => *x = p,
                None => d.playlists.push(p),
            }
            Ok(())
        })
        .await?;
    Ok(Json(out))
}

pub async fn remove(State(s): State<AppState>, c: Caller, Path((id, pl)): Path<(String, String)>) -> ApiResult<Json<serde_json::Value>> {
    c.require(Role::Operator)?;
    channel(&s, &id)?
        .modify(move |d| {
            let before = d.playlists.len();
            d.playlists.retain(|p| p.id != pl);
            if d.playlists.len() == before {
                return Err(CoreError::NotFound(format!("playlist '{pl}'")).into());
            }
            Ok(())
        })
        .await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct AddEntry {
    pub media: String,
    /// Insert position (default: end).
    pub index: Option<usize>,
    #[serde(default)]
    pub pinned: bool,
}

pub async fn add_entry(
    State(s): State<AppState>,
    c: Caller,
    Path((id, pl)): Path<(String, String)>,
    Json(b): Json<AddEntry>,
) -> ApiResult<Json<Playlist>> {
    c.require(Role::Operator)?;
    let p = channel(&s, &id)?
        .modify(move |d| {
            if !d.library.contains(&b.media) {
                return Err(CoreError::Invalid(format!("unknown media '{}'", b.media)).into());
            }
            let p = d.playlist_mut(&pl).ok_or_else(|| CoreError::NotFound(format!("playlist '{pl}'")))?;
            let mut e = PlaylistEntry::new(b.media);
            e.pinned = b.pinned;
            let idx = b.index.unwrap_or(p.entries.len()).min(p.entries.len());
            p.entries.insert(idx, e);
            Ok(p.clone())
        })
        .await?;
    Ok(Json(p))
}

pub async fn remove_entry(
    State(s): State<AppState>,
    c: Caller,
    Path((id, pl, idx)): Path<(String, String, usize)>,
) -> ApiResult<Json<Playlist>> {
    c.require(Role::Operator)?;
    let p = channel(&s, &id)?
        .modify(move |d| {
            let p = d.playlist_mut(&pl).ok_or_else(|| CoreError::NotFound(format!("playlist '{pl}'")))?;
            if idx >= p.entries.len() {
                return Err(CoreError::Invalid(format!("index {idx} out of range")).into());
            }
            p.entries.remove(idx);
            Ok(p.clone())
        })
        .await?;
    Ok(Json(p))
}

#[derive(Deserialize)]
pub struct MoveBody {
    pub from: usize,
    pub to: usize,
}

pub async fn move_entry(
    State(s): State<AppState>,
    c: Caller,
    Path((id, pl)): Path<(String, String)>,
    Json(b): Json<MoveBody>,
) -> ApiResult<Json<Playlist>> {
    c.require(Role::Operator)?;
    let p = channel(&s, &id)?
        .modify(move |d| {
            let p = d.playlist_mut(&pl).ok_or_else(|| CoreError::NotFound(format!("playlist '{pl}'")))?;
            if !p.move_entry(b.from, b.to) {
                return Err(CoreError::Invalid("index out of range".into()).into());
            }
            Ok(p.clone())
        })
        .await?;
    Ok(Json(p))
}

pub async fn export_m3u(State(s): State<AppState>, c: Caller, Path((id, pl)): Path<(String, String)>) -> ApiResult<impl IntoResponse> {
    c.require(Role::Viewer)?;
    let text = channel(&s, &id)?
        .read(|d| d.playlist(&pl).map(|p| m3u::export(&lvx_engine::library::smart::expanded(d, p), &d.library)))
        .ok_or_else(|| ApiError::not_found(format!("playlist '{pl}'")))?;
    Ok(([(header::CONTENT_TYPE, "audio/x-mpegurl")], text))
}

/// Body: M3U text. Entries are matched to library items by path.
pub async fn import_m3u(
    State(s): State<AppState>,
    c: Caller,
    Path((id, pl)): Path<(String, String)>,
    body: String,
) -> ApiResult<Json<serde_json::Value>> {
    c.require(Role::Operator)?;
    let entries = m3u::parse(&body);
    let (missing, count) = channel(&s, &id)?
        .modify(move |d| {
            if d.playlist(&pl).is_none() {
                lvx_core::playlist::check_id(&pl)?;
            }
            let (p, missing) = m3u::to_playlist(&pl, &entries, &d.library);
            let n = p.entries.len();
            match d.playlist_mut(&pl) {
                Some(x) => x.entries = p.entries,
                None => d.playlists.push(p),
            }
            Ok((missing, n))
        })
        .await?;
    Ok(Json(serde_json::json!({ "entries": count, "not_in_library": missing })))
}

#[derive(serde::Serialize)]
pub struct SmartMatch {
    pub id: String,
    pub title: String,
    pub kind: lvx_core::media::MediaKind,
    pub duration_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub added_at: Option<lvx_core::WallTime>,
}

#[derive(serde::Serialize)]
pub struct SmartPreview {
    pub count: usize,
    pub duration_ms: i64,
    pub items: Vec<SmartMatch>,
}

fn preview_of(d: &lvx_core::project::ChannelData, q: &lvx_core::smart::SmartQuery) -> SmartPreview {
    let found = lvx_engine::library::smart::matching(d, q);
    SmartPreview {
        count: found.len(),
        duration_ms: found.iter().map(|m| m.play_duration()).sum(),
        items: found
            .into_iter()
            .take(500)
            .map(|m| SmartMatch {
                id: m.id.clone(),
                title: m.title.clone(),
                kind: m.kind,
                duration_ms: m.play_duration(),
                category: m.category.clone(),
                added_at: m.added_at,
            })
            .collect(),
    }
}

/// Media a saved smart playlist takes now (first 500).
pub async fn preview(State(s): State<AppState>, c: Caller, Path((id, pl)): Path<(String, String)>) -> ApiResult<Json<SmartPreview>> {
    c.require(Role::Viewer)?;
    let h = channel(&s, &id)?;
    let out = tokio::task::spawn_blocking(move || h.read(|d| d.playlist(&pl).map(|p| p.smart.as_ref().map(|q| preview_of(d, q)))))
        .await
        .map_err(|e| ApiError::new(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    match out {
        Some(Some(p)) => Ok(Json(p)),
        Some(None) => Err(ApiError::bad_request("not a smart playlist")),
        None => Err(ApiError::not_found("playlist")),
    }
}

/// Media a draft query would take (the create / edit dialog).
pub async fn preview_query(
    State(s): State<AppState>,
    c: Caller,
    Path(id): Path<String>,
    Json(q): Json<lvx_core::smart::SmartQuery>,
) -> ApiResult<Json<SmartPreview>> {
    c.require(Role::Viewer)?;
    let h = channel(&s, &id)?;
    let out = tokio::task::spawn_blocking(move || h.read(|d| preview_of(d, &q)))
        .await
        .map_err(|e| ApiError::new(axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    Ok(Json(out))
}
