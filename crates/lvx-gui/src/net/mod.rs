//! Networking off the UI thread.
//!
//! * [`api`] — blocking HTTP client
//! * [`worker`] — runs requests on background threads, delivers [`Msg`]s
//! * [`poller`] — periodic status / rundown / preview refresh
//! * [`events`] — WebSocket event stream
//! * [`mirror`] — a channel on this computer and its copy on a server

pub mod api;
pub mod events;
pub mod mirror;
pub mod poller;
pub mod upload;
pub mod worker;

use std::sync::Arc;

use serde_json::Value;

use lvx_core::graphics::GraphicsConfig;
use lvx_core::media::MediaItem;
use lvx_core::playlist::Playlist;
use lvx_core::rules::RuleSet;
use lvx_core::rundown::Rundown;
use lvx_core::schedule::ScheduleSet;

use crate::model::StatusView;

/// Wakes the UI thread after a message was queued (toolkit-agnostic).
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// A decoded preview frame (RGBA8, unpremultiplied).
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Results delivered to the UI thread.
pub enum Msg {
    /// Ignore results of requests started before the channel changed.
    Scoped(u64, Box<Msg>),
    ForChannel(String, u64, Box<Msg>),
    Channels(Vec<crate::model::ChannelEntry>),
    Status(Box<StatusView>),
    Rundown(Rundown),
    Library(Vec<MediaItem>),
    Playlists(Vec<Playlist>),
    Schedules(ScheduleSet),
    Rules(RuleSet),
    Graphics(GraphicsConfig),
    Preview(Frame),
    /// Background jobs of the server (sent when the list changes).
    Jobs(Vec<crate::model::JobView>),
    /// Media thumbnail (`None`: not available for this item).
    Thumb(String, Option<Frame>),
    Event(Value),
    /// A command / save succeeded (message for the user).
    Done(String),
    Error(String),
    Connection(bool),
    /// Run on the UI thread with the bridge context (results of multi-step jobs).
    Apply(Box<dyn FnOnce(&mut crate::bridge::Ctx) + Send>),
}
