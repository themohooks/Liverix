//! System-level settings shared by all channels (`liverix.toml`).

use serde::{Deserialize, Serialize};

use super::LlmConfig;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FfmpegConfig {
    /// ffmpeg executable (name in PATH or full path).
    #[serde(default = "default_ffmpeg")]
    pub ffmpeg: String,
    #[serde(default = "default_ffprobe")]
    pub ffprobe: String,
    /// FFmpeg log level passed with `-loglevel`.
    #[serde(default = "default_loglevel")]
    pub loglevel: String,
}

fn default_ffmpeg() -> String {
    "ffmpeg".into()
}
fn default_ffprobe() -> String {
    "ffprobe".into()
}
fn default_loglevel() -> String {
    "warning".into()
}

impl Default for FfmpegConfig {
    fn default() -> Self {
        FfmpegConfig { ffmpeg: default_ffmpeg(), ffprobe: default_ffprobe(), loglevel: default_loglevel() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Read-only access (status, rundown, logs).
    Viewer,
    /// Control playback, graphics, ad insertion.
    Operator,
    /// Everything incl. configuration changes.
    Admin,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiToken {
    pub name: String,
    pub token: String,
    pub role: Role,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApiConfig {
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default = "default_bind")]
    pub bind: String,
    /// When empty, requests from loopback are allowed without a token (admin).
    #[serde(default)]
    pub tokens: Vec<ApiToken>,
    /// Largest file a remote operator may upload, MiB (0: no limit).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub upload_limit_mb: u64,
    /// Folders an admin may browse over the API (relative to the project
    /// root or absolute; empty: the project folder only).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub browse_roots: Vec<String>,
}

fn yes() -> bool {
    true
}
fn is_zero(v: &u64) -> bool {
    *v == 0
}
fn default_bind() -> String {
    "127.0.0.1:8787".into()
}

impl Default for ApiConfig {
    fn default() -> Self {
        ApiConfig { enabled: true, bind: default_bind(), tokens: vec![], upload_limit_mb: 0, browse_roots: vec![] }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogConfig {
    #[serde(default = "default_level")]
    pub level: String,
    /// Directory for rolling log files (relative to the project root).
    #[serde(default = "default_log_dir")]
    pub dir: String,
}

fn default_level() -> String {
    "info".into()
}
fn default_log_dir() -> String {
    "logs".into()
}

impl Default for LogConfig {
    fn default() -> Self {
        LogConfig { level: default_level(), dir: default_log_dir() }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct NotifyConfig {
    /// HTTP endpoint receiving JSON POSTs for critical events.
    #[serde(default)]
    pub webhook: Option<String>,
    /// Command run on critical events (event JSON in env `LVX_EVENT`).
    #[serde(default)]
    pub command: Option<String>,
}

/// External helper programs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolsConfig {
    /// yt-dlp executable for downloading videos from sites (name in PATH
    /// or full path). With the default name a copy shipped next to the
    /// program or installed into `<project>/tools` is preferred.
    #[serde(default = "default_ytdlp")]
    pub ytdlp: String,
}

fn default_ytdlp() -> String {
    "yt-dlp".into()
}

impl Default for ToolsConfig {
    fn default() -> Self {
        ToolsConfig { ytdlp: default_ytdlp() }
    }
}

/// `[backup]`: automatic zip archives of the configuration (media
/// excluded), see `lvx_engine::backup`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BackupConfig {
    pub enabled: bool,
    /// Hours between automatic backups (1 … 720).
    pub interval_hours: u32,
    /// Automatic backups to keep (1 … 365); manual ones are never removed.
    pub keep: u32,
    /// Folder, relative to the project root or absolute.
    pub dir: String,
}

impl Default for BackupConfig {
    fn default() -> Self {
        BackupConfig { enabled: false, interval_hours: 24, keep: 7, dir: "backups".into() }
    }
}

impl BackupConfig {
    /// Problems with the values (in Russian, for the operator).
    pub fn check(&self) -> Result<(), String> {
        if !(1..=720).contains(&self.interval_hours) {
            return Err("интервал резервного копирования — от 1 до 720 часов".into());
        }
        if !(1..=365).contains(&self.keep) {
            return Err("хранить можно от 1 до 365 автоматических копий".into());
        }
        if self.dir.trim().is_empty() {
            return Err("не указана папка для резервных копий".into());
        }
        Ok(())
    }
}

/// `[retention]`: how long service files are kept, see
/// `lvx_engine::storage`. 0 = keep forever.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RetentionConfig {
    /// Days of as-run log (`asrun/ГГГГ-ММ-ДД.jsonl` of every channel).
    pub asrun_days: u32,
    /// Days of program logs (`logs/`).
    pub log_days: u32,
    /// Days a cached thumbnail is kept (`cache/`; made again when needed).
    pub cache_days: u32,
}

impl Default for RetentionConfig {
    fn default() -> Self {
        RetentionConfig { asrun_days: 0, log_days: 90, cache_days: 30 }
    }
}

impl RetentionConfig {
    /// Problems with the values (in Russian, for the operator).
    pub fn check(&self) -> Result<(), String> {
        for (v, what) in [(self.asrun_days, "журнала эфира"), (self.log_days, "журналов программы"), (self.cache_days, "кэша")]
        {
            if v > 3650 {
                return Err(format!("срок хранения {what} — не больше 3650 дней (0 — всегда)"));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct AppConfig {
    #[serde(default)]
    pub ffmpeg: FfmpegConfig,
    #[serde(default)]
    pub tools: ToolsConfig,
    #[serde(default)]
    pub api: ApiConfig,
    #[serde(default)]
    pub log: LogConfig,
    #[serde(default)]
    pub notify: NotifyConfig,
    /// Automatic configuration backups.
    #[serde(default)]
    pub backup: BackupConfig,
    /// How long as-run logs, program logs and cached thumbnails are kept.
    #[serde(default)]
    pub retention: RetentionConfig,
    /// Local language model (llama.cpp `llama-server`).
    #[serde(default)]
    pub llm: LlmConfig,
    /// Channel ids to load; empty = all directories in `channels/`.
    #[serde(default)]
    pub channels: Vec<String>,
}
