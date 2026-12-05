//! Fonts for graphics: families installed on the server and font files of
//! the channel (`channels/<id>/fonts/`), plus adding a font file and
//! downloading a family from Google Fonts.

use std::path::PathBuf;
use std::sync::OnceLock;

use axum::Json;
use axum::extract::{Path, Query, State};
use serde::Deserialize;
use serde_json::{Value, json};

use lvx_core::config::Role;
use lvx_core::project::paths;

use super::channel;
use crate::AppState;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};

/// Folder of a channel holding its font files.
const FONTS_DIR: &str = "fonts";
const FONT_EXT: &[&str] = &["ttf", "otf", "ttc"];

/// System families are scanned once (it takes a moment).
fn system_families() -> &'static Vec<String> {
    static FAMILIES: OnceLock<Vec<String>> = OnceLock::new();
    FAMILIES.get_or_init(|| lvx_gfx::fonts::FontStore::new(std::path::Path::new(".")).families())
}

fn is_font(p: &std::path::Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| FONT_EXT.contains(&e.to_ascii_lowercase().as_str()))
}

pub async fn list(State(s): State<AppState>, c: Caller, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    c.require(Role::Viewer)?;
    let h = channel(&s, &id)?;
    let dir = h.read(|d| d.dir.join(FONTS_DIR));
    let root = h.shared.root.clone();
    let (system, files, families) = tokio::task::spawn_blocking(move || {
        let mut files: Vec<String> = std::fs::read_dir(&dir)
            .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| is_font(p)).map(|p| paths::to_stored(&root, &p)).collect())
            .unwrap_or_default();
        files.sort();
        // families of the font files in sub-folders (Google Fonts downloads)
        let families = lvx_gfx::fonts::families_in(&dir.join(lvx_engine::google_fonts::DIR));
        (system_families().clone(), files, families)
    })
    .await
    .map_err(|e| ApiError::bad_request(e.to_string()))?;
    Ok(Json(json!({ "system": system, "files": files, "families": families })))
}

#[derive(Deserialize)]
pub struct AddFont {
    /// Font file on the server.
    pub path: String,
}

/// Copy a font file into the channel; returns the stored path to use in
/// a text style.
pub async fn add(State(s): State<AppState>, c: Caller, Path(id): Path<String>, Json(b): Json<AddFont>) -> ApiResult<Json<Value>> {
    c.require(Role::Operator)?;
    let src = PathBuf::from(b.path.trim());
    if !is_font(&src) {
        return Err(ApiError::bad_request("not a font file (.ttf, .otf, .ttc)"));
    }
    let h = channel(&s, &id)?;
    let dir = h.read(|d| d.dir.join(FONTS_DIR));
    let root = h.shared.root.clone();
    let stored = tokio::task::spawn_blocking(move || -> Result<String, String> {
        let data = std::fs::read(&src).map_err(|e| format!("{}: {e}", src.display()))?;
        let name = src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "font.ttf".into());
        store_font(&root, &dir, &name, &data)
    })
    .await
    .map_err(|e| ApiError::bad_request(e.to_string()))?
    .map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "path": stored })))
}

/// The channel's font folder.
pub(crate) fn fonts_dir(channel_dir: &std::path::Path) -> PathBuf {
    channel_dir.join(FONTS_DIR)
}

/// Save font `data` named `name` into the channel's font folder `dir`;
/// returns the stored path (blocking).
pub(crate) fn store_font(root: &std::path::Path, dir: &std::path::Path, name: &str, data: &[u8]) -> Result<String, String> {
    if !is_font(std::path::Path::new(name)) {
        return Err("not a font file (.ttf, .otf, .ttc)".into());
    }
    if !lvx_gfx::fonts::is_usable(data) {
        return Err(format!("{name}: not a usable font"));
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let target = crate::upload::unique_target(dir, name, data);
    std::fs::write(&target, data).map_err(|e| format!("{}: {e}", target.display()))?;
    Ok(paths::to_stored(root, &target))
}

#[derive(Deserialize)]
pub struct GoogleQuery {
    #[serde(default)]
    pub q: String,
    /// Only families with Cyrillic letters.
    #[serde(default)]
    pub cyrillic: bool,
}

/// `GET /fonts/google?q=rob&cyrillic=true`: Google Fonts families, most
/// popular first (the catalogue is fetched by the server, once a day).
pub async fn google_search(c: Caller, Query(q): Query<GoogleQuery>) -> ApiResult<Json<Value>> {
    c.require(Role::Viewer)?;
    let list = tokio::task::spawn_blocking(move || lvx_engine::google_fonts::search(&q.q, q.cyrillic, 200))
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?
        .map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "families": list })))
}

#[derive(Deserialize)]
pub struct GoogleFont {
    pub family: String,
}

/// `POST /channels/{id}/fonts/google {"family": "Roboto"}`: download the
/// family into the channel's font folder; text styles then use it by name.
pub async fn google_download(
    State(s): State<AppState>,
    c: Caller,
    Path(id): Path<String>,
    Json(b): Json<GoogleFont>,
) -> ApiResult<Json<Value>> {
    c.require(Role::Operator)?;
    let h = channel(&s, &id)?;
    let dir = h.read(|d| d.dir.join(FONTS_DIR));
    let family = b.family.clone();
    let files = tokio::task::spawn_blocking(move || lvx_engine::google_fonts::download(&family, &dir))
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?
        .map_err(ApiError::bad_request)?;
    tracing::info!(channel = %id, family = %b.family, files = files.len(), "Google font downloaded");
    Ok(Json(json!({ "family": b.family.trim(), "files": files.len() })))
}
