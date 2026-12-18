//! Start a model, ask it, stop it: a check of the driver on a real model.
//!
//! ```text
//! cargo run -p lvx-llm --example smoke -- D:\models\Qwen3.5-0.8B-Q4_K_M.gguf
//! ```

use std::path::PathBuf;
use std::time::Instant;

use lvx_core::config::LlmConfig;
use lvx_llm::Llm;
use lvx_llm::client::{ChatRequest, Message};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let model = std::env::args().nth(1).ok_or("usage: smoke <model.gguf> [port]")?;
    let port = std::env::args().nth(2).map(|p| p.parse()).transpose()?.unwrap_or(8091);
    let cfg = LlmConfig { enabled: true, model, port, ..Default::default() };
    let llm = Llm::new(cfg, PathBuf::from("."));

    let t = Instant::now();
    llm.start().await?;
    println!("started in {:.1} s: {:?}, pid {:?}", t.elapsed().as_secs_f32(), llm.state(), llm.status().pid);

    let r = llm.chat(ChatRequest::new(vec![Message::user("Привет! Расскажи коротко, что ты умеешь.")])).await?;
    println!(
        "\nchat ({:?}, {} tok, {:.0} tok/s, {} ms):\n{}",
        r.finish,
        r.completion_tokens,
        r.tokens_per_second.unwrap_or(0.0),
        r.elapsed_ms,
        r.content
    );

    let labels = ["новости", "спорт", "музыка", "кино"];
    for text in ["Сегодня сборная России обыграла соперника со счётом 3:1", "Новый альбом группы выйдет в пятницу на всех площадках"] {
        let label = lvx_llm::tasks::classify(&llm, text, &labels).await?;
        println!("\nclassify: {text} -> {label}");
    }

    llm.stop().await;
    println!("\nstopped: {:?}", llm.state());
    Ok(())
}
