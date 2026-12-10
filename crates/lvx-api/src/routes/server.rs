//! Server maintenance (admin only): settings of the whole project that
//! can change while running, configuration backups and service files.
//!
//! | method | path | |
//! |---|---|---|
//! | GET / PUT | `/server/settings` | `{"backup": {...}, "retention": {...}}` (PUT: only the parts given) |
//! | POST | `/server/backup` | make a backup now |
//! | GET | `/server/backups` | backups in the backup folder, newest first |
//! | GET | `/server/storage` | space taken by as-run logs, logs, cache and backups |
//! | POST | `/server/storage/sweep` | remove files older than the retention now |
//! | POST | `/server/cache/clear` | empty the thumbnail cache |

use axum::Json;
use axum::extract::State;
use serde::{Deserialize, Serialize};

use lvx_core::config::{BackupConfig, RetentionConfig, Role};
use lvx_engine::backup::{self, BackupFile};
use lvx_engine::storage::{self, Removed, Storage};

use crate::AppState;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};

#[derive(Debug, Serialize)]
pub struct Settings {
    pub backup: BackupConfig,
    /// The backup folder as an absolute path.
    pub backup_dir: String,
    pub retention: RetentionConfig,
}

/// PUT body: parts that are left out stay as they are.
#[derive(Debug, Deserialize)]
pub struct SettingsUpdate {
    #[serde(default)]
    pub backup: Option<BackupConfig>,
    #[serde(default)]
    pub retention: Option<RetentionConfig>,
}

fn settings(s: &AppState) -> Settings {
    let backup = s.engine.backup_config();
    let backup_dir = backup::dir(&s.engine.project_root, &backup).display().to_string();
    Settings { backup, backup_dir, retention: s.engine.retention_config() }
}

/// Run blocking file work off the async threads.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> ApiResult<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| ApiError::bad_request(e.to_string()))
}

pub async fn get_settings(State(s): State<AppState>, c: Caller) -> ApiResult<Json<Settings>> {
    c.require(Role::Admin)?;
    Ok(Json(settings(&s)))
}

pub async fn put_settings(State(s): State<AppState>, c: Caller, Json(u): Json<SettingsUpdate>) -> ApiResult<Json<Settings>> {
    c.require(Role::Admin)?;
    // both are checked before either is written
    if let Some(b) = &u.backup {
        b.check().map_err(ApiError::bad_request)?;
    }
    if let Some(r) = &u.retention {
        r.check().map_err(ApiError::bad_request)?;
    }
    if let Some(b) = u.backup {
        let engine = s.engine.clone();
        blocking(move || engine.set_backup_config(b)).await??;
        tracing::info!(user = %c.name, "backup settings changed");
    }
    if let Some(r) = u.retention {
        let engine = s.engine.clone();
        blocking(move || engine.set_retention_config(r)).await??;
        tracing::info!(user = %c.name, "retention changed");
    }
    Ok(Json(settings(&s)))
}

pub async fn backup_now(State(s): State<AppState>, c: Caller) -> ApiResult<Json<BackupFile>> {
    c.require(Role::Admin)?;
    let root = s.engine.project_root.clone();
    let cfg = s.engine.backup_config();
    let made = blocking(move || backup::run(&root, &cfg, false)).await??;
    tracing::info!(user = %c.name, "backup {}", made.path.display());
    Ok(Json(made))
}

#[derive(Debug, Serialize)]
pub struct Backups {
    pub dir: String,
    pub items: Vec<BackupFile>,
}

pub async fn backups(State(s): State<AppState>, c: Caller) -> ApiResult<Json<Backups>> {
    c.require(Role::Admin)?;
    let dir = backup::dir(&s.engine.project_root, &s.engine.backup_config());
    Ok(Json(Backups { dir: dir.display().to_string(), items: backup::list(&dir) }))
}

pub async fn storage_usage(State(s): State<AppState>, c: Caller) -> ApiResult<Json<Storage>> {
    c.require(Role::Admin)?;
    let places = s.engine.storage_places();
    Ok(Json(blocking(move || storage::usage(&places)).await?))
}

pub async fn sweep(State(s): State<AppState>, c: Caller) -> ApiResult<Json<Removed>> {
    c.require(Role::Admin)?;
    let engine = s.engine.clone();
    let r = blocking(move || engine.sweep_storage()).await?;
    tracing::info!(user = %c.name, "old service files removed: {} ({} bytes)", r.files, r.bytes);
    Ok(Json(r))
}

pub async fn clear_cache(State(s): State<AppState>, c: Caller) -> ApiResult<Json<Removed>> {
    c.require(Role::Admin)?;
    let cache = s.engine.storage_places().cache;
    let r = blocking(move || storage::clear_cache(&cache)).await?;
    tracing::info!(user = %c.name, "cache cleared: {} files ({} bytes)", r.files, r.bytes);
    Ok(Json(r))
}
