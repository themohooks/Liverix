//! `[llm]` in `liverix.toml`: a local language model served by llama.cpp's
//! `llama-server` (see the `lvx-llm` crate).
//!
//! The defaults match a small Qwen3.5 (0.8B, Q4_K_M) on a consumer GPU:
//! thinking off (small models loop in it and never answer) and Qwen's
//! sampling for non-thinking mode.

use serde::{Deserialize, Serialize};

/// Whether the model reasons before answering (`--reasoning`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Reasoning {
    /// No thinking: answers at once. Small models loop when they think.
    #[default]
    Off,
    On,
    /// As the model's chat template decides.
    Auto,
}

impl Reasoning {
    pub fn as_arg(self) -> &'static str {
        match self {
            Reasoning::Off => "off",
            Reasoning::On => "on",
            Reasoning::Auto => "auto",
        }
    }
}

/// Sampling defaults sent to the server (each request may override them).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LlmSampling {
    pub temperature: f32,
    pub top_p: f32,
    pub top_k: u32,
    pub min_p: f32,
    /// Penalises tokens already used: keeps small models out of loops.
    pub presence_penalty: f32,
    /// Most tokens in one answer, so a runaway answer still ends.
    pub max_tokens: u32,
}

impl Default for LlmSampling {
    fn default() -> Self {
        LlmSampling { temperature: 0.7, top_p: 0.8, top_k: 20, min_p: 0.0, presence_penalty: 1.5, max_tokens: 2048 }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LlmConfig {
    /// Off: no server is started and the LLM features are unavailable.
    pub enabled: bool,
    /// Start the server with the program (otherwise on demand, from the API).
    pub autostart: bool,
    /// `llama-server` executable (name in PATH or full path).
    pub server: String,
    /// The model file (`.gguf`). Relative paths are from the project folder.
    pub model: String,
    pub host: String,
    pub port: u16,
    /// Layers offloaded to the GPU (`-ngl`): 0 = CPU only, 99 = all.
    pub gpu_layers: u32,
    /// Context size in tokens (`-c`).
    pub context: u32,
    /// Parallel requests (`-np`); each gets `context` tokens.
    pub parallel: u32,
    /// CPU threads (`-t`); 0 = llama.cpp decides.
    pub threads: u32,
    pub reasoning: Reasoning,
    pub sampling: LlmSampling,
    /// API key the server requires (`--api-key`); empty = none.
    pub api_key: String,
    /// Further arguments passed as they are.
    pub extra_args: Vec<String>,
    /// Seconds to wait for the model to load.
    pub start_timeout_secs: u64,
    /// Seconds one request may take.
    pub request_timeout_secs: u64,
}

impl Default for LlmConfig {
    fn default() -> Self {
        LlmConfig {
            enabled: false,
            autostart: false,
            server: "llama-server".into(),
            model: String::new(),
            host: "127.0.0.1".into(),
            port: 8080,
            gpu_layers: 99,
            context: 8192,
            parallel: 1,
            threads: 0,
            reasoning: Reasoning::Off,
            sampling: LlmSampling::default(),
            api_key: String::new(),
            extra_args: Vec::new(),
            start_timeout_secs: 120,
            request_timeout_secs: 120,
        }
    }
}

impl LlmConfig {
    /// Base URL of the server, e.g. `http://127.0.0.1:8080`.
    pub fn base_url(&self) -> String {
        format!("http://{}:{}", self.host, self.port)
    }

    pub fn check(&self) -> Result<(), String> {
        if self.enabled && self.model.trim().is_empty() {
            return Err("llm.model: укажите файл модели (.gguf)".into());
        }
        if self.port == 0 {
            return Err("llm.port: порт не может быть 0".into());
        }
        if self.context < 512 {
            return Err("llm.context: не меньше 512 токенов".into());
        }
        if self.parallel == 0 {
            return Err("llm.parallel: не меньше 1".into());
        }
        let s = &self.sampling;
        if !(0.0..=2.0).contains(&s.temperature) {
            return Err("llm.sampling.temperature: от 0 до 2".into());
        }
        if !(0.0..=1.0).contains(&s.top_p) || !(0.0..=1.0).contains(&s.min_p) {
            return Err("llm.sampling: top_p и min_p — от 0 до 1".into());
        }
        if s.max_tokens == 0 {
            return Err("llm.sampling.max_tokens: не меньше 1".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_section_gives_defaults() {
        let c: LlmConfig = toml::from_str("").unwrap();
        assert_eq!(c, LlmConfig::default());
        assert_eq!(c.reasoning, Reasoning::Off);
        assert_eq!(c.sampling.presence_penalty, 1.5);
    }

    #[test]
    fn partial_section_keeps_other_defaults() {
        let c: LlmConfig = toml::from_str("enabled = true\nmodel = 'm.gguf'\nreasoning = 'auto'\n[sampling]\ntemperature = 0.2\n").unwrap();
        assert!(c.enabled);
        assert_eq!(c.reasoning, Reasoning::Auto);
        assert_eq!(c.sampling.temperature, 0.2);
        assert_eq!(c.sampling.top_k, 20);
        assert_eq!(c.port, 8080);
    }

    #[test]
    fn enabled_needs_a_model() {
        let c = LlmConfig { enabled: true, ..Default::default() };
        assert!(c.check().is_err());
        assert!(LlmConfig::default().check().is_ok());
    }
}
