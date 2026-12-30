//! The mirror of a channel: what the application reads and writes to move a
//! channel to another server and to keep both sides in step (admin only,
//! see `lvx_engine::mirror`).
//!
//! * `GET /channels/{id}/mirror`: hashes of the documents, the files, clock, space
//! * `POST …/mirror/read {"keys": […]}`: the documents themselves
//! * `POST …/mirror/files {"paths": […]}`: is a file here, its size
//! * `PUT …/mirror {"changes": […]}`: write documents, all or none (409 when one changed)
//! * `GET …/mirror/file?path=&offset=`: a file, from an offset on
//! * files are received as uploads of the kind `mirror`
//! * `GET|PUT …/mirror/air`: the state of the air and the as-run log
//! * `GET|PUT|DELETE …/mirror/remote`: the server this channel airs from

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use lvx_core::config::Role;
use lvx_engine::ChannelHandle;
use lvx_engine::channel::status::RunState;
use lvx_engine::mirror::{self, Change, air::Air, remote};

use super::channel;
use crate::AppState;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};

/// Largest set of documents taken at once.
pub const MAX_BODY: usize = 256 * 1024 * 1024;

fn open(s: &AppState, c: &Caller, id: &str) -> ApiResult<ChannelHandle> {
    c.require(Role::Admin)?;
    channel(s, id)
}

/// Disk work, off the async threads.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> lvx_engine::Result<T> + Send + 'static) -> ApiResult<T> {
    Ok(tokio::task::spawn_blocking(f).await.map_err(|e| ApiError::bad_request(e.to_string()))??)
}

pub async fn manifest(State(s): State<AppState>, c: Caller, Path(id): Path<String>) -> ApiResult<Json<mirror::Manifest>> {
    let h = open(&s, &c, &id)?;
    Ok(Json(blocking(move || mirror::manifest(&h)).await?))
}

#[derive(Deserialize)]
pub struct Keys {
    pub keys: Vec<String>,
}

pub async fn read(State(s): State<AppState>, c: Caller, Path(id): Path<String>, Json(b): Json<Keys>) -> ApiResult<Json<mirror::Documents>> {
    let h = open(&s, &c, &id)?;
    Ok(Json(blocking(move || mirror::read(&h, &b.keys)).await?))
}

#[derive(Deserialize)]
pub struct Paths {
    pub paths: Vec<String>,
}

pub async fn files(
    State(s): State<AppState>,
    c: Caller,
    Path(id): Path<String>,
    Json(b): Json<Paths>,
) -> ApiResult<Json<Vec<mirror::FileEntry>>> {
    let h = open(&s, &c, &id)?;
    Ok(Json(blocking(move || mirror::files(&h, b.paths)).await?))
}

#[derive(Deserialize)]
pub struct Changes {
    pub changes: Vec<Change>,
}

pub async fn write(
    State(s): State<AppState>,
    c: Caller,
    Path(id): Path<String>,
    Json(b): Json<Changes>,
) -> ApiResult<Json<mirror::Applied>> {
    let h = open(&s, &c, &id)?;
    let rt = tokio::runtime::Handle::current();
    let done = blocking(move || rt.block_on(h.modify(|d| mirror::sections::apply(&h, d, b.changes)))).await?;
    Ok(Json(done))
}

#[derive(Deserialize)]
pub struct FileQuery {
    pub path: String,
    #[serde(default)]
    pub offset: u64,
}

pub async fn file(State(s): State<AppState>, c: Caller, Path(id): Path<String>, Query(q): Query<FileQuery>) -> ApiResult<Response> {
    use tokio::io::AsyncSeekExt;
    let h = open(&s, &c, &id)?;
    let path = blocking(move || mirror::content::find(&h.shared.root, &h.read(|d| d.clone()), &q.path)).await?;
    let gone = |e: std::io::Error| ApiError::not_found(format!("{}: {e}", path.display()));
    let mut f = tokio::fs::File::open(&path).await.map_err(gone)?;
    let len = f.metadata().await.map_err(gone)?.len();
    if q.offset > len {
        return Err(ApiError::bad_request(format!("the file is {len} bytes")));
    }
    f.seek(std::io::SeekFrom::Start(q.offset)).await.map_err(gone)?;
    let head = [(header::CONTENT_TYPE, "application/octet-stream".to_string()), (header::CONTENT_LENGTH, (len - q.offset).to_string())];
    Ok((head, super::files::stream(f)).into_response())
}

pub async fn get_air(State(s): State<AppState>, c: Caller, Path(id): Path<String>) -> ApiResult<Json<Air>> {
    let h = open(&s, &c, &id)?;
    Ok(Json(blocking(move || Ok(mirror::air::read(&h.read(|d| d.clone())))).await?))
}

pub async fn put_air(State(s): State<AppState>, c: Caller, Path(id): Path<String>, Json(b): Json<Air>) -> ApiResult<Json<Value>> {
    open(&s, &c, &id)?;
    s.engine.adopt_air(&id, b).await?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn get_remote(State(s): State<AppState>, c: Caller, Path(id): Path<String>) -> ApiResult<Json<Option<remote::Remote>>> {
    let h = open(&s, &c, &id)?;
    Ok(Json(blocking(move || Ok(remote::load_full(&h.read(|d| d.state_dir())))).await?))
}

pub async fn put_remote(
    State(s): State<AppState>,
    c: Caller,
    Path(id): Path<String>,
    Json(b): Json<remote::Remote>,
) -> ApiResult<Json<Value>> {
    let h = open(&s, &c, &id)?;
    if b.on_air && h.status().state != RunState::Stopped {
        return Err(ApiError::from(lvx_engine::EngineError::Conflict("канал ещё в эфире на этом компьютере".into())));
    }
    blocking(move || remote::save(&h.read(|d| d.state_dir()), Some(&b))).await?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn delete_remote(State(s): State<AppState>, c: Caller, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    let h = open(&s, &c, &id)?;
    blocking(move || remote::save(&h.read(|d| d.state_dir()), None)).await?;
    Ok(Json(json!({ "ok": true })))
}
