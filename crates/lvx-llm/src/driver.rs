//! Runs `llama-server`: start, wait for the model to load, watch, stop.
//!
//! A supervisor task owns the child process. It reports through a
//! `watch` channel ([`LlmState`]) and ends the process when asked to stop or
//! when [`Llm`] is dropped (`kill_on_drop`). If a server already answers on
//! the configured port (started by hand, by another program), it is used as
//! it is and never stopped by Liverix.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use lvx_core::config::LlmConfig;
use serde::Serialize;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{Notify, watch};

use crate::client::{ChatRequest, ChatResponse, Client};
use crate::{LlmError, Result, args};

/// Lines of the server's output kept for the status.
const LOG_LINES: usize = 200;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum LlmState {
    /// `[llm] enabled = false`.
    Disabled,
    Stopped,
    /// The process runs, the model is loading.
    Starting,
    /// Answers requests. `external`: a server Liverix did not start.
    Ready { external: bool },
    Failed { error: String },
}

#[derive(Debug, Clone, Serialize)]
pub struct LlmStatus {
    #[serde(flatten)]
    pub state: LlmState,
    pub url: String,
    pub model: String,
    /// Process id of the server Liverix started.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// The last lines the server printed.
    pub log: Vec<String>,
}

/// The local model: one per project.
pub struct Llm {
    cfg: RwLock<LlmConfig>,
    project_root: PathBuf,
    state: watch::Sender<LlmState>,
    /// Stops the current run (a new one per start, so a late stop cannot
    /// end the next run).
    stop: Mutex<Arc<Notify>>,
    pid: Arc<Mutex<Option<u32>>>,
    log: Arc<Mutex<VecDeque<String>>>,
    /// One start at a time.
    starting: tokio::sync::Mutex<()>,
}

impl Llm {
    pub fn new(cfg: LlmConfig, project_root: PathBuf) -> Self {
        let initial = if cfg.enabled { LlmState::Stopped } else { LlmState::Disabled };
        Llm {
            cfg: RwLock::new(cfg),
            project_root,
            state: watch::Sender::new(initial),
            stop: Mutex::new(Arc::new(Notify::new())),
            pid: Default::default(),
            log: Default::default(),
            starting: tokio::sync::Mutex::new(()),
        }
    }

    pub fn config(&self) -> LlmConfig {
        self.cfg.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn state(&self) -> LlmState {
        self.state.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<LlmState> {
        self.state.subscribe()
    }

    pub fn status(&self) -> LlmStatus {
        let cfg = self.config();
        LlmStatus {
            state: self.state(),
            url: cfg.base_url(),
            model: args::model_path(&cfg, &self.project_root).to_string_lossy().into_owned(),
            pid: *self.pid.lock().unwrap_or_else(|e| e.into_inner()),
            log: self.log.lock().unwrap_or_else(|e| e.into_inner()).iter().cloned().collect(),
        }
    }

    /// New settings. A running server is restarted when they change.
    pub async fn reconfigure(&self, cfg: LlmConfig) -> Result<()> {
        cfg.check().map_err(LlmError::Config)?;
        let was_running = matches!(self.state(), LlmState::Ready { external: false } | LlmState::Starting);
        let changed = self.config() != cfg;
        let enabled = cfg.enabled;
        *self.cfg.write().unwrap_or_else(|e| e.into_inner()) = cfg;
        if !changed {
            return Ok(());
        }
        if was_running {
            self.stop().await;
        }
        if !enabled {
            self.state.send_replace(LlmState::Disabled);
        } else if matches!(self.state(), LlmState::Disabled) {
            self.state.send_replace(LlmState::Stopped);
        }
        if was_running && enabled { self.start().await } else { Ok(()) }
    }

    /// Start the server and wait until the model is loaded.
    pub async fn start(&self) -> Result<()> {
        let _guard = self.starting.lock().await;
        let cfg = self.config();
        if !cfg.enabled {
            return Err(LlmError::Disabled);
        }
        if matches!(self.state(), LlmState::Ready { .. }) {
            return Ok(());
        }
        cfg.check().map_err(LlmError::Config)?;
        let client = Client::new(&cfg);

        // someone else's server on the port: use it
        if blocking({
            let c = client.clone();
            move || c.healthy()
        })
        .await
        {
            tracing::info!(url = %cfg.base_url(), "LLM: using a server that is already running");
            self.state.send_replace(LlmState::Ready { external: true });
            return Ok(());
        }
        if blocking({
            let c = client.clone();
            move || c.reachable()
        })
        .await
        {
            return Err(LlmError::Config(format!("порт {} занят другой программой (или её модель ещё загружается)", cfg.port)));
        }

        let model = args::model_path(&cfg, &self.project_root);
        if !model.is_file() {
            return Err(LlmError::ModelMissing(model.to_string_lossy().into_owned()));
        }
        let program = resolve_program(&cfg.server);
        let argv = args::server_args(&cfg, &model);
        tracing::info!("LLM: starting {}", args::redacted(&program.to_string_lossy(), &argv));

        let mut cmd = command(&program);
        cmd.args(&argv).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child =
            cmd.spawn().map_err(|e| LlmError::Spawn { program: program.to_string_lossy().into_owned(), error: e.to_string() })?;
        self.log.lock().unwrap_or_else(|e| e.into_inner()).clear();
        if let Some(out) = child.stdout.take() {
            tokio::spawn(collect(out, self.log.clone()));
        }
        if let Some(err) = child.stderr.take() {
            tokio::spawn(collect(err, self.log.clone()));
        }
        *self.pid.lock().unwrap_or_else(|e| e.into_inner()) = child.id();
        self.state.send_replace(LlmState::Starting);

        // the supervisor owns the process from here
        let stop = Arc::new(Notify::new());
        *self.stop.lock().unwrap_or_else(|e| e.into_inner()) = stop.clone();
        let (state, pid, log) = (self.state.clone(), self.pid.clone(), self.log.clone());
        let timeout = Duration::from_secs(cfg.start_timeout_secs.max(1));
        tokio::spawn(async move {
            let deadline = tokio::time::Instant::now() + timeout;
            let next = loop {
                tokio::select! {
                    exit = child.wait() => {
                        break LlmState::Failed { error: exited(exit, &log) };
                    }
                    _ = stop.notified() => {
                        let _ = child.kill().await;
                        break LlmState::Stopped;
                    }
                    _ = tokio::time::sleep(Duration::from_millis(500)) => {
                        let c = client.clone();
                        if blocking(move || c.healthy()).await {
                            state.send_replace(LlmState::Ready { external: false });
                            tracing::info!("LLM: model loaded");
                            // serve until it exits or is stopped
                            break tokio::select! {
                                exit = child.wait() => {
                                    let error = exited(exit, &log);
                                    tracing::warn!("LLM: server exited: {error}");
                                    LlmState::Failed { error }
                                }
                                _ = stop.notified() => {
                                    let _ = child.kill().await;
                                    LlmState::Stopped
                                }
                            };
                        }
                        if tokio::time::Instant::now() >= deadline {
                            let _ = child.kill().await;
                            break LlmState::Failed { error: LlmError::StartTimeout(timeout.as_secs()).to_string() };
                        }
                    }
                }
            };
            *pid.lock().unwrap_or_else(|e| e.into_inner()) = None;
            state.send_replace(next);
        });

        // wait for the outcome
        let mut rx = self.state.subscribe();
        loop {
            match rx.borrow_and_update().clone() {
                LlmState::Ready { .. } => return Ok(()),
                LlmState::Failed { error } => return Err(LlmError::Exited(error)),
                LlmState::Stopped => return Err(LlmError::NotRunning),
                _ => {}
            }
            if rx.changed().await.is_err() {
                return Err(LlmError::NotRunning);
            }
        }
    }

    /// Stop the server Liverix started (an external one is only forgotten).
    pub async fn stop(&self) {
        match self.state() {
            LlmState::Starting | LlmState::Ready { external: false } => {
                let mut rx = self.state.subscribe();
                self.stop.lock().unwrap_or_else(|e| e.into_inner()).notify_one();
                let _ = tokio::time::timeout(
                    Duration::from_secs(10),
                    rx.wait_for(|s| !matches!(s, LlmState::Starting | LlmState::Ready { external: false })),
                )
                .await;
            }
            LlmState::Ready { external: true } | LlmState::Failed { .. } => {
                self.state.send_replace(LlmState::Stopped);
            }
            LlmState::Stopped | LlmState::Disabled => {}
        }
    }

    /// Ask the model. Starts the server first when it is not running.
    pub async fn chat(&self, req: ChatRequest) -> Result<ChatResponse> {
        if !matches!(self.state(), LlmState::Ready { .. }) {
            self.start().await?;
        }
        let cfg = self.config();
        let client = Client::new(&cfg);
        let r = tokio::task::spawn_blocking(move || client.chat(&cfg, &req)).await.map_err(|e| LlmError::Http(e.to_string()))?;
        // an external server that went away
        if let Err(LlmError::Http(_)) = &r
            && matches!(self.state(), LlmState::Ready { external: true })
        {
            self.state.send_replace(LlmState::Stopped);
        }
        r
    }
}

/// A configured bare name (`llama-server`) is also looked for where winget
/// puts it on Windows, since a service may not have the user's PATH.
fn resolve_program(configured: &str) -> PathBuf {
    let p = PathBuf::from(configured);
    if p.components().count() > 1 || p.is_absolute() {
        return p;
    }
    #[cfg(windows)]
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let exe = if configured.ends_with(".exe") { configured.to_string() } else { format!("{configured}.exe") };
        let links = Path::new(&local).join("Microsoft").join("WinGet").join("Links").join(&exe);
        if which(configured).is_none() && links.is_file() {
            return links;
        }
        if which(configured).is_none() {
            let packages = Path::new(&local).join("Microsoft").join("WinGet").join("Packages");
            if let Ok(rd) = std::fs::read_dir(&packages) {
                for e in rd.flatten() {
                    if e.file_name().to_string_lossy().starts_with("ggml.llamacpp") && e.path().join(&exe).is_file() {
                        return e.path().join(&exe);
                    }
                }
            }
        }
    }
    p
}

/// The program found in PATH.
fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let names: Vec<String> = if cfg!(windows) && !name.ends_with(".exe") { vec![format!("{name}.exe")] } else { vec![name.into()] };
    std::env::split_paths(&path).flat_map(|d| names.iter().map(move |n| d.join(n))).find(|p| p.is_file())
}

/// A background command: killed when dropped, no console window on Windows.
fn command(program: &Path) -> tokio::process::Command {
    let mut c = tokio::process::Command::new(program);
    c.kill_on_drop(true).stdin(Stdio::null());
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        c.creation_flags(CREATE_NO_WINDOW);
    }
    c
}

async fn collect(r: impl tokio::io::AsyncRead + Unpin, log: Arc<Mutex<VecDeque<String>>>) {
    let mut lines = BufReader::new(r).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        tracing::debug!(target: "lvx_llm::server", "{line}");
        let mut l = log.lock().unwrap_or_else(|e| e.into_inner());
        if l.len() == LOG_LINES {
            l.pop_front();
        }
        l.push_back(line);
    }
}

fn exited(exit: std::io::Result<std::process::ExitStatus>, log: &Mutex<VecDeque<String>>) -> String {
    let code = match exit {
        Ok(s) => s.code().map_or_else(|| "сигнал".to_string(), |c| format!("код {c}")),
        Err(e) => e.to_string(),
    };
    // the last line usually says why (no memory, bad model file)
    let last = log.lock().unwrap_or_else(|e| e.into_inner()).iter().rev().find(|l| !l.trim().is_empty()).cloned();
    match last {
        Some(l) => format!("{code}: {l}"),
        None => code,
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(f).await.expect("blocking task panicked")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn disabled_does_not_start() {
        let llm = Llm::new(LlmConfig::default(), PathBuf::from("."));
        assert_eq!(llm.state(), LlmState::Disabled);
        assert!(matches!(llm.start().await, Err(LlmError::Disabled)));
    }

    #[tokio::test]
    async fn missing_model_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        // a port nothing listens on
        let cfg = LlmConfig { enabled: true, model: "nope.gguf".into(), port: 1, ..Default::default() };
        let llm = Llm::new(cfg, dir.path().to_path_buf());
        assert!(matches!(llm.start().await, Err(LlmError::ModelMissing(_))));
        assert_eq!(llm.state(), LlmState::Stopped);
    }

    #[tokio::test]
    async fn missing_program_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("m.gguf"), b"x").unwrap();
        let cfg = LlmConfig { enabled: true, model: "m.gguf".into(), port: 1, server: "./no-such-llama-server".into(), ..Default::default() };
        let llm = Llm::new(cfg, dir.path().to_path_buf());
        assert!(matches!(llm.start().await, Err(LlmError::Spawn { .. })));
    }

    #[tokio::test]
    async fn reconfigure_disables() {
        let llm = Llm::new(LlmConfig { enabled: true, model: "m.gguf".into(), ..Default::default() }, PathBuf::from("."));
        assert_eq!(llm.state(), LlmState::Stopped);
        llm.reconfigure(LlmConfig::default()).await.unwrap();
        assert_eq!(llm.state(), LlmState::Disabled);
    }
}
