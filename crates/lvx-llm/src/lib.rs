//! Local language model for Liverix.
//!
//! Liverix does not run the model itself: like FFmpeg, llama.cpp's
//! `llama-server` is a separate process. A crash or an out-of-memory error
//! there cannot take the air down with it, and the model and its build
//! (CPU, CUDA, Vulkan) can be changed without rebuilding Liverix.
//!
//! * [`args`] — the server's command line from `[llm]`
//! * [`driver`] — starts, watches and stops the server ([`Llm`])
//! * [`client`] — requests to its OpenAI-compatible API
//! * [`tasks`] — ready-made requests: classify, extract JSON
//!
//! ```no_run
//! # async fn demo(llm: &lvx_llm::Llm) -> Result<(), lvx_llm::LlmError> {
//! use lvx_llm::client::{ChatRequest, Message};
//! let answer = llm.chat(ChatRequest::new(vec![Message::user("Привет!")])).await?;
//! println!("{}", answer.content);
//! let label = lvx_llm::tasks::classify(llm, "Сборная выиграла 3:1", &["новости", "спорт"]).await?;
//! # Ok(()) }
//! ```

pub mod args;
pub mod client;
pub mod driver;
pub mod tasks;

pub use driver::{Llm, LlmState, LlmStatus};

#[derive(Debug, thiserror::Error)]
pub enum LlmError {
    #[error("локальная модель выключена в настройках ([llm] enabled = false)")]
    Disabled,
    #[error("неверные настройки модели: {0}")]
    Config(String),
    #[error("файл модели не найден: {0}")]
    ModelMissing(String),
    #[error("не удалось запустить llama-server ({program}): {error}")]
    Spawn { program: String, error: String },
    #[error("llama-server завершился: {0}")]
    Exited(String),
    #[error("модель не загрузилась за {0} с")]
    StartTimeout(u64),
    #[error("модель не запущена")]
    NotRunning,
    #[error("ошибка запроса к модели: {0}")]
    Http(String),
    #[error("модель ответила ошибкой {status}: {message}")]
    Server { status: u16, message: String },
    #[error("непонятный ответ модели: {0}")]
    BadResponse(String),
}

pub type Result<T> = std::result::Result<T, LlmError>;
