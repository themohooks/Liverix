//! Files on the server for remote operators: browsing folders (admin,
//! inside the allowed roots), downloading exported archives, and graphics
//! templates shared by everyone who works with the server.

use std::path::{Component, Path as FsPath, PathBuf};

use axum::Json;
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use lvx_core::config::Role;

use crate::AppState;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};

/// Exported archives waiting to be downloaded (under the project root).
pub const EXPORTS_DIR: &str = "cache/exports";
/// Shared graphics templates (under the project root).
pub const TEMPLATES_DIR: &str = "templates/graphics";
/// Finished exports are kept this long.
const EXPORT_KEEP: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

fn roots(s: &AppState) -> Vec<PathBuf> {
    let root = &s.engine.project_root;
    let list: Vec<PathBuf> = if s.api.browse_roots.is_empty() {
        vec![root.clone()]
    } else {
        s.api.browse_roots.iter().map(|r| lvx_core::project::paths::resolve(root, r)).collect()
    };
    list.into_iter().map(|p| std::fs::canonicalize(&p).unwrap_or(p)).collect()
}

/// `path` resolved, if it lies inside one of the roots.
fn inside(roots: &[PathBuf], path: &str) -> Option<PathBuf> {
    let p = std::fs::canonicalize(path.trim()).ok()?;
    roots.iter().any(|r| p.starts_with(r)).then_some(p)
}

#[derive(Deserialize)]
pub struct ListQuery {
    /// Folder to list; empty: the roots.
    #[serde(default)]
    pub path: String,
}

#[derive(Serialize)]
struct Entry {
    name: String,
    path: String,
    dir: bool,
    size: u64,
    /// Seconds since 1970.
    modified: u64,
}

fn entry(p: &FsPath, name: String) -> Entry {
    let meta = std::fs::metadata(p).ok();
    Entry {
        name,
        path: p.to_string_lossy().into_owned(),
        dir: meta.as_ref().is_some_and(|m| m.is_dir()),
        size: meta.as_ref().filter(|m| m.is_file()).map(|m| m.len()).unwrap_or(0),
        modified: meta
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0),
    }
}

/// `GET /fs/list?path=…`: the contents of a server folder (admin); folders
/// first, by name. Without `path`: the roots that may be browsed.
pub async fn list(State(s): State<AppState>, c: Caller, Query(q): Query<ListQuery>) -> ApiResult<Json<Value>> {
    c.require(Role::Admin)?;
    let roots = roots(&s);
    if q.path.trim().is_empty() {
        let entries: Vec<Entry> = roots.iter().map(|r| entry(r, r.to_string_lossy().into_owned())).collect();
        return Ok(Json(json!({ "path": "", "parent": null, "entries": entries })));
    }
    let dir = inside(&roots, &q.path).ok_or_else(|| ApiError::forbidden("the folder is outside the allowed roots"))?;
    let listed = dir.clone();
    let mut entries = tokio::task::spawn_blocking(move || -> std::io::Result<Vec<Entry>> {
        Ok(std::fs::read_dir(&listed)?
            .flatten()
            .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
            .map(|e| entry(&e.path(), e.file_name().to_string_lossy().into_owned()))
            .collect())
    })
    .await
    .map_err(|e| ApiError::bad_request(e.to_string()))?
    .map_err(|e| ApiError::bad_request(format!("{}: {e}", dir.display())))?;
    entries.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    let parent = dir.parent().filter(|p| roots.iter().any(|r| p.starts_with(r))).map(|p| p.to_string_lossy().into_owned());
    Ok(Json(json!({ "path": dir.to_string_lossy(), "parent": parent, "entries": entries })))
}

#[derive(Deserialize)]
pub struct MkdirBody {
    /// Existing folder inside the roots.
    pub parent: String,
    pub name: String,
}

/// `POST /fs/mkdir {"parent", "name"}`: create a folder (admin).
pub async fn mkdir(State(s): State<AppState>, c: Caller, Json(b): Json<MkdirBody>) -> ApiResult<Json<Value>> {
    c.require(Role::Admin)?;
    let parent = inside(&roots(&s), &b.parent).ok_or_else(|| ApiError::forbidden("the folder is outside the allowed roots"))?;
    let name = crate::upload::safe_name(&b.name);
    let dir = parent.join(name);
    std::fs::create_dir_all(&dir).map_err(|e| ApiError::bad_request(format!("{}: {e}", dir.display())))?;
    Ok(Json(json!({ "path": dir.to_string_lossy() })))
}

/// Where an export for download is written; old ones are removed.
pub fn export_target(root: &FsPath, channel: &str) -> PathBuf {
    let dir = root.join(EXPORTS_DIR);
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > EXPORT_KEEP);
            if old {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    dir.join(format!("{}-{stamp}.zip", crate::upload::safe_name(channel)))
}

/// A plain file name (no folders).
fn plain(name: &str) -> Option<&str> {
    let mut c = FsPath::new(name).components();
    match (c.next(), c.next()) {
        (Some(Component::Normal(_)), None) => Some(name),
        _ => None,
    }
}

/// `GET /downloads/{file}`: an exported archive (admin), streamed.
pub async fn download(State(s): State<AppState>, c: Caller, Path(file): Path<String>) -> ApiResult<Response> {
    c.require(Role::Admin)?;
    let name = plain(&file).ok_or_else(|| ApiError::not_found("no such download"))?;
    send_file(&s.engine.project_root.join(EXPORTS_DIR).join(name), "application/zip").await
}

/// `Content-Disposition` of a file; a name beyond ASCII goes in the
/// extended form (RFC 6266).
fn disposition(name: &str) -> String {
    if name.is_ascii() {
        return format!("attachment; filename=\"{name}\"");
    }
    let mut enc = String::new();
    for b in name.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => enc.push(b as char),
            _ => enc.push_str(&format!("%{b:02X}")),
        }
    }
    let plain: String = name.chars().map(|c| if c.is_ascii() { c } else { '_' }).collect();
    format!("attachment; filename=\"{plain}\"; filename*=UTF-8''{enc}")
}

/// The whole file, streamed, to be saved under its own name.
pub async fn send_file(path: &FsPath, mime: &'static str) -> ApiResult<Response> {
    let f = tokio::fs::File::open(path).await.map_err(|_| ApiError::not_found("no such download"))?;
    let len = f.metadata().await.map(|m| m.len()).unwrap_or(0);
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    Ok((
        [
            (header::CONTENT_TYPE, mime.to_string()),
            (header::CONTENT_LENGTH, len.to_string()),
            (header::CONTENT_DISPOSITION, disposition(&name)),
        ],
        stream(f),
    )
        .into_response())
}

/// The rest of an open file as a response body.
pub fn stream(f: tokio::fs::File) -> Body {
    Body::from_stream(futures_util::stream::unfold(f, |mut f| async move {
        use tokio::io::AsyncReadExt;
        let mut buf = vec![0u8; 256 * 1024];
        match f.read(&mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok::<Bytes, std::io::Error>(Bytes::from(buf)), f))
            }
            Err(e) => Some((Err(e), f)),
        }
    }))
}

fn templates_dir(s: &AppState) -> PathBuf {
    s.engine.project_root.join(TEMPLATES_DIR)
}

fn template_file(s: &AppState, name: &str) -> ApiResult<PathBuf> {
    let safe = crate::upload::safe_name(name);
    if safe != name.trim() || safe.is_empty() {
        return Err(ApiError::bad_request("bad template name"));
    }
    Ok(templates_dir(s).join(format!("{safe}.json")))
}

/// `GET /graphics/templates`: `[{"name", "data"}]`, by name.
pub async fn templates(State(s): State<AppState>, c: Caller) -> ApiResult<Json<Value>> {
    c.require(Role::Viewer)?;
    let dir = templates_dir(&s);
    let mut list: Vec<(String, Value)> = std::fs::read_dir(&dir)
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    let p = e.path();
                    let name = p.file_stem()?.to_string_lossy().into_owned();
                    (p.extension()? == "json").then_some(())?;
                    let data = serde_json::from_slice(&std::fs::read(&p).ok()?).ok()?;
                    Some((name, data))
                })
                .collect()
        })
        .unwrap_or_default();
    list.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
    Ok(Json(Value::Array(list.into_iter().map(|(name, data)| json!({ "name": name, "data": data })).collect())))
}

/// `PUT /graphics/templates/{name}` with any JSON.
pub async fn put_template(State(s): State<AppState>, c: Caller, Path(name): Path<String>, Json(v): Json<Value>) -> ApiResult<Json<Value>> {
    c.require(Role::Operator)?;
    let file = template_file(&s, &name)?;
    if let Some(d) = file.parent() {
        std::fs::create_dir_all(d).map_err(|e| ApiError::bad_request(e.to_string()))?;
    }
    let text = serde_json::to_vec_pretty(&v).map_err(|e| ApiError::bad_request(e.to_string()))?;
    lvx_core::project::files::write_atomic(&file, &text).map_err(|e| ApiError::bad_request(e.to_string()))?;
    Ok(Json(json!({ "ok": true })))
}

/// `DELETE /graphics/templates/{name}`.
pub async fn delete_template(State(s): State<AppState>, c: Caller, Path(name): Path<String>) -> ApiResult<Json<Value>> {
    c.require(Role::Operator)?;
    let file = template_file(&s, &name)?;
    std::fs::remove_file(&file).map_err(|_| ApiError::not_found(format!("template '{name}'")))?;
    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_download_keeps_its_name() {
        assert_eq!(disposition("a b.mp4"), "attachment; filename=\"a b.mp4\"");
        assert_eq!(disposition("я.mp4"), "attachment; filename=\"_.mp4\"; filename*=UTF-8''%D1%8F.mp4");
    }

    #[test]
    fn plain_names_only() {
        assert_eq!(plain("a.zip"), Some("a.zip"));
        assert_eq!(plain("../a.zip"), None);
        assert_eq!(plain("x/a.zip"), None);
        assert_eq!(plain(""), None);
    }
}
