//! The `llama-server` command line from `[llm]`.

use std::path::{Path, PathBuf};

use lvx_core::config::LlmConfig;

/// The model file: relative paths are from the project folder.
pub fn model_path(cfg: &LlmConfig, project_root: &Path) -> PathBuf {
    let p = PathBuf::from(cfg.model.trim());
    if p.is_absolute() { p } else { project_root.join(p) }
}

/// Arguments for `llama-server` (the program itself not included).
///
/// Sampling goes on the command line too, so a client that sends none (the
/// server's own web chat, curl) gets the same answers as Liverix.
pub fn server_args(cfg: &LlmConfig, model: &Path) -> Vec<String> {
    let s = &cfg.sampling;
    let mut a: Vec<String> = vec![
        "-m".into(),
        model.to_string_lossy().into_owned(),
        "--host".into(),
        cfg.host.clone(),
        "--port".into(),
        cfg.port.to_string(),
        "-ngl".into(),
        cfg.gpu_layers.to_string(),
        "-c".into(),
        // the context is shared by the parallel slots
        (cfg.context * cfg.parallel).to_string(),
        "-np".into(),
        cfg.parallel.to_string(),
        "--reasoning".into(),
        cfg.reasoning.as_arg().into(),
        "--temp".into(),
        s.temperature.to_string(),
        "--top-p".into(),
        s.top_p.to_string(),
        "--top-k".into(),
        s.top_k.to_string(),
        "--min-p".into(),
        s.min_p.to_string(),
        "--presence-penalty".into(),
        s.presence_penalty.to_string(),
        "-n".into(),
        s.max_tokens.to_string(),
    ];
    if cfg.threads > 0 {
        a.extend(["-t".into(), cfg.threads.to_string()]);
    }
    if !cfg.api_key.is_empty() {
        a.extend(["--api-key".into(), cfg.api_key.clone()]);
    }
    a.extend(cfg.extra_args.iter().cloned());
    a
}

/// The command line for logs, with the API key hidden.
pub fn redacted(program: &str, args: &[String]) -> String {
    let mut out = vec![program.to_string()];
    let mut hide = false;
    for a in args {
        out.push(if hide { "***".into() } else { a.clone() });
        hide = a == "--api-key";
    }
    out.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_tested_command_line() {
        let cfg = LlmConfig { model: "m.gguf".into(), ..Default::default() };
        let a = server_args(&cfg, Path::new("D:/models/m.gguf"));
        let line = a.join(" ");
        assert_eq!(
            line,
            "-m D:/models/m.gguf --host 127.0.0.1 --port 8080 -ngl 99 -c 8192 -np 1 --reasoning off \
             --temp 0.7 --top-p 0.8 --top-k 20 --min-p 0 --presence-penalty 1.5 -n 2048"
        );
    }

    #[test]
    fn context_is_per_slot() {
        let cfg = LlmConfig { parallel: 4, context: 4096, ..Default::default() };
        let a = server_args(&cfg, Path::new("m.gguf"));
        let i = a.iter().position(|x| x == "-c").unwrap();
        assert_eq!(a[i + 1], "16384");
    }

    #[test]
    fn optional_args_and_redaction() {
        let cfg = LlmConfig { threads: 6, api_key: "secret".into(), extra_args: vec!["--flash-attn".into(), "on".into()], ..Default::default() };
        let a = server_args(&cfg, Path::new("m.gguf"));
        assert!(a.windows(2).any(|w| w == ["-t", "6"]));
        assert_eq!(&a[a.len() - 2..], ["--flash-attn", "on"]);
        let shown = redacted("llama-server", &a);
        assert!(shown.contains("--api-key ***"));
        assert!(!shown.contains("secret"));
    }

    #[test]
    fn relative_model_is_from_the_project() {
        let cfg = LlmConfig { model: "models/m.gguf".into(), ..Default::default() };
        assert_eq!(model_path(&cfg, Path::new("/proj")), Path::new("/proj").join("models/m.gguf"));
    }
}
