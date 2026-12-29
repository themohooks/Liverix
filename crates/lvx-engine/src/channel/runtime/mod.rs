//! The channel actor.
//!
//! * [`items`] — starting / finishing items (transitions)
//! * [`control`] — operator commands
//! * [`supervise`] — periodic tick: encoder health, watchdog, persistence
//! * [`publish`] — status snapshots, events, notifications, state file
//! * [`program`] — the programme on air for countdowns and progress bars

mod automation;
mod backup;
mod control;
mod graphics;
mod items;
mod live;
pub(crate) mod program;
mod publish;
mod signal;
mod supervise;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::{broadcast, mpsc, watch};

use lvx_core::WallTime;
use lvx_core::rundown::{Rundown, RundownItem};
use lvx_media::process::encoder::PreviewFrame;

use super::gfx::{GfxState, GfxThread, SharedGfx};
use super::output::Output;
use super::playout::PlayOutcome;
use super::scheduler::Scheduler;
use super::{ChannelShared, ChannelStatus, Command, Event, Request};
use crate::persist::lock::InstanceLock;
use crate::persist::{asrun, state};

/// An item to play again from `offset_ms` once the encoder is back.
#[derive(Debug, Clone)]
pub(crate) struct Resume {
    pub item: RundownItem,
    pub offset_ms: i64,
    /// It aired in this run, from the first time to the moment the encoder
    /// took it off: one as-run record covers it with the rest.
    pub aired: Option<(WallTime, WallTime)>,
}

pub(crate) fn now() -> WallTime {
    chrono::Local::now().naive_local()
}

/// Item currently on air.
#[derive(Debug, Clone)]
pub(crate) struct OnAir {
    pub item: RundownItem,
    pub started: WallTime,
    /// When the item first went on air: earlier than `started` when it
    /// resumed after an encoder restart. Its as-run record starts here.
    pub aired_from: WallTime,
    /// Offset into the item at which playback started (resume).
    pub offset_ms: i64,
    /// Address of a stream being played: 0 = main, then its backups.
    pub source: usize,
    pub generation: u64,
    pub play: Option<super::playout::PlayHandle>,
    /// Scale / aspect / crop it was started with (`job::framing`): a
    /// reload with other settings restarts it at the same place.
    pub framing: Option<String>,
}

pub struct Runtime {
    shared: Arc<ChannelShared>,
    rx: mpsc::Receiver<Request>,
    status_tx: watch::Sender<ChannelStatus>,
    rundown_tx: watch::Sender<Arc<Rundown>>,
    /// Scheduler version and opening / closing lengths last published.
    rundown_key: (u64, usize, usize),
    events: broadcast::Sender<Event>,
    done_tx: mpsc::Sender<(u64, PlayOutcome)>,
    done_rx: mpsc::Receiver<(u64, PlayOutcome)>,
    sched: Scheduler,
    output: Output,
    gfx: SharedGfx,
    gfx_thread: Option<GfxThread>,
    running: bool,
    /// Finish the closing queue, then disconnect outputs.
    closing: Option<std::collections::VecDeque<RundownItem>>,
    opening: std::collections::VecDeque<(RundownItem, i64)>,
    on_air: Option<OnAir>,
    /// Item to resume once the encoder is back.
    resume: Option<Resume>,
    /// The airing item is being restarted for new framing: not a new start.
    reframing: bool,
    generation: u64,
    user_vars: HashMap<String, String>,
    lock: Option<InstanceLock>,
    fail_streak: u32,
    last_save: Instant,
    /// Last look at the shared library file.
    shared_checked: Instant,
    encoder_up_since: Option<Instant>,
    last_error: Option<String>,
    /// Settings the encoder was last started with: edits through the API
    /// change the in-memory data before the reload, so the reload compares
    /// against what actually runs.
    encoder_config: Option<lvx_core::config::ChannelConfig>,
    /// Aired items of the programme on air.
    program: program::ProgramLog,
    /// Next automatic programme guide export (`None` = now).
    epg_due: Option<Instant>,
    /// Last replan of a stopped channel (see `idle_replan`).
    idle_replan_at: Option<Instant>,
    /// WebVTT track of the local HLS output.
    subs: Option<super::subtitles::SubtitleTrack>,
    /// Problems of the broadcast signal being reported.
    signal: signal::SignalWatch,
    /// Failover of a live stream that stopped.
    backup: backup::Backup,
    /// Readings for stats elements (see `sample_stats`).
    live: live::Live,
    /// Macros, scenarios, timers, premieres, cues (`automation.json`).
    auto: automation::AutoState,
}

impl Runtime {
    pub(crate) fn new(
        shared: Arc<ChannelShared>,
        rx: mpsc::Receiver<Request>,
        status_tx: watch::Sender<ChannelStatus>,
        rundown_tx: watch::Sender<Arc<Rundown>>,
        events: broadcast::Sender<Event>,
        preview_tx: watch::Sender<PreviewFrame>,
    ) -> Self {
        let (done_tx, done_rx) = mpsc::channel(16);
        let (dir, history_days) = {
            let d = shared.data.read().unwrap_or_else(|e| e.into_inner());
            (d.dir.clone(), d.config.planning.history.ms() / 86_400_000)
        };
        let saved = state::load(&dir.join("state"));
        let history = asrun::load_history(&dir.join("asrun"), now().date(), history_days.max(1));
        let mut sched = Scheduler::new(saved.plan.clone(), history);
        sched.manual = saved.manual;
        sched.maintenance = saved.maintenance.clone();
        sched.force_schedule = saved.force_schedule.clone();
        sched.block_key = saved.on_air.as_ref().and_then(|i| i.block_key.clone());
        sched.block_items_done = saved.block_items_done;
        // the item on air belongs to its block: the block was opened
        sched.block_opened = sched.block_key.is_some();
        let gfx = Arc::new(Mutex::new(GfxState::default()));
        Runtime {
            shared,
            rx,
            status_tx,
            rundown_tx,
            rundown_key: (0, 0, 0),
            events,
            done_tx,
            done_rx,
            sched,
            output: Output::new(preview_tx),
            gfx,
            gfx_thread: None,
            running: false,
            closing: None,
            opening: Default::default(),
            on_air: None,
            resume: None,
            reframing: false,
            generation: 0,
            user_vars: HashMap::new(),
            lock: None,
            fail_streak: 0,
            last_save: Instant::now(),
            shared_checked: Instant::now(),
            encoder_up_since: None,
            last_error: None,
            encoder_config: None,
            program: Default::default(),
            epg_due: None,
            idle_replan_at: None,
            live: Default::default(),
            auto: Default::default(),
            subs: None,
            signal: signal::SignalWatch::default(),
            backup: Default::default(),
        }
    }

    /// Actor main loop.
    pub async fn run(mut self) {
        self.sync_graphics_config();
        self.auto.subscribe(&self.events);
        self.boot().await;
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                req = self.rx.recv() => match req {
                    Some(r) => {
                        let quit = r.cmd == Command::Shutdown;
                        self.handle(r).await;
                        if quit {
                            break;
                        }
                    }
                    None => break,
                },
                Some((generation, outcome)) = self.done_rx.recv() => self.on_finished(generation, outcome).await,
                _ = tick.tick() => self.on_tick().await,
            }
        }
        if self.running {
            self.stop().await;
        }
    }

    /// Auto-start after process start: resume if the channel was running
    /// before, or start if `autostart` is set.
    async fn boot(&mut self) {
        let (autostart, enabled, dir, nothing_to_air) = {
            let d = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
            (d.config.autostart, d.config.enabled, d.dir.clone(), nothing_to_air(&d))
        };
        let saved = state::load(&dir.join("state"));
        // a channel just made (no grid, no outputs) would air a day of the
        // black slate: it waits for the operator to start it
        let autostart = autostart && !nothing_to_air;
        if nothing_to_air && !saved.running {
            tracing::info!(channel = %self.shared.id, "not started automatically: no schedule blocks and no outputs yet");
        }
        if enabled
            && (autostart || saved.running)
            && let Err(e) = self.start(true).await
        {
            tracing::error!(channel = %self.shared.id, "autostart failed: {e}");
            self.last_error = Some(e);
        }
        self.publish_status();
    }
}

/// Nothing to broadcast yet: grid mode without a single block and no
/// outputs (a freshly created channel).
fn nothing_to_air(d: &lvx_core::project::ChannelData) -> bool {
    matches!(d.config.planning.mode, lvx_core::planner::PlanMode::Grid)
        && d.config.outputs.is_empty()
        && d.schedules.schedules.iter().all(|s| s.templates.iter().all(|t| t.blocks.is_empty()))
}
