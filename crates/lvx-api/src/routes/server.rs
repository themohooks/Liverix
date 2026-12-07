//! Server maintenance (admin only): settings of the whole project that
//! can change while running, and configuration backups.
//!
//! | method | path | |
//! |---|---|---|
//! | GET / PUT | `/server/settings` | `{"backup": {...}}` (PUT: only the parts given) |
//! | POST | `/server/backup` | make a backup now |
//! | GET | `/server/backups` | backups in the backup folder, newest first |

use axum::Json;
use axum::extract::State;
use serde::{Deserialize, Serialize};

use lvx_core::config::{BackupConfig, Role};
use lvx_engine::backup::{self, BackupFile};

use crate::AppState;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};

#[derive(Debug, Serialize)]
pub struct Settings {
    pub backup: BackupConfig,
    /// The backup folder as an absolute path.
    pub backup_dir: String,
}

/// PUT body: parts that are left out stay as they are.
#[derive(Debug, Deserialize)]
pub struct SettingsUpdate {
    #[serde(default)]
    pub backup: Option<BackupConfig>,
}

fn settings(s: &AppState) -> Settings {
    let backup = s.engine.backup_config();
    let backup_dir = backup::dir(&s.engine.project_root, &backup).display().to_string();
    Settings { backup, backup_dir }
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
    if let Some(b) = &u.backup {
        b.check().map_err(ApiError::bad_request)?;
    }
    if let Some(b) = u.backup {
        let engine = s.engine.clone();
        blocking(move || engine.set_backup_config(b)).await??;
        tracing::info!(user = %c.name, "backup settings changed");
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
