//! Real-time events (WebSocket stream, logs, notifications).

use serde::{Deserialize, Serialize};

use lvx_core::WallTime;
use lvx_core::history::AsRunRecord;
use lvx_core::rundown::RundownItem;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Info,
    Warning,
    Critical,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventKind {
    Started,
    Stopped,
    ItemStarted {
        item: RundownItem,
    },
    ItemEnded {
        record: AsRunRecord,
    },
    RundownChanged {
        items: usize,
        warnings: usize,
    },
    ModeChanged {
        manual: bool,
    },
    ScheduleSwitched {
        schedule: Option<String>,
    },
    EncoderStarted {
        codec: String,
    },
    EncoderStopped {
        error: Option<String>,
    },
    GraphicsChanged,
    /// The channel took up new data (library, playlists, schedule, rules…),
    /// whoever changed it: open screens should read it again.
    ChannelReloaded,
    /// New files of a watched folder were added to the library.
    MediaWatched {
        media: Vec<String>,
        folder: String,
        playlist: Option<String>,
    },
    Message {
        text: String,
    },
    /// The broadcast output has a problem: silence, black or frozen picture.
    SignalProblem {
        problem: SignalProblem,
    },
    /// The problem is gone after `secs` seconds.
    SignalRestored {
        problem: SignalProblem,
        secs: u64,
    },
}

/// What is wrong with the picture or sound on air.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignalProblem {
    Silence,
    Black,
    Freeze,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Event {
    pub channel: String,
    pub at: WallTime,
    pub level: Level,
    #[serde(flatten)]
    pub kind: EventKind,
}
