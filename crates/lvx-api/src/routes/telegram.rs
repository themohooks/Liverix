//! Telegram notifications: checks and previews for the settings screen.
//! The settings themselves are part of the channel configuration.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use lvx_core::config::{Role, TelegramCard, TelegramConfig, TelegramRule};
use lvx_engine::telegram;

use super::channel;
use crate::AppState;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};

#[derive(Deserialize)]
pub struct TokenBody {
    pub token: String,
}

#[derive(Deserialize)]
pub struct TestBody {
    /// The settings as edited; the saved ones when absent.
    #[serde(default)]
    pub telegram: Option<TelegramConfig>,
    pub rule: TelegramRule,
}

#[derive(Deserialize)]
pub struct CardBody {
    pub card: TelegramCard,
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> ApiResult<T> {
    tokio::task::spawn_blocking(f).await.map_err(|e| ApiError::bad_request(e.to_string()))
}

/// `POST /telegram/bot`: the bot's name, which checks the token.
pub async fn bot(c: Caller, Json(b): Json<TokenBody>) -> ApiResult<Json<Value>> {
    c.require(Role::Admin)?;
    let name = blocking(move || telegram::bot_name(&b.token)).await?.map_err(ApiError::bad_request)?;
    Ok(Json(json!({ "name": name })))
}

/// `POST /telegram/chats`: chats that wrote to the bot or added it lately
/// (to find their ids).
pub async fn chats(c: Caller, Json(b): Json<TokenBody>) -> ApiResult<Json<Value>> {
    c.require(Role::Admin)?;
    let list = blocking(move || telegram::recent_chats(&b.token)).await?.map_err(ApiError::bad_request)?;
    Ok(Json(json!(list.into_iter().map(|(id, name)| json!({ "id": id, "name": name })).collect::<Vec<_>>())))
}

/// `POST /channels/{id}/telegram/test`: send one rule's message now.
pub async fn test(State(s): State<AppState>, c: Caller, Path(id): Path<String>, Json(b): Json<TestBody>) -> ApiResult<Json<Value>> {
    c.require(Role::Admin)?;
    let ch = channel(&s, &id)?;
    let cfg = b.telegram.unwrap_or_else(|| ch.read(|d| d.config.telegram.clone()));
    let (shared, status, preview) = (ch.shared.clone(), ch.status(), ch.preview());
    let errors = blocking(move || telegram::test_rule(&shared, &status, preview, &cfg, &b.rule)).await?;
    Ok(Json(json!({ "ok": errors.is_empty(), "errors": errors })))
}

/// `POST /channels/{id}/telegram/card.png`: the picture of a rule with the
/// current variables and broadcast frame.
pub async fn card(State(s): State<AppState>, c: Caller, Path(id): Path<String>, Json(b): Json<CardBody>) -> ApiResult<Response> {
    c.require(Role::Admin)?;
    let ch = channel(&s, &id)?;
    let (shared, status, preview) = (ch.shared.clone(), ch.status(), ch.preview());
    let png = blocking(move || telegram::preview_card(&shared, &status, preview, &b.card))
        .await?
        .ok_or_else(|| ApiError::bad_request("картинка не построилась"))?;
    Ok(([(header::CONTENT_TYPE, "image/png"), (header::CACHE_CONTROL, "no-store")], png).into_response())
}
