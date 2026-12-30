//! Playout engine: runs channels 24/7 on top of the planner (`lvx-core`),
//! the FFmpeg media engine (`lvx-media`) and the graphics compositor
//! (`lvx-gfx`). Interfaces (API, CLI, GUI) talk to channels only through
//! [`channel::ChannelHandle`].
//!
//! * [`engine`] — multi-channel registry
//! * [`channel`] — channel actor and its handle
//! * [`persist`] — runtime state, as-run log, instance lock
//! * [`library`] — media import / probing
//! * [`download`] — downloading videos from sites with yt-dlp
//! * [`ffmpeg_tool`] — checking FFmpeg and downloading a build when it is missing
//! * [`edit`] — video editor: rendering an edited copy of a library video
//! * [`export`] — video files: playlists with graphics, stretches of the air
//! * [`jobs`] — background jobs with progress
//! * [`transfer`] — channel export / import (ZIP)
//! * [`mirror`] — moving a channel to another Liverix and keeping both in step
//! * [`stats`] — reports and CSV export
//! * [`notify`] — critical event notifications
//! * [`epg`] — programme guide (XMLTV / JSON)
//! * [`system`] — host metrics (CPU, memory, disks, network)
//! * [`google_fonts`] — Google Fonts catalogue and downloads

pub mod backup;
pub mod channel;
pub mod download;
pub mod edit;
pub mod engine;
pub mod epg;
pub mod error;
pub mod export;
pub mod ffmpeg_tool;
pub mod google_fonts;
pub mod jobs;
pub mod library;
pub mod mirror;
pub mod night;
pub mod notify;
pub mod persist;
pub mod stats;
pub mod storage;
pub mod system;
pub mod telegram;
pub mod transfer;

pub use channel::{ChannelHandle, ChannelStatus, Command, Event};
pub use engine::Engine;
pub use error::{EngineError, Result};
