//! Ready-made requests for features of the program.
//!
//! Small models make things up. Each task here therefore constrains the
//! answer with a JSON Schema (the server turns it into a grammar): the model
//! can only pick one of the given labels or fill the given fields.

use serde_json::{Value, json};

use crate::client::{ChatRequest, Message};
use crate::{Llm, LlmError, Result};

/// Pick one of `labels` for `text` (a category from a transcript, say).
pub async fn classify(llm: &Llm, text: &str, labels: &[&str]) -> Result<String> {
    if labels.is_empty() {
        return Err(LlmError::Config("нужен хотя бы один вариант".into()));
    }
    let schema = json!({
        "type": "object",
        "properties": { "label": { "type": "string", "enum": labels } },
        "required": ["label"],
        "additionalProperties": false
    });
    let req = ChatRequest::new(vec![
        Message::system("Ты классифицируешь тексты для телеканала. Выбери ровно один вариант из списка."),
        Message::user(format!("Варианты: {}\n\nТекст:\n{text}", labels.join(", "))),
    ])
    .schema(schema)
    .temperature(0.0)
    .max_tokens(64);
    let v = extract(llm, req).await?;
    let label = v.get("label").and_then(Value::as_str).ok_or_else(|| LlmError::BadResponse(v.to_string()))?;
    // the grammar guarantees it; checked anyway for a server without one
    labels.iter().find(|l| **l == label).map(|l| l.to_string()).ok_or_else(|| LlmError::BadResponse(format!("вариант не из списка: {label}")))
}

/// Ask with a schema and parse the JSON answer.
pub async fn extract(llm: &Llm, req: ChatRequest) -> Result<Value> {
    let r = llm.chat(req).await?;
    parse_json(&r.content)
}

/// The JSON of an answer; tolerates a ```json fence around it.
pub fn parse_json(content: &str) -> Result<Value> {
    let t = content.trim();
    let t = t.strip_prefix("```json").or_else(|| t.strip_prefix("```")).unwrap_or(t);
    let t = t.strip_suffix("```").unwrap_or(t).trim();
    serde_json::from_str(t).map_err(|_| LlmError::BadResponse(content.chars().take(300).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_and_fenced_json() {
        assert_eq!(parse_json(r#"{"label":"спорт"}"#).unwrap()["label"], "спорт");
        assert_eq!(parse_json("```json\n{\"a\":1}\n```").unwrap()["a"], 1);
        assert!(parse_json("спорт").is_err());
    }
}
