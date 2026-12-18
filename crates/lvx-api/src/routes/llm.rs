//! The local language model: state, start / stop, settings and requests.
//!
//! | method | path | role |
//! |--------|------|------|
//! | GET  | `/llm` | viewer |
//! | POST | `/llm/start`, `/llm/stop` | admin |
//! | GET / PUT | `/llm/config` | admin |
//! | POST | `/llm/chat` | operator |
//! | POST | `/llm/classify` | operator |

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::Deserialize;

use lvx_core::config::{LlmConfig, Role};
use lvx_llm::client::{ChatRequest, ChatResponse, Message};
use lvx_llm::{LlmError, LlmStatus};

use crate::AppState;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};

/// Shown instead of the stored API key; sent back, it keeps the key.
const HIDDEN: &str = "***";

impl From<LlmError> for ApiError {
    fn from(e: LlmError) -> Self {
        let status = match &e {
            LlmError::Disabled | LlmError::NotRunning => StatusCode::CONFLICT,
            LlmError::Config(_) | LlmError::ModelMissing(_) => StatusCode::BAD_REQUEST,
            LlmError::StartTimeout(_) => StatusCode::GATEWAY_TIMEOUT,
            LlmError::Server { status, .. } if *status == 400 => StatusCode::BAD_REQUEST,
            _ => StatusCode::BAD_GATEWAY,
        };
        ApiError::new(status, e.to_string())
    }
}

pub async fn status(State(s): State<AppState>, c: Caller) -> ApiResult<Json<LlmStatus>> {
    c.require(Role::Viewer)?;
    Ok(Json(s.engine.llm.status()))
}

/// Start the server and wait for the model to load.
pub async fn start(State(s): State<AppState>, c: Caller) -> ApiResult<Json<LlmStatus>> {
    c.require(Role::Admin)?;
    s.engine.llm.start().await?;
    tracing::info!(user = %c.name, "LLM started");
    Ok(Json(s.engine.llm.status()))
}

pub async fn stop(State(s): State<AppState>, c: Caller) -> ApiResult<Json<LlmStatus>> {
    c.require(Role::Admin)?;
    s.engine.llm.stop().await;
    tracing::info!(user = %c.name, "LLM stopped");
    Ok(Json(s.engine.llm.status()))
}

pub async fn get_config(State(s): State<AppState>, c: Caller) -> ApiResult<Json<LlmConfig>> {
    c.require(Role::Admin)?;
    let mut cfg = s.engine.llm.config();
    if !cfg.api_key.is_empty() {
        cfg.api_key = HIDDEN.into();
    }
    Ok(Json(cfg))
}

/// Save to `liverix.toml` and apply (a running server is restarted).
pub async fn put_config(State(s): State<AppState>, c: Caller, Json(mut cfg): Json<LlmConfig>) -> ApiResult<Json<LlmConfig>> {
    c.require(Role::Admin)?;
    if cfg.api_key == HIDDEN {
        cfg.api_key = s.engine.llm.config().api_key;
    }
    cfg.check().map_err(ApiError::bad_request)?;
    s.engine.set_llm_config(cfg).await?;
    tracing::info!(user = %c.name, "LLM settings changed");
    get_config(State(s), c).await
}

/// `POST /llm/chat`: messages plus optional sampling and `json_schema`.
/// Starts the server when it is not running.
pub async fn chat(State(s): State<AppState>, c: Caller, Json(req): Json<ChatRequest>) -> ApiResult<Json<ChatResponse>> {
    c.require(Role::Operator)?;
    if req.messages.is_empty() {
        return Err(ApiError::bad_request("messages: нужен хотя бы один"));
    }
    Ok(Json(s.engine.llm.chat(req).await?))
}

#[derive(Deserialize)]
pub struct ClassifyBody {
    pub text: String,
    pub labels: Vec<String>,
}

/// `POST /llm/classify`: `{text, labels}` → `{label}`, one of `labels`.
pub async fn classify(State(s): State<AppState>, c: Caller, Json(b): Json<ClassifyBody>) -> ApiResult<Json<serde_json::Value>> {
    c.require(Role::Operator)?;
    if b.text.trim().is_empty() {
        return Err(ApiError::bad_request("text: пустой текст"));
    }
    let labels: Vec<&str> = b.labels.iter().map(String::as_str).filter(|l| !l.trim().is_empty()).collect();
    let label = lvx_llm::tasks::classify(&s.engine.llm, &b.text, &labels).await?;
    Ok(Json(serde_json::json!({ "label": label })))
}

/// A one-shot prompt, for the CLI and quick checks: `{prompt, system?}`.
#[derive(Deserialize)]
pub struct AskBody {
    pub prompt: String,
    #[serde(default)]
    pub system: Option<String>,
    #[serde(default)]
    pub max_tokens: Option<u32>,
}

pub async fn ask(State(s): State<AppState>, c: Caller, Json(b): Json<AskBody>) -> ApiResult<Json<ChatResponse>> {
    c.require(Role::Operator)?;
    let mut messages = Vec::new();
    if let Some(sys) = b.system.filter(|x| !x.trim().is_empty()) {
        messages.push(Message::system(sys));
    }
    messages.push(Message::user(b.prompt));
    let mut req = ChatRequest::new(messages);
    req.max_tokens = b.max_tokens;
    Ok(Json(s.engine.llm.chat(req).await?))
}
