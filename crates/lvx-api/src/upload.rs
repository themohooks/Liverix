//! Resumable uploads: a remote operator sends files from their computer to
//! the server in parts.
//!
//! 1. `POST /channels/{id}/uploads {"kind": "media"|"font"|"asset", "name", "size"}`
//!    (operator of the channel) or `POST /uploads {"kind": "archive", …}`
//!    (admin) → `{"id", "offset": 0}`
//! 2. `PUT /uploads/{up}?offset=N` with the next bytes (any size up to
//!    [`MAX_CHUNK`]) → `{"offset"}`; a wrong offset answers 409 with the
//!    offset to continue from, `GET /uploads/{up}` tells it too
//! 3. `POST /uploads/{up}/finish` → what the file became:
//!    * media: a job importing it into the channel's storage (`{"job"}`),
//!      the body may hold `folder`, `category`, `kind`, `image_duration`
//!    * font: `{"path"}` for a text style
//!    * asset (picture, texture, icon, standby image): `{"path"}` for the
//!      graphics or the channel settings
//!    * mirror (admin, `name` is a portable path): the file is in its place
//!    * archive: `{"path"}` for `/archives/inspect` and `/archives/import`
//!
//! Parts are kept in `cache/uploads/` of the project; an upload nobody
//! touched for a day is dropped.

use std::collections::HashMap;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use lvx_core::Dur;
use lvx_core::config::Role;
use lvx_core::media::MediaKind;
use lvx_core::project::paths;
use lvx_engine::library::{ImportOptions, storage};
use lvx_engine::mirror;

use crate::AppState;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};
use crate::routes::channel;

/// Largest part of one `PUT`.
pub const MAX_CHUNK: usize = 64 * 1024 * 1024;
/// Uploads untouched for this long are dropped.
const EXPIRE: Duration = Duration::from_secs(24 * 3600);
/// Folder under the project root.
const DIR: &str = "cache/uploads";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A video, audio or image for the media library.
    Media,
    /// A font file for the graphics.
    Font,
    /// A file the graphics or the channel settings show.
    Asset,
    /// A channel archive to import.
    Archive,
    /// A file of a channel that comes from another server; `name` is its
    /// portable path (admin).
    Mirror,
}

struct Upload {
    owner: String,
    kind: Kind,
    channel: Option<String>,
    /// Portable path of a mirrored file, else the file name.
    name: String,
    size: u64,
    offset: u64,
    file: PathBuf,
    touched: Instant,
    /// A part is being written.
    busy: bool,
}

/// Uploads in progress.
pub struct Uploads {
    dir: PathBuf,
    map: Mutex<HashMap<String, Upload>>,
}

impl Uploads {
    /// Leftovers of a previous run are removed.
    pub fn new(root: &FsPath) -> Self {
        let dir = root.join(DIR);
        let _ = std::fs::remove_dir_all(&dir);
        Uploads { dir, map: Mutex::new(HashMap::new()) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Upload>> {
        self.map.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn expire(&self) {
        let mut map = self.lock();
        let old: Vec<String> = map.iter().filter(|(_, u)| !u.busy && u.touched.elapsed() > EXPIRE).map(|(k, _)| k.clone()).collect();
        for k in old {
            if let Some(u) = map.remove(&k) {
                remove_upload_dir(&u.file);
            }
        }
    }
}

fn remove_upload_dir(file: &FsPath) {
    if let Some(dir) = file.parent() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

/// A file name safe to create: the last path component, without
/// characters file systems reject.
pub fn safe_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or("");
    let clean: String =
        last.chars().map(|c| if c.is_control() || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c }).collect();
    let clean = clean.trim().trim_matches('.').to_string();
    if clean.is_empty() { "file".into() } else { clean }
}

/// `dir/name`, or `dir/stem-N.ext` when a different file of that name is
/// already there (the same content reuses the file).
pub fn unique_target(dir: &FsPath, name: &str, data: &[u8]) -> PathBuf {
    let name = safe_name(name);
    let stem = FsPath::new(&name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = FsPath::new(&name).extension().map(|s| format!(".{}", s.to_string_lossy())).unwrap_or_default();
    let mut target = dir.join(&name);
    let mut n = 2;
    while target.exists() && std::fs::read(&target).ok().as_deref() != Some(data) {
        target = dir.join(format!("{stem}-{n}{ext}"));
        n += 1;
    }
    target
}

#[derive(Deserialize)]
pub struct NewUpload {
    pub kind: Kind,
    pub name: String,
    pub size: u64,
}

fn start(s: &AppState, c: &Caller, kind: Kind, channel: Option<String>, name: &str, size: u64) -> ApiResult<Json<Value>> {
    let limit = s.api.upload_limit_mb.saturating_mul(1024 * 1024);
    if limit > 0 && size > limit {
        return Err(ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, format!("file is larger than {} MiB", s.api.upload_limit_mb)));
    }
    s.uploads.expire();
    let id = uuid::Uuid::new_v4().simple().to_string();
    let dir = s.uploads.dir.join(&id);
    std::fs::create_dir_all(&dir).map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("{}: {e}", dir.display())))?;
    let file = dir.join(safe_name(name));
    // checked by the caller
    let name = if kind == Kind::Mirror { name.to_string() } else { safe_name(name) };
    std::fs::File::create(&file).map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("{}: {e}", file.display())))?;
    s.uploads.lock().insert(
        id.clone(),
        Upload { owner: c.name.clone(), kind, channel, name, size, offset: 0, file, touched: Instant::now(), busy: false },
    );
    Ok(Json(json!({ "id": id, "offset": 0 })))
}

/// `POST /channels/{id}/uploads`: media, fonts and pictures of a channel.
pub async fn create_for_channel(
    State(s): State<AppState>,
    c: Caller,
    Path(id): Path<String>,
    Json(b): Json<NewUpload>,
) -> ApiResult<Json<Value>> {
    c.require(Role::Operator)?;
    let h = channel(&s, &id)?;
    if b.kind == Kind::Mirror {
        c.require(Role::Admin)?;
        h.read(|d| mirror::content::target(&h.shared.root, d, &b.name))?;
    }
    if b.kind == Kind::Archive {
        return Err(ApiError::bad_request("archives are uploaded with POST /uploads"));
    }
    start(&s, &c, b.kind, Some(id), &b.name, b.size)
}

/// `POST /uploads`: a channel archive (admin).
pub async fn create(State(s): State<AppState>, c: Caller, Json(b): Json<NewUpload>) -> ApiResult<Json<Value>> {
    c.require(Role::Admin)?;
    if b.kind != Kind::Archive {
        return Err(ApiError::bad_request("media, fonts and pictures are uploaded with POST /channels/{id}/uploads"));
    }
    start(&s, &c, b.kind, None, &b.name, b.size)
}

fn not_found(id: &str) -> ApiError {
    ApiError::not_found(format!("upload {id}"))
}

/// `GET /uploads/{up}`: where to continue.
pub async fn get_one(State(s): State<AppState>, c: Caller, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    let map = s.uploads.lock();
    let u = map.get(&id).filter(|u| u.owner == c.name).ok_or_else(|| not_found(&id))?;
    Ok(Json(json!({ "id": id, "name": u.name, "kind": u.kind, "size": u.size, "offset": u.offset })))
}

#[derive(Deserialize)]
pub struct PartQuery {
    pub offset: u64,
}

/// `PUT /uploads/{up}?offset=N`: the next part.
pub async fn put_part(
    State(s): State<AppState>,
    c: Caller,
    Path(id): Path<String>,
    Query(q): Query<PartQuery>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    let file = {
        let mut map = s.uploads.lock();
        let u = map.get_mut(&id).filter(|u| u.owner == c.name).ok_or_else(|| not_found(&id))?;
        if u.busy {
            return Err(ApiError::new(StatusCode::CONFLICT, "another part is being written"));
        }
        if q.offset != u.offset {
            return Err(ApiError::new(StatusCode::CONFLICT, format!("expected offset {}", u.offset)));
        }
        if u.offset + body.len() as u64 > u.size {
            return Err(ApiError::bad_request(format!("the file is {} bytes, the part goes past its end", u.size)));
        }
        u.busy = true;
        u.file.clone()
    };
    let len = body.len() as u64;
    let written = async {
        use tokio::io::AsyncWriteExt;
        let mut f = tokio::fs::OpenOptions::new().append(true).open(&file).await?;
        f.write_all(&body).await?;
        f.flush().await
    }
    .await;
    let mut map = s.uploads.lock();
    let u = map.get_mut(&id).ok_or_else(|| not_found(&id))?;
    u.busy = false;
    u.touched = Instant::now();
    match written {
        Ok(()) => {
            u.offset += len;
            Ok(Json(json!({ "offset": u.offset })))
        }
        Err(e) => {
            // the file may hold part of the bytes: start the part again
            let real = std::fs::metadata(&u.file).map(|m| m.len()).unwrap_or(u.offset);
            if real != u.offset {
                let _ = std::fs::OpenOptions::new().write(true).open(&u.file).and_then(|f| f.set_len(u.offset));
            }
            Err(ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("write failed: {e}")))
        }
    }
}

/// `DELETE /uploads/{up}`: give up.
pub async fn cancel(State(s): State<AppState>, c: Caller, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    let mut map = s.uploads.lock();
    if !map.get(&id).is_some_and(|u| u.owner == c.name && !u.busy) {
        return Err(not_found(&id));
    }
    if let Some(u) = map.remove(&id) {
        remove_upload_dir(&u.file);
    }
    Ok(Json(json!({ "ok": true })))
}

/// Options of a finished media upload.
#[derive(Deserialize, Default)]
pub struct Finish {
    #[serde(default)]
    pub kind: Option<MediaKind>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub image_duration: Option<Dur>,
    #[serde(default)]
    pub folder: String,
}

/// `POST /uploads/{up}/finish`.
pub async fn finish(State(s): State<AppState>, c: Caller, Path(id): Path<String>, body: Option<Json<Finish>>) -> ApiResult<Json<Value>> {
    let u = {
        let mut map = s.uploads.lock();
        match map.get(&id) {
            Some(u) if u.owner == c.name && !u.busy => {}
            _ => return Err(not_found(&id)),
        }
        let u = map.get(&id).ok_or_else(|| not_found(&id))?;
        if u.offset != u.size {
            return Err(ApiError::bad_request(format!("only {} of {} bytes were sent", u.offset, u.size)));
        }
        map.remove(&id).ok_or_else(|| not_found(&id))?
    };
    let opt = body.map(|Json(b)| b).unwrap_or_default();
    let result = finish_upload(&s, &u, opt).await;
    // media is moved away by its job; everything else was copied
    if (u.kind != Kind::Media && u.kind != Kind::Archive) || result.is_err() {
        remove_upload_dir(&u.file);
    }
    result
}

async fn finish_upload(s: &AppState, u: &Upload, opt: Finish) -> ApiResult<Json<Value>> {
    let bad = |e: String| ApiError::bad_request(e);
    match u.kind {
        Kind::Archive => {
            // stays in the upload folder for inspect / import
            let path = u.file.to_string_lossy().into_owned();
            Ok(Json(json!({ "path": path })))
        }
        Kind::Media => {
            let id = u.channel.clone().unwrap_or_default();
            let h = channel(s, &id)?;
            let ffprobe = s.engine.app.ffmpeg.ffprobe.clone();
            let opt = ImportOptions {
                kind: opt.kind,
                category: opt.category,
                recursive: false,
                image_duration: opt.image_duration,
                folder: opt.folder,
            };
            let input = vec![u.file.to_string_lossy().into_owned()];
            let upload_dir = u.file.parent().map(FsPath::to_path_buf);
            let title = format!("Загрузка «{}» в медиатеку", u.name);
            let job = s.engine.jobs.spawn("import_media", &title, Some(&id), move |ctl| async move {
                let r = storage::import_moves(h, ffprobe, input, opt, ctl).await;
                if let Some(d) = upload_dir {
                    let _ = std::fs::remove_dir_all(d);
                }
                r
            });
            Ok(Json(json!({ "job": job })))
        }
        Kind::Mirror => {
            let h = channel(s, u.channel.as_deref().unwrap_or_default())?;
            let (from, name) = (u.file.clone(), u.name.clone());
            tokio::task::spawn_blocking(move || {
                let to = h.read(|d| mirror::content::target(&h.shared.root, d, &name))?;
                mirror::content::receive(&from, &to)
            })
            .await
            .map_err(|e| bad(e.to_string()))??;
            Ok(Json(json!({ "path": u.name })))
        }
        Kind::Font | Kind::Asset => {
            let id = u.channel.clone().unwrap_or_default();
            let h = channel(s, &id)?;
            let (root, dir) = (h.shared.root.clone(), h.read(|d| d.dir.clone()));
            let (file, name, kind) = (u.file.clone(), u.name.clone(), u.kind);
            let stored = tokio::task::spawn_blocking(move || -> Result<String, String> {
                let data = std::fs::read(&file).map_err(|e| e.to_string())?;
                if kind == Kind::Font {
                    return crate::routes::fonts::store_font(&root, &crate::routes::fonts::fonts_dir(&dir), &name, &data);
                }
                let target_dir = dir.join(lvx_engine::channel::assets::FILES_DIR);
                std::fs::create_dir_all(&target_dir).map_err(|e| format!("{}: {e}", target_dir.display()))?;
                let target = unique_target(&target_dir, &name, &data);
                std::fs::write(&target, &data).map_err(|e| format!("{}: {e}", target.display()))?;
                Ok(paths::to_stored(&root, &target))
            })
            .await
            .map_err(|e| bad(e.to_string()))?
            .map_err(bad)?;
            Ok(Json(json!({ "path": stored })))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_made_safe() {
        assert_eq!(safe_name("../../etc/passwd"), "passwd");
        assert_eq!(safe_name("C:\\Users\\x\\clip.mp4"), "clip.mp4");
        assert_eq!(safe_name("a:b?.png"), "a_b_.png");
        assert_eq!(safe_name(".."), "file");
        assert_eq!(safe_name(""), "file");
    }

    #[test]
    fn same_name_different_content_gets_a_number() {
        let dir = tempfile::tempdir().unwrap();
        let first = unique_target(dir.path(), "logo.png", b"a");
        std::fs::write(&first, b"a").unwrap();
        assert_eq!(unique_target(dir.path(), "logo.png", b"a"), first);
        assert_eq!(unique_target(dir.path(), "logo.png", b"b"), dir.path().join("logo-2.png"));
    }
}
