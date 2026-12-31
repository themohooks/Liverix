//! Client-side cache of server data. The status mirror is defined here
//! (not imported from the engine) so the GUI depends only on the API.

use std::collections::VecDeque;

use serde::Deserialize;
use serde_json::Value;

use lvx_core::graphics::{ActiveGraphic, GraphicsConfig};
use lvx_core::media::MediaItem;
use lvx_core::playlist::Playlist;
use lvx_core::rules::RuleSet;
use lvx_core::rundown::{Rundown, RundownItem};
use lvx_core::schedule::ScheduleSet;
use lvx_core::{Ms, WallTime};

#[derive(Debug, Clone, Deserialize, Default)]
pub struct OnAirView {
    pub item: Option<RundownItem>,
    #[serde(default)]
    pub elapsed_ms: Ms,
    #[serde(default)]
    pub remaining_ms: Ms,
    #[serde(default)]
    pub deviation_ms: Ms,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct EncoderStatsView {
    #[serde(default)]
    pub fps: f64,
    #[serde(default)]
    pub bitrate_kbps: f64,
    #[serde(default)]
    pub speed: f64,
    #[serde(default)]
    pub drop_frames: u64,
    #[serde(default)]
    pub sync_drop_frames: u64,
    #[serde(default)]
    pub sync_dup_frames: u64,
    #[serde(default)]
    pub lag_ms: u64,
    #[serde(default)]
    pub packet_telemetry: bool,
    #[serde(default)]
    pub signal: SignalView,
}

/// Analysis of the broadcast picture and sound.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct SignalView {
    #[serde(default)]
    pub monitored: bool,
    #[serde(default)]
    pub momentary_lufs: Option<f64>,
    #[serde(default)]
    pub short_lufs: Option<f64>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct OutputView {
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub video_codec: String,
    #[serde(default)]
    pub restarts: u32,
    #[serde(default)]
    pub stats: EncoderStatsView,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub targets: Vec<String>,
    /// Network outputs failing right now (the encoder keeps running).
    #[serde(default)]
    pub problems: Vec<String>,
    /// Problems of the broadcast signal: `silence`, `black`, `freeze`.
    #[serde(default)]
    pub alarms: Vec<String>,
    /// Recording to files (while on and the encoder runs).
    #[serde(default)]
    pub recording: Option<RecordingView>,
}

#[derive(Debug, Clone, Deserialize, Default, PartialEq)]
pub struct RecordingView {
    #[serde(default)]
    pub dir: String,
    #[serde(default)]
    pub file: Option<String>,
    #[serde(default)]
    pub file_bytes: u64,
    #[serde(default)]
    pub files: usize,
    #[serde(default)]
    pub total_bytes: u64,
    #[serde(default)]
    pub free_bytes: Option<u64>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct StatusView {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub manual: bool,
    #[serde(default)]
    pub force_schedule: Option<String>,
    #[serde(default)]
    pub now: Option<WallTime>,
    #[serde(default)]
    pub on_air: Option<OnAirView>,
    #[serde(default)]
    pub next: Option<RundownItem>,
    #[serde(default)]
    pub next_program: Option<RundownItem>,
    #[serde(default)]
    pub time_to_next_program_ms: Option<Ms>,
    #[serde(default)]
    pub manual_queue: usize,
    #[serde(default)]
    pub maintenance: bool,
    #[serde(default)]
    pub output: OutputView,
    #[serde(default)]
    pub graphics: Vec<ActiveGraphic>,
    #[serde(default)]
    pub plan_warnings: usize,
    #[serde(default)]
    pub last_error: Option<String>,
}

/// One line of the event log.
#[derive(Debug, Clone, PartialEq)]
pub struct LogLine {
    pub at: String,
    pub level: String,
    pub text: String,
}

impl LogLine {
    /// The log line for an event; `None` for events that only refresh the
    /// screens (the rundown is replanned after every item).
    pub fn from_event(v: &Value) -> Option<Self> {
        let kind = v["type"].as_str().unwrap_or("event");
        if matches!(kind, "rundown_changed" | "channel_reloaded") {
            return None;
        }
        let text = match kind {
            "item_started" => format!("▶ {}", v["item"]["title"].as_str().unwrap_or("")),
            "item_ended" => format!("■ {} ({})", v["record"]["title"].as_str().unwrap_or(""), v["record"]["status"].as_str().unwrap_or("")),
            "message" => v["text"].as_str().unwrap_or("").to_string(),
            "encoder_stopped" => format!("кодировщик остановлен: {}", crate::ru::server(v["error"].as_str().unwrap_or(""))),
            "encoder_started" => format!("кодировщик запущен ({})", v["codec"].as_str().unwrap_or("")),
            "mode_changed" => if v["manual"].as_bool() == Some(true) {
                "ручной режим включён"
            } else {
                "ручной режим выключен"
            }
            .to_string(),
            "schedule_switched" => format!("расписание: {}", v["schedule"].as_str().unwrap_or("автоматически")),
            "media_watched" => format!(
                "отслеживаемая папка {}: добавлено роликов — {}",
                v["folder"].as_str().unwrap_or(""),
                v["media"].as_array().map_or(0, Vec::len)
            ),
            "signal_problem" => format!("проблема с сигналом: {}", signal_name(v["problem"].as_str().unwrap_or(""))),
            "signal_restored" => format!("сигнал в норме: {} длилась {} с", signal_name(v["problem"].as_str().unwrap_or("")), v["secs"]),
            other => other.replace('_', " "),
        };
        Some(LogLine {
            at: v["at"].as_str().map(|s| s.get(11..19).unwrap_or(s).to_string()).unwrap_or_default(),
            level: v["level"].as_str().unwrap_or("info").to_string(),
            text: format!("[{}] {text}", v["channel"].as_str().unwrap_or("")),
        })
    }
}

/// Problem of the broadcast signal, in words.
fn signal_name(p: &str) -> &str {
    match p {
        "silence" => "тишина",
        "black" => "чёрный кадр",
        "freeze" => "стоп-кадр",
        other => other,
    }
}

/// One channel of the project (from `GET /channels`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChannelEntry {
    pub id: String,
    pub name: String,
    pub state: String,
    pub autostart: bool,
    /// Avatar version (`None`: no avatar).
    pub avatar: Option<u64>,
    /// The server it was moved to.
    pub remote: Option<crate::net::mirror::run::Remote>,
}

impl ChannelEntry {
    pub fn from_json(v: &serde_json::Value) -> Option<Self> {
        Some(ChannelEntry {
            id: v["channel"].as_str()?.to_string(),
            name: v["name"].as_str().unwrap_or_default().to_string(),
            state: v["state"].as_str().unwrap_or("stopped").to_string(),
            autostart: v["autostart"].as_bool().unwrap_or(false),
            avatar: v["avatar"].as_u64(),
            remote: serde_json::from_value(v["remote"].clone()).ok(),
        })
    }

    /// Name for lists: the display name, or the id when it has none.
    pub fn label(&self) -> &str {
        if self.name.trim().is_empty() { &self.id } else { &self.name }
    }

    /// First letter of the name, for an avatar without a picture.
    pub fn initial(&self) -> String {
        self.label().chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().collect()).unwrap_or_default()
    }
}

/// A background job on the server (`GET /jobs`).
#[derive(Debug, Clone, PartialEq, serde::Deserialize)]
pub struct JobView {
    pub id: u64,
    pub kind: String,
    pub title: String,
    #[serde(default)]
    pub channel: Option<String>,
    /// running / done / failed / cancelled
    pub state: String,
    pub progress: f32,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub result: Option<serde_json::Value>,
    /// Seconds left (estimated by the server).
    #[serde(default)]
    pub eta_secs: Option<u64>,
    /// Bytes per second (downloads).
    #[serde(default)]
    pub speed: Option<f64>,
}

/// Everything the GUI knows about the selected channel.
#[derive(Default)]
pub struct Model {
    /// Channel ids, in list order.
    pub channels: Vec<String>,
    pub channel_info: Vec<ChannelEntry>,
    pub channel: Option<String>,
    pub online: bool,
    pub status: StatusView,
    pub rundown: Rundown,
    pub library: Vec<MediaItem>,
    pub playlists: Vec<Playlist>,
    pub schedules: ScheduleSet,
    pub rules: RuleSet,
    pub graphics: GraphicsConfig,
    /// Guests of the channel, for plates.
    pub guests: Vec<lvx_core::graphics::Guest>,
    /// Videos made of playlists.
    pub videos: Vec<lvx_core::video::VideoProject>,
    pub automation: lvx_core::automation::Automation,
    pub log: VecDeque<LogLine>,
}

impl Model {
    pub fn push_log(&mut self, l: LogLine) {
        self.log.push_front(l);
        self.log.truncate(1000);
    }

    pub fn ch(&self) -> String {
        self.channel.clone().unwrap_or_default()
    }
}
