//! Requests to `llama-server`'s OpenAI-compatible API.
//!
//! The calls block (ureq, as elsewhere in Liverix); [`crate::Llm`] runs them
//! on tokio's blocking pool.

use std::time::Duration;

use lvx_core::config::{LlmConfig, Reasoning};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{LlmError, Result};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
}

impl Message {
    pub fn system(text: impl Into<String>) -> Self {
        Message { role: Role::System, content: text.into() }
    }
    pub fn user(text: impl Into<String>) -> Self {
        Message { role: Role::User, content: text.into() }
    }
    pub fn assistant(text: impl Into<String>) -> Self {
        Message { role: Role::Assistant, content: text.into() }
    }
}

/// One chat request. Unset sampling fields take the `[llm.sampling]` values.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ChatRequest {
    pub messages: Vec<Message>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_k: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_p: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence_penalty: Option<f32>,
    /// JSON Schema the answer must follow. The server turns it into a
    /// grammar, so even a small model can only produce valid JSON.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub json_schema: Option<Value>,
}

impl ChatRequest {
    pub fn new(messages: Vec<Message>) -> Self {
        ChatRequest { messages, ..Default::default() }
    }
    pub fn schema(mut self, schema: Value) -> Self {
        self.json_schema = Some(schema);
        self
    }
    pub fn max_tokens(mut self, n: u32) -> Self {
        self.max_tokens = Some(n);
        self
    }
    pub fn temperature(mut self, t: f32) -> Self {
        self.temperature = Some(t);
        self
    }
}

/// Why the model stopped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Finish {
    /// The answer is complete.
    Stop,
    /// Cut at `max_tokens`.
    Length,
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatResponse {
    pub content: String,
    /// The model's thinking, when reasoning is on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    pub finish: Finish,
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    /// Generation speed, tokens per second (when the server reports it).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens_per_second: Option<f64>,
    pub elapsed_ms: u64,
}

/// The JSON body sent to `/v1/chat/completions`.
pub fn request_body(cfg: &LlmConfig, req: &ChatRequest) -> Value {
    let s = &cfg.sampling;
    let mut body = json!({
        "messages": req.messages,
        "stream": false,
        "max_tokens": req.max_tokens.unwrap_or(s.max_tokens),
        "temperature": req.temperature.unwrap_or(s.temperature),
        "top_p": req.top_p.unwrap_or(s.top_p),
        "top_k": req.top_k.unwrap_or(s.top_k),
        "min_p": req.min_p.unwrap_or(s.min_p),
        "presence_penalty": req.presence_penalty.unwrap_or(s.presence_penalty),
    });
    // also for a server Liverix did not start (and so did not give
    // `--reasoning off`): the chat template turns thinking off
    if cfg.reasoning == Reasoning::Off {
        body["chat_template_kwargs"] = json!({ "enable_thinking": false });
    }
    if let Some(schema) = &req.json_schema {
        body["response_format"] = json!({ "type": "json_schema", "json_schema": { "name": "answer", "strict": true, "schema": schema } });
    }
    body
}

/// Read an answer of `/v1/chat/completions`.
pub fn parse_response(v: &Value, elapsed_ms: u64) -> Result<ChatResponse> {
    let choice = v.pointer("/choices/0").ok_or_else(|| LlmError::BadResponse("нет choices[0]".into()))?;
    let msg = choice.get("message").ok_or_else(|| LlmError::BadResponse("нет message".into()))?;
    let text = |k: &str| msg.get(k).and_then(Value::as_str).map(str::to_string);
    let finish = match choice.get("finish_reason").and_then(Value::as_str) {
        Some("stop") | None => Finish::Stop,
        Some("length") => Finish::Length,
        Some(o) => Finish::Other(o.into()),
    };
    let usage = |k: &str| v.pointer(&format!("/usage/{k}")).and_then(Value::as_u64).unwrap_or(0) as u32;
    Ok(ChatResponse {
        content: text("content").unwrap_or_default().trim().to_string(),
        reasoning: text("reasoning_content").filter(|r| !r.is_empty()),
        finish,
        prompt_tokens: usage("prompt_tokens"),
        completion_tokens: usage("completion_tokens"),
        tokens_per_second: v.pointer("/timings/predicted_per_second").and_then(Value::as_f64),
        elapsed_ms,
    })
}

/// A blocking HTTP client for one server.
#[derive(Clone)]
pub struct Client {
    base: String,
    api_key: String,
    agent: ureq::Agent,
}

impl Client {
    pub fn new(cfg: &LlmConfig) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(cfg.request_timeout_secs.max(1))))
            .http_status_as_error(false)
            .build()
            .into();
        Client { base: cfg.base_url(), api_key: cfg.api_key.clone(), agent }
    }

    fn auth(&self, r: ureq::RequestBuilder<ureq::typestate::WithoutBody>) -> ureq::RequestBuilder<ureq::typestate::WithoutBody> {
        if self.api_key.is_empty() { r } else { r.header("Authorization", format!("Bearer {}", self.api_key)) }
    }

    /// `true` once the model is loaded (`/health` answers 200; 503 while it loads).
    pub fn healthy(&self) -> bool {
        let r = self.agent.get(format!("{}/health", self.base)).config().timeout_global(Some(Duration::from_secs(2))).build().call();
        matches!(r, Ok(resp) if resp.status() == 200)
    }

    /// Something listens on the port (loaded or not).
    pub fn reachable(&self) -> bool {
        let r = self.agent.get(format!("{}/health", self.base)).config().timeout_global(Some(Duration::from_secs(2))).build().call();
        r.is_ok()
    }

    /// POST `/v1/chat/completions`.
    pub fn chat(&self, cfg: &LlmConfig, req: &ChatRequest) -> Result<ChatResponse> {
        let body = request_body(cfg, req).to_string();
        let started = std::time::Instant::now();
        let mut r = self.agent.post(format!("{}/v1/chat/completions", self.base)).header("Content-Type", "application/json");
        if !self.api_key.is_empty() {
            r = r.header("Authorization", format!("Bearer {}", self.api_key));
        }
        let mut resp = r.send(body).map_err(|e| LlmError::Http(e.to_string()))?;
        let status = resp.status().as_u16();
        let text = resp.body_mut().read_to_string().map_err(|e| LlmError::Http(e.to_string()))?;
        let elapsed_ms = started.elapsed().as_millis() as u64;
        let v: Value = serde_json::from_str(&text).map_err(|_| LlmError::BadResponse(text.chars().take(300).collect()))?;
        if status != 200 {
            let message = v.pointer("/error/message").and_then(Value::as_str).unwrap_or(&text).to_string();
            return Err(LlmError::Server { status, message });
        }
        parse_response(&v, elapsed_ms)
    }

    /// GET `/props`: the loaded model and the server's defaults.
    pub fn props(&self) -> Result<Value> {
        let mut resp = self.auth(self.agent.get(format!("{}/props", self.base))).call().map_err(|e| LlmError::Http(e.to_string()))?;
        let text = resp.body_mut().read_to_string().map_err(|e| LlmError::Http(e.to_string()))?;
        serde_json::from_str(&text).map_err(|_| LlmError::BadResponse(text.chars().take(300).collect()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_uses_config_defaults_and_overrides() {
        let cfg = LlmConfig::default();
        let req = ChatRequest::new(vec![Message::user("hi")]).temperature(0.1);
        let b = request_body(&cfg, &req);
        assert_eq!(b["temperature"].as_f64().unwrap() as f32, 0.1);
        assert_eq!(b["max_tokens"], 2048);
        assert_eq!(b["top_k"], 20);
        assert_eq!(b["chat_template_kwargs"]["enable_thinking"], false);
        assert_eq!(b["messages"][0]["role"], "user");
        assert!(b.get("response_format").is_none());
    }

    #[test]
    fn thinking_left_to_the_template_when_not_off() {
        let cfg = LlmConfig { reasoning: Reasoning::Auto, ..Default::default() };
        let b = request_body(&cfg, &ChatRequest::new(vec![]));
        assert!(b.get("chat_template_kwargs").is_none());
    }

    #[test]
    fn schema_becomes_response_format() {
        let req = ChatRequest::new(vec![]).schema(json!({"type": "object"}));
        let b = request_body(&LlmConfig::default(), &req);
        assert_eq!(b["response_format"]["type"], "json_schema");
        assert_eq!(b["response_format"]["json_schema"]["schema"]["type"], "object");
    }

    #[test]
    fn parses_a_server_answer() {
        let v = json!({
            "choices": [{"finish_reason": "length", "message": {"role": "assistant", "content": " спорт \n", "reasoning_content": ""}}],
            "usage": {"prompt_tokens": 62, "completion_tokens": 3},
            "timings": {"predicted_per_second": 156.2}
        });
        let r = parse_response(&v, 80).unwrap();
        assert_eq!(r.content, "спорт");
        assert_eq!(r.reasoning, None);
        assert_eq!(r.finish, Finish::Length);
        assert_eq!((r.prompt_tokens, r.completion_tokens), (62, 3));
        assert_eq!(r.tokens_per_second, Some(156.2));
    }

    #[test]
    fn rejects_an_answer_without_choices() {
        assert!(parse_response(&json!({}), 0).is_err());
    }
}
