//! Configuration documents: schedules, rules, graphics, channel settings.
//! Each document is replaced as a whole (GET → edit → PUT). Files the
//! graphics and the settings use are copied into the channel folder first.
//!
//! Every GET carries an `ETag`; a PUT with `If-Match` is refused with 409
//! when the document was changed meanwhile (by another operator).

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;

use lvx_core::automation::Automation;
use lvx_core::config::{ChannelConfig, Role};
use lvx_core::graphics::GraphicsConfig;
use lvx_core::project::ChannelData;
use lvx_core::rules::RuleSet;
use lvx_core::schedule::ScheduleSet;
use lvx_core::validate::{Report, validate_channel};
use lvx_engine::channel::assets;

use super::channel;
use crate::AppState;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};

/// Revision tag of a document: FNV-1a of its JSON (keys sorted).
pub fn etag<T: Serialize>(v: &T) -> String {
    let bytes = serde_json::to_value(v).and_then(|v| serde_json::to_vec(&v)).unwrap_or_default();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("\"{h:016x}\"")
}

/// `If-Match` is absent, `*` or names `current` (as a proxy may have
/// marked it).
fn matches(headers: &HeaderMap, current: &str) -> bool {
    let Some(v) = headers.get(header::IF_MATCH).and_then(|v| v.to_str().ok()) else {
        return true;
    };
    v.split(',').map(lvx_core::revision::plain).any(|t| t == "*" || t == current)
}

fn with_etag(tag: &str, body: impl IntoResponse) -> Response {
    let mut r = body.into_response();
    if let Ok(v) = HeaderValue::from_str(tag) {
        r.headers_mut().insert(header::ETAG, v);
    }
    r
}

/// A document with its revision tag.
fn tagged<T: Serialize>(v: T) -> Response {
    let tag = etag(&v);
    with_etag(&tag, Json(v))
}

/// Picks one document of a channel, for its revision tag.
type Doc = fn(&ChannelData) -> String;

/// Apply `f` to a copy, validate, then store (rejecting new errors). The
/// answer carries the new revision tag of `doc`.
async fn update(
    s: &AppState,
    id: &str,
    headers: &HeaderMap,
    doc: Doc,
    f: impl FnOnce(&mut ChannelData) + Send + 'static,
) -> ApiResult<Response> {
    let h = channel(s, id)?;
    let mut copy = h.read(|d| d.clone());
    if !matches(headers, &doc(&copy)) {
        return Err(ApiError::new(StatusCode::CONFLICT, "the document was changed by someone else; reload it"));
    }
    // errors that were already there (in another document) must not block
    // an unrelated save; only reject what this change introduces
    let before = validate_channel(&copy);
    f(&mut copy);
    let report = validate_channel(&copy);
    let msg = report
        .issues
        .iter()
        .filter(|i| i.severity == lvx_core::validate::Severity::Error && !before.issues.contains(i))
        .map(|i| format!("{}: {}", i.location, i.message))
        .collect::<Vec<_>>();
    if !msg.is_empty() {
        return Err(ApiError::bad_request(format!("validation failed: {}", msg.join("; "))));
    }
    let tag = doc(&copy);
    h.modify(move |d| {
        *d = copy;
        Ok(())
    })
    .await?;
    Ok(with_etag(&tag, Json::<Report>(report)))
}

fn schedules_tag(d: &ChannelData) -> String {
    etag(&d.schedules)
}
fn rules_tag(d: &ChannelData) -> String {
    etag(&d.rules)
}
fn graphics_tag(d: &ChannelData) -> String {
    etag(&d.graphics)
}
fn automation_tag(d: &ChannelData) -> String {
    etag(&d.automation)
}
fn config_tag(d: &ChannelData) -> String {
    etag(&d.config)
}

pub async fn get_schedules(State(s): State<AppState>, c: Caller, Path(id): Path<String>) -> ApiResult<Response> {
    c.require(Role::Viewer)?;
    Ok(tagged::<ScheduleSet>(channel(&s, &id)?.read(|d| d.schedules.clone())))
}

pub async fn put_schedules(
    State(s): State<AppState>,
    c: Caller,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(v): Json<ScheduleSet>,
) -> ApiResult<Response> {
    c.require(Role::Operator)?;
    update(&s, &id, &headers, schedules_tag, move |d| d.schedules = v).await
}

pub async fn get_rules(State(s): State<AppState>, c: Caller, Path(id): Path<String>) -> ApiResult<Response> {
    c.require(Role::Viewer)?;
    Ok(tagged::<RuleSet>(channel(&s, &id)?.read(|d| d.rules.clone())))
}

pub async fn put_rules(
    State(s): State<AppState>,
    c: Caller,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(v): Json<RuleSet>,
) -> ApiResult<Response> {
    c.require(Role::Operator)?;
    update(&s, &id, &headers, rules_tag, move |d| d.rules = v).await
}

pub async fn get_graphics(State(s): State<AppState>, c: Caller, Path(id): Path<String>) -> ApiResult<Response> {
    c.require(Role::Viewer)?;
    Ok(tagged::<GraphicsConfig>(channel(&s, &id)?.read(|d| d.graphics.clone())))
}

pub async fn put_graphics(
    State(s): State<AppState>,
    c: Caller,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(mut v): Json<GraphicsConfig>,
) -> ApiResult<Response> {
    c.require(Role::Operator)?;
    let (root, dir) = (s.engine.project_root.clone(), channel(&s, &id)?.read(|d| d.dir.clone()));
    let v = tokio::task::spawn_blocking(move || {
        assets::adopt_graphics(&root, &dir, &mut v);
        v
    })
    .await
    .map_err(|e| ApiError::bad_request(e.to_string()))?;
    update(&s, &id, &headers, graphics_tag, move |d| d.graphics = v).await
}

/// Change the saved graphics of a channel in place.
pub async fn update_graphics(
    s: &AppState,
    id: &str,
    headers: &HeaderMap,
    f: impl FnOnce(&mut GraphicsConfig) + Send + 'static,
) -> ApiResult<Response> {
    update(s, id, headers, graphics_tag, move |d| f(&mut d.graphics)).await
}

/// Macros, scenarios, action schedule, premieres, sound protection.
pub async fn get_automation(State(s): State<AppState>, c: Caller, Path(id): Path<String>) -> ApiResult<Response> {
    c.require(Role::Viewer)?;
    Ok(tagged::<Automation>(channel(&s, &id)?.read(|d| d.automation.clone())))
}

pub async fn put_automation(
    State(s): State<AppState>,
    c: Caller,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(v): Json<Automation>,
) -> ApiResult<Response> {
    c.require(Role::Operator)?;
    update(&s, &id, &headers, automation_tag, move |d| d.automation = v).await
}

/// Channel settings may contain stream keys: admin only.
pub async fn get_config(State(s): State<AppState>, c: Caller, Path(id): Path<String>) -> ApiResult<Response> {
    c.require(Role::Admin)?;
    Ok(tagged::<ChannelConfig>(channel(&s, &id)?.read(|d| d.config.clone())))
}

pub async fn put_config(
    State(s): State<AppState>,
    c: Caller,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(mut v): Json<ChannelConfig>,
) -> ApiResult<Response> {
    c.require(Role::Admin)?;
    v.id = id.clone();
    if v.local_hls.enabled {
        if v.local_hls.port < 1024 {
            return Err(ApiError::bad_request("HLS port must be 1024–65535"));
        }
        for other in s.engine.channels() {
            if other.id() != id && other.read(|d| d.config.local_hls.enabled && d.config.local_hls.port == v.local_hls.port) {
                return Err(ApiError::bad_request(format!("HLS port {} is already used by channel '{}'", v.local_hls.port, other.id())));
            }
        }
        let previous = channel(&s, &id)?.read(|d| d.config.local_hls.clone());
        if !previous.enabled || previous.port != v.local_hls.port {
            std::net::TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, v.local_hls.port))
                .map_err(|e| ApiError::bad_request(format!("HLS port: {e}")))?;
        }
    }

    let (root, dir) = (s.engine.project_root.clone(), channel(&s, &id)?.read(|d| d.dir.clone()));
    let v = tokio::task::spawn_blocking(move || {
        assets::adopt_config(&root, &dir, &mut v);
        v
    })
    .await
    .map_err(|e| ApiError::bad_request(e.to_string()))?;
    update(&s, &id, &headers, config_tag, move |d| d.config = v).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn if_match_rules() {
        let tag = etag(&serde_json::json!({ "b": 1, "a": [1, 2] }));
        assert_eq!(tag, etag(&serde_json::json!({ "a": [1, 2], "b": 1 })));
        let mut h = HeaderMap::new();
        assert!(matches(&h, &tag));
        h.insert(header::IF_MATCH, HeaderValue::from_str(&tag).unwrap());
        assert!(matches(&h, &tag));
        h.insert(header::IF_MATCH, HeaderValue::from_static("\"0\""));
        assert!(!matches(&h, &tag));
        h.insert(header::IF_MATCH, HeaderValue::from_static("*"));
        assert!(matches(&h, &tag));
    }
}
