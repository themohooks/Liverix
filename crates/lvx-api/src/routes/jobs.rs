//! Background jobs: progress of media copying and channel export / import.
//! Callers who see only some channels get only the jobs of those channels.

use axum::Json;
use axum::extract::{Path, State};

use lvx_core::config::Role;
use lvx_engine::jobs::JobInfo;

use crate::AppState;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};

fn visible(c: &Caller, j: &JobInfo) -> bool {
    match &j.channel {
        Some(ch) => c.sees(ch),
        None => c.sees_all(),
    }
}

pub async fn list(State(s): State<AppState>, c: Caller) -> ApiResult<Json<Vec<JobInfo>>> {
    c.require(Role::Viewer)?;
    Ok(Json(s.engine.jobs.list().into_iter().filter(|j| visible(&c, j)).collect()))
}

pub async fn get_one(State(s): State<AppState>, c: Caller, Path(id): Path<u64>) -> ApiResult<Json<JobInfo>> {
    c.require(Role::Viewer)?;
    s.engine.jobs.get(id).filter(|j| visible(&c, j)).map(Json).ok_or_else(|| ApiError::not_found(format!("job {id}")))
}

/// Cancel a running job or remove a finished one from the list.
pub async fn cancel(State(s): State<AppState>, c: Caller, Path(id): Path<u64>) -> ApiResult<Json<serde_json::Value>> {
    c.require(Role::Operator)?;
    if !s.engine.jobs.get(id).is_some_and(|j| visible(&c, &j)) || !s.engine.jobs.cancel_or_dismiss(id) {
        return Err(ApiError::not_found(format!("job {id}")));
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}
