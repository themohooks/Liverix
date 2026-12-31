//! Operator commands: start/stop, skip, manual mode, inserts, graphics.

use lvx_core::add_ms;
use lvx_core::config::ChannelConfig;
use lvx_core::project::ChannelData;
use lvx_core::validate::{Severity, validate_channel_full};

use super::super::commands::{Command, Reply, Request};
use super::super::events::{EventKind, Level};
use super::{Runtime, now};
use crate::persist::lock::InstanceLock;

impl Runtime {
    pub(super) async fn handle(&mut self, req: Request) {
        let reply = self.execute(req.cmd).await;
        if let Some(tx) = req.reply {
            let _ = tx.send(reply);
        }
        self.publish_status();
    }

    pub(super) async fn execute(&mut self, cmd: Command) -> Reply {
        match cmd {
            Command::Start => self.start(false).await.map(|_| "started".into()),
            Command::RestartEncoder => {
                if self.running {
                    self.output.reset_codec();
                    self.restart_encoder().await;
                } else {
                    self.start(false).await?;
                }
                if !self.output.running() {
                    return Err(self.last_error.clone().unwrap_or_else(|| "encoder did not start".into()));
                }
                self.last_error = None;
                Ok("encoder restarted".into())
            }
            Command::Stop => {
                self.request_stop().await;
                Ok(if self.closing.is_some() { "closing broadcast" } else { "stopped" }.into())
            }
            Command::Skip => {
                self.require_running()?;
                let placeholder = self.on_air.as_ref().is_some_and(|o| o.item.is_placeholder());
                self.interrupt_current("skipped by operator");
                if placeholder && !self.sched.manual {
                    // the rundown was planned from the slate's end (up to a
                    // day ahead): the schedule goes on from now instead
                    let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
                    self.sched.replan_hard(&data, now());
                }
                self.start_next().await;
                Ok("skipped".into())
            }
            Command::Restart => {
                self.require_running()?;
                let cur = self.interrupt_current("restarted by operator").ok_or("nothing on air")?;
                let mut item = cur.item;
                item.start = now();
                self.start_item(item, 0).await;
                Ok("restarted".into())
            }
            Command::RestartSchedule => self.restart_schedule().await,
            Command::Seek { to_ms, by_ms } => {
                self.require_running()?;
                let cur = self.on_air.as_ref().ok_or("nothing on air")?;
                if cur.item.media.is_empty()
                    || matches!(cur.item.kind, lvx_core::media::MediaKind::Stream | lvx_core::media::MediaKind::Image)
                {
                    return Err("this item cannot be rewound".into());
                }
                let pos = cur.offset_ms + lvx_core::diff_ms(now(), cur.started);
                let target = to_ms.or(by_ms.map(|d| pos + d)).ok_or("seek: to_ms or by_ms required")?;
                // not the very end (the item would finish at once), and never
                // offset 0: that counts as a new start of the item
                let target = target.clamp(1, (cur.item.duration_ms - 1000).max(1));
                // stopped without an as-run record: the item keeps airing
                let cur = self.on_air.take().ok_or("nothing on air")?;
                if let Some(p) = &cur.play {
                    p.stop();
                }
                if !self.start_item(cur.item, target).await {
                    self.start_next().await;
                    return Err("could not continue the item at the new position".into());
                }
                Ok(format!("position {}", lvx_core::Dur(target / 1000 * 1000)))
            }
            Command::Maintenance { media } => {
                self.require_running()?;
                let media = media.filter(|m| !m.is_empty());
                if let Some(m) = &media {
                    let known = self.shared.data.read().unwrap_or_else(|e| e.into_inner()).library.get(m).is_some();
                    if !known {
                        return Err(format!("unknown media '{m}'"));
                    }
                }
                self.sched.maintenance = Some(media.unwrap_or_default());
                self.sched.manual = true;
                self.emit(Level::Warning, EventKind::ModeChanged { manual: true });
                self.save_state();
                self.interrupt_current("interrupted for maintenance");
                self.start_next().await;
                Ok("maintenance".into())
            }
            Command::Resume { media } => {
                let item = match media.filter(|m| !m.is_empty()) {
                    Some(m) => {
                        let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
                        Some(self.sched.manual_item(&data, &m, now()).ok_or_else(|| format!("unknown media '{m}'"))?)
                    }
                    None => None,
                };
                self.sched.maintenance = None;
                self.sched.manual = false;
                // the schedule goes on from where the chosen item ends
                let from = add_ms(now(), item.as_ref().map_or(0, |i| i.duration_ms));
                {
                    let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
                    self.sched.replan_hard(&data, from);
                }
                if let Some(it) = item {
                    self.sched.queue.push_front(it);
                }
                self.emit(Level::Info, EventKind::ModeChanged { manual: false });
                self.save_state();
                if !self.running {
                    self.start(false).await?;
                    return Ok("started".into());
                }
                self.interrupt_current("maintenance over");
                self.start_next().await;
                Ok("resumed".into())
            }
            Command::Manual { enabled } => {
                self.sched.manual = enabled;
                if !enabled {
                    self.sched.maintenance = None;
                }
                if !enabled {
                    let from = self.expected_end();
                    let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
                    self.sched.replan_hard(&data, from);
                }
                self.emit(Level::Info, EventKind::ModeChanged { manual: enabled });
                self.save_state();
                Ok(if enabled { "manual mode" } else { "automatic mode" }.into())
            }
            Command::Standby => {
                self.require_running()?;
                if !self.sched.manual {
                    self.sched.manual = true;
                    self.emit(Level::Info, EventKind::ModeChanged { manual: true });
                    self.save_state();
                }
                self.interrupt_current("standby by operator");
                let item = {
                    let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
                    self.sched.standby_item(&data, now(), super::items::STANDBY_MS)
                };
                if !self.start_item(item, 0).await {
                    self.start_next().await;
                }
                Ok("standby".into())
            }
            Command::PlayNow { media } => {
                let item = {
                    let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
                    self.sched.manual_item(&data, &media, now())
                }
                .ok_or_else(|| format!("unknown media '{media}'"))?;
                self.require_running()?;
                self.interrupt_current("interrupted by manual play");
                self.start_item(item, 0).await;
                Ok("playing".into())
            }
            Command::PlayItem { uid } => {
                self.require_running()?;
                if self.on_air.as_ref().is_some_and(|o| o.item.uid == uid) {
                    return Err("the item is already on air".into());
                }
                let mut item = match self.sched.queue.iter().position(|i| i.uid == uid) {
                    Some(p) => self.sched.queue.remove(p),
                    None => self.sched.rundown.items.iter().position(|i| i.uid == uid).map(|p| self.sched.rundown.items.remove(p)),
                }
                .ok_or("the item is no longer in the rundown")?;
                item.start = now();
                self.interrupt_current("interrupted: an item started early");
                if !self.start_item(item, 0).await {
                    self.start_next().await;
                    return Err("could not start the item".into());
                }
                Ok("started early".into())
            }
            Command::SkipItem { uid } => {
                if self.on_air.as_ref().is_some_and(|o| o.item.uid == uid) {
                    return Err("the item is on air: skip it with Skip".into());
                }
                let it = self.sched.skip_item(&uid).ok_or("the item is no longer in the rundown")?;
                Ok(format!("'{}' will not air", it.title))
            }
            Command::Queue { media } => {
                let item = {
                    let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
                    self.sched.manual_item(&data, &media, now())
                }
                .ok_or_else(|| format!("unknown media '{media}'"))?;
                self.sched.queue.push_back(item);
                Ok(format!("queued ({} in queue)", self.sched.queue.len()))
            }
            Command::ClearQueue => {
                self.sched.queue.clear();
                Ok("queue cleared".into())
            }
            Command::AdBreak { ad_break, now: immediate } => {
                let items = {
                    let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
                    self.sched.ad_break_items(&data, &ad_break, now())
                };
                if items.is_empty() {
                    return Err(format!("ad break '{ad_break}' unknown or has no eligible spots"));
                }
                let n = items.len();
                for it in items.into_iter().rev() {
                    self.sched.queue.push_front(it);
                }
                if immediate && self.running {
                    self.interrupt_current("interrupted by ad break");
                    self.start_next().await;
                }
                Ok(format!("ad break with {n} items inserted"))
            }
            Command::Graphic { element, action } => {
                self.require_element(&element)?;
                if let Ok(mut g) = self.gfx.lock() {
                    g.manual.insert(element.clone(), action);
                    if action == lvx_core::graphics::Manual::Show {
                        g.manual_since.insert(element.clone(), std::time::Instant::now());
                    } else {
                        g.manual_since.remove(&element);
                    }
                }
                self.emit(Level::Info, EventKind::GraphicsChanged);
                Ok(format!("{element}: {action:?}"))
            }
            Command::GraphicAuto { element } => {
                if let Ok(mut g) = self.gfx.lock() {
                    g.manual.remove(&element);
                    g.manual_since.remove(&element);
                }
                self.emit(Level::Info, EventKind::GraphicsChanged);
                Ok(format!("{element}: automatic"))
            }
            Command::SetVar { key, value } => {
                match value {
                    Some(v) => self.user_vars.insert(key.clone(), v),
                    None => self.user_vars.remove(&key),
                };
                self.update_graphics_state();
                Ok(format!("variable '{key}' updated"))
            }
            Command::SwitchSchedule { schedule } => {
                if let Some(s) = &schedule {
                    let exists = self.shared.data.read().unwrap_or_else(|e| e.into_inner()).schedules.get(s).is_some();
                    if !exists {
                        return Err(format!("unknown schedule '{s}'"));
                    }
                }
                self.sched.force_schedule = schedule.clone();
                // another grid is joined by the clock
                self.sched.plan.grid_start = None;
                let from = self.expected_end();
                {
                    let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
                    self.sched.replan_hard(&data, from);
                }
                self.emit(Level::Info, EventKind::ScheduleSwitched { schedule });
                self.save_state();
                Ok("schedule switched".into())
            }
            Command::Reload => self.reload().await,
            Command::RunMacro { id } => self.run_macro(&id),
            Command::RunActions { actions, source } => {
                let n = actions.len();
                self.push_chain(source, actions);
                Ok(format!("{n} actions"))
            }
            Command::Shutdown => {
                self.stop().await;
                Ok("shut down".into())
            }
        }
    }

    /// Start the whole schedule over ([`Command::RestartSchedule`]).
    async fn restart_schedule(&mut self) -> Reply {
        if self.closing.is_some() {
            return Err("the broadcast is closing".into());
        }
        {
            let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
            let grid = matches!(data.config.planning.mode, lvx_core::planner::PlanMode::Grid);
            if grid && data.schedules.instances(now().date(), self.sched.force_schedule.as_deref()).is_empty() {
                return Err("the schedule has no blocks for today".into());
            }
        }
        let was_manual = self.sched.manual;
        if self.running {
            self.interrupt_current("schedule started over");
            self.drop_resume("schedule started over");
            self.opening.clear();
            // the same block instance airs anew: nothing of it counts as aired
            self.program = Default::default();
            {
                let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
                self.sched.restart_schedule(&data, now());
            }
            self.start_next_if_running().await;
        } else {
            self.start_with(false, true).await?;
        }
        self.epg_due = None;
        if was_manual {
            self.emit(Level::Info, EventKind::ModeChanged { manual: false });
        }
        self.save_state();
        Ok("schedule started over".into())
    }

    fn require_running(&self) -> Result<(), String> {
        if self.running { Ok(()) } else { Err("channel is not broadcasting".into()) }
    }

    fn require_element(&self, id: &str) -> Result<(), String> {
        let ok = self.shared.data.read().unwrap_or_else(|e| e.into_inner()).graphics.element(id).is_some();
        if ok { Ok(()) } else { Err(format!("unknown graphic element '{id}'")) }
    }

    /// When the planned schedule resumes: the on-air item's expected end
    /// (or now), after the opening inserts still waiting to play.
    pub(super) fn expected_end(&self) -> lvx_core::WallTime {
        let end = self
            .on_air
            .as_ref()
            .map(|o| lvx_core::add_ms(o.started, o.item.duration_ms - o.offset_ms))
            .filter(|t| *t > now())
            .unwrap_or_else(now);
        add_ms(end, self.opening.iter().map(|(i, o)| (i.duration_ms - o).max(0)).sum())
    }

    /// Re-read channel files from disk and replan.
    async fn reload(&mut self) -> Reply {
        let dir = self.shared.data.read().unwrap_or_else(|e| e.into_inner()).dir.clone();
        let fresh = ChannelData::load(&dir).map_err(|e| e.to_string())?;
        let encoder_changed = {
            let old = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
            encoder_settings_changed(&old.config, &fresh.config)
                || self.encoder_config.as_ref().is_some_and(|run| encoder_settings_changed(run, &fresh.config))
        };
        // the airing item shown with other settings than it started with
        // (an edit through the API is already in memory: compare with what
        // it started with, not with the data before this reload)
        let reframe = self
            .on_air
            .as_ref()
            .filter(|o| !o.item.media.is_empty())
            .is_some_and(|o| o.framing != crate::channel::job::framing(&fresh, &o.item.media));
        *self.shared.data.write().unwrap_or_else(|e| e.into_inner()) = fresh;
        self.emit(Level::Info, EventKind::ChannelReloaded);
        // the guide follows schedule and settings edits
        self.epg_due = None;
        self.sync_graphics_config();
        // a slate on air only stands in for a missing schedule: plan from
        // now, and cut it when the new plan has something to air already
        let placeholder = self.on_air.as_ref().is_some_and(|o| o.item.is_placeholder()) && self.opening.is_empty();
        let from = if placeholder { now() } else { self.expected_end() };
        let cut_slate = {
            let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
            if !self.sched.manual {
                self.sched.replan_hard(&data, from);
            }
            placeholder
                && !self.sched.manual
                && self.running
                && self.sched.rundown.items.first().is_some_and(|i| !i.is_placeholder() && i.start <= add_ms(now(), 2_000))
        };
        if cut_slate {
            self.interrupt_current("the schedule has content now");
            self.start_next().await;
        }
        self.update_graphics_state();
        // graphics edits apply on the fly (the overlay stays attached);
        // only graphics switched on for a running channel without an
        // overlay, or new frame settings, need the encoder restarted
        if encoder_changed && let Some(t) = self.gfx_thread.take() {
            t.shutdown(); // frame size or rate may have changed
        }
        let overlay_changed = self.running && self.ensure_graphics();
        if (encoder_changed || overlay_changed) && self.running {
            self.output.reset_codec();
            self.restart_encoder().await;
            return Ok("reloaded (encoder restarted)".into());
        }
        if self.running {
            // recording settings: the recorder restarts, the broadcast goes on
            let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner()).clone();
            self.output.apply_record(&self.shared.app.ffmpeg, &data).await;
            if reframe && self.reframe_on_air().await {
                return Ok("reloaded (picture of the airing item updated)".into());
            }
        }
        Ok("reloaded".into())
    }

    /// Restart the airing item at its current position, so new scale /
    /// aspect / crop settings show at once; the item keeps airing (no
    /// as-run record, no new start).
    async fn reframe_on_air(&mut self) -> bool {
        let Some(cur) = self.on_air.as_ref() else { return false };
        // streams and pictures have no position to seek to: they just reopen
        let pos = cur.offset_ms + lvx_core::diff_ms(now(), cur.started);
        if pos >= cur.item.duration_ms - 1500 {
            return false; // about to end: the next item picks the change up
        }
        // never offset 0: that counts as a new start of the item
        let target = pos.max(1);
        let Some(cur) = self.on_air.take() else { return false };
        if let Some(p) = &cur.play {
            p.stop();
        }
        let aired_from = cur.aired_from;
        self.reframing = true;
        let ok = self.start_item(cur.item, target).await;
        self.reframing = false;
        if !ok {
            self.start_next().await;
        } else if let Some(o) = self.on_air.as_mut() {
            // the same as-run record goes on: it began at the first start
            o.aired_from = aired_from;
        }
        true
    }

    /// Start broadcasting.
    pub(super) async fn start(&mut self, recovering: bool) -> Result<(), String> {
        self.start_with(recovering, false).await
    }

    /// [`Self::start`]; `over`: the schedule from its beginning instead of
    /// the interrupted item or the current time.
    async fn start_with(&mut self, recovering: bool, over: bool) -> Result<(), String> {
        if self.running {
            return Ok(());
        }
        self.closing = None;
        let state_dir = self.shared.data.read().unwrap_or_else(|e| e.into_inner()).state_dir();
        if let Some(reason) = crate::mirror::remote::blocks_start(&state_dir) {
            return Err(reason);
        }
        let (report, dir) = {
            let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
            (validate_channel_full(&data, &self.shared.root), data.state_dir())
        };
        for i in &report.issues {
            match i.severity {
                Severity::Error => tracing::error!(channel = %self.shared.id, "{}: {}", i.location, i.message),
                Severity::Warning => tracing::warn!(channel = %self.shared.id, "{}: {}", i.location, i.message),
                Severity::Info => {}
            }
        }
        if report.has_errors() {
            let first = report.issues.iter().find(|i| i.severity == Severity::Error).map(|i| format!("{}: {}", i.location, i.message));
            return Err(format!("validation failed with {} error(s); first: {}", report.count(Severity::Error), first.unwrap_or_default()));
        }
        let lock = InstanceLock::acquire(&dir, &self.shared.id).map_err(|e| e.to_string())?;
        self.lock = Some(lock);
        self.output.reset_session_stats();
        self.ensure_graphics();
        self.running = true;
        self.emit(Level::Info, EventKind::Started);
        self.start_encoder().await;
        // resume an interrupted item or join the schedule
        let saved = crate::persist::state::load(&dir);
        let t = now();
        let resume = saved.on_air.zip(saved.started).filter(|_| !over).and_then(|(item, started)| {
            let offset = saved.started_offset_ms + lvx_core::diff_ms(t, started);
            (offset >= 0 && offset < item.duration_ms - 2_000).then_some((item, offset))
        });
        {
            let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
            // opening inserts play first: the schedule continues after them,
            // so the rundown shows them and its times stay true
            if !recovering || resume.is_none() {
                self.opening = self.sched.broadcast_bookend(&data, t, true).into_iter().map(|item| (item, 0)).collect();
            }
            let opening_ms: i64 = self.opening.iter().map(|(i, _)| i.duration_ms.max(0)).sum();
            let from = add_ms(t, opening_ms);
            match &resume {
                Some((item, offset)) => {
                    let end = add_ms(from, item.duration_ms - offset);
                    self.sched.replan_hard(&data, end);
                }
                None if over => {
                    self.program = Default::default();
                    self.sched.restart_schedule(&data, from);
                }
                None => {
                    // join the grid by the clock
                    self.sched.plan.grid_start = None;
                    self.sched.leave_block();
                    self.sched.replan_hard(&data, from);
                }
            }
        }
        if let Some((item, offset)) = resume {
            tracing::info!(channel = %self.shared.id, media = %item.media, offset, "resuming after restart");
            if self.opening.is_empty() {
                self.resume = Some(super::Resume { item, offset_ms: offset, aired: None });
            } else {
                self.opening.push_back((item, offset));
            }
        }
        if self.output.running() {
            self.play_resume_or_next().await;
        }
        Ok(())
    }

    pub(super) async fn play_resume_or_next(&mut self) {
        self.start_next().await;
    }

    /// Stop broadcasting gracefully and persist state.
    async fn request_stop(&mut self) {
        if !self.running || self.closing.is_some() {
            return;
        }
        let items = {
            let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
            self.sched.broadcast_bookend(&data, now(), false)
        };
        if items.is_empty() {
            self.stop().await;
            return;
        }
        self.save_state_with(false);
        self.interrupt_current("broadcast closing");
        self.drop_resume("broadcast closing");
        self.closing = Some(items.into());
        self.start_next().await;
    }

    pub(super) async fn stop(&mut self) {
        if !self.running {
            return;
        }
        // the on-air item and its start are saved, so a later start resumes it
        self.save_state_with(false);
        self.interrupt_current("broadcast stopped");
        self.output.stop().await;
        self.encoder_up_since = None;
        if let Some(t) = self.gfx_thread.take() {
            t.shutdown();
        }
        self.running = false;
        self.closing = None;
        self.opening.clear();
        self.drop_resume("broadcast stopped");
        self.lock = None;
        self.emit(Level::Info, EventKind::Stopped);
    }
}

fn encoder_settings_changed(a: &ChannelConfig, b: &ChannelConfig) -> bool {
    a.local_hls.enabled != b.local_hls.enabled
        || a.local_hls.variants != b.local_hls.variants
        || a.local_hls.segment_secs != b.local_hls.segment_secs
        || a.local_hls.list_size != b.local_hls.list_size
        || a.monitor != b.monitor
        || a.video != b.video
        || a.audio != b.audio
        || a.encoder != b.encoder
        || a.outputs != b.outputs
        || a.preview != b.preview
}
