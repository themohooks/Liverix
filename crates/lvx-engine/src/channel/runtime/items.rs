//! Transitions: starting the next item and finishing the current one.

use lvx_core::history::{AsRunRecord, AsRunStatus};
use lvx_core::rundown::{Origin, RundownItem};
use lvx_core::{Ms, add_ms, diff_ms};
use lvx_media::args::Pace;

use super::super::events::{EventKind, Level};
use super::super::playout::{self, PlayOutcome};
use super::super::{job, vars};
use super::{OnAir, Resume, Runtime, now};
use crate::persist::asrun;

/// Consecutive failures before falling back to the standby slate.
const MAX_FAIL_STREAK: u32 = 5;
/// Length of standby chunks when nothing is available.
pub(super) const STANDBY_MS: Ms = 10_000;

impl Runtime {
    /// Start the next item from the queue / rundown (or standby).
    pub(super) async fn start_next(&mut self) {
        for _ in 0..50 {
            if let Some(Resume { item, offset_ms, aired }) = self.resume.take() {
                if self.start_item(item.clone(), offset_ms).await {
                    if let (Some((from, _)), Some(cur)) = (aired, self.on_air.as_mut()) {
                        cur.aired_from = from;
                    }
                    return;
                }
                if let Some((from, until)) = aired {
                    self.write_asrun(&item, from, until, AsRunStatus::Interrupted, "encoder stopped");
                }
                continue;
            }
            if let Some(queue) = &mut self.closing {
                match queue.pop_front() {
                    Some(mut item) => {
                        item.start = now();
                        if self.start_item(item, 0).await {
                            return;
                        }
                        continue;
                    }
                    None => {
                        self.stop().await;
                        return;
                    }
                }
            }
            if let Some((mut item, offset)) = self.opening.pop_front() {
                if offset == 0 {
                    item.start = now();
                }
                if self.start_item(item, offset).await {
                    return;
                }
                continue;
            }
            let t = now();
            if let Some(item) = self.rescue_item(t) {
                if self.start_item(item, 0).await {
                    return;
                }
                continue;
            }
            let next = if self.fail_streak >= MAX_FAIL_STREAK {
                None
            } else {
                let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
                self.sched.take_next(&data, t)
            };
            let item = match next {
                Some(i) => i,
                None => {
                    self.fail_streak = 0;
                    let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
                    self.sched.standby_item(&data, t, STANDBY_MS)
                }
            };
            if self.start_item(item, 0).await {
                return;
            }
        }
        tracing::error!(channel = %self.shared.id, "could not start any item");
        if self.closing.is_some() {
            self.stop().await;
        }
    }

    /// Start `item` at `offset_ms`. Returns false when it could not start
    /// (missing file etc.) — an as-run "skipped" record is written then.
    pub(super) async fn start_item(&mut self, item: RundownItem, offset_ms: i64) -> bool {
        self.start_item_from(item, offset_ms, 0).await
    }

    /// [`Self::start_item`] from address `source` of a stream (0 = main).
    pub(super) async fn start_item_from(&mut self, mut item: RundownItem, offset_ms: i64, source: usize) -> bool {
        self.ensure_probed(&item.media).await;
        if let Some(end) = item.end_at
            && offset_ms == 0
        {
            // stretched to a moment of the schedule: ends there, however
            // early or late it starts
            item.duration_ms = diff_ms(end, now()).max(1000);
        }
        if item.truncated && self.closing.is_none() && self.opening.is_empty() {
            let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
            if let Some(next) = self.sched.rundown.items.first()
                && let Some(at) = next.fixed_start
                && next.rule.as_ref().is_some_and(|id| {
                    data.rules.rules.iter().any(|r| &r.id == id && r.time_conflict == lvx_core::rules::TimeConflict::Truncate)
                })
            {
                item.duration_ms = offset_ms + diff_ms(at, now()).max(1);
            }
        }
        let (args, stall) = {
            let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
            let stall = super::backup::is_stream(&data, &item)
                .then(|| std::time::Duration::from_secs(u64::from(data.config.fallback.stall_secs.max(2))));
            (job::build(&data, &self.shared.root, &item, offset_ms, source, &self.shared.app.ffmpeg.loglevel, Pace::Live), stall)
        };
        let args = match args {
            Ok(a) => a,
            Err(e) => {
                self.fail_streak += 1;
                self.emit(Level::Warning, EventKind::Message { text: format!("skipping '{}': {e}", item.title) });
                let t = now();
                self.write_asrun(&item, t, t, AsRunStatus::Skipped, &e.to_string());
                return false;
            }
        };
        self.generation += 1;
        let play = playout::spawn(
            self.shared.app.ffmpeg.ffmpeg.clone(),
            args,
            format!("{}:{}", self.shared.id, item.media),
            self.output.stdin.clone(),
            self.generation,
            stall,
            self.done_tx.clone(),
        );
        let started = now();
        if let Some(subs) = &mut self.subs {
            let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
            let source = data
                .library
                .get(&item.media)
                .filter(|m| !m.is_url() && !m.is_scene())
                .and_then(|m| super::super::subtitles::cue_source(&data, &self.shared.root, m, &self.shared.app.ffmpeg.ffmpeg));
            subs.item_started(started, item.seek_ms + offset_ms, source);
        }
        if offset_ms == 0 {
            self.sched.on_start(&item);
        }
        self.replan_after_start(&item, started, offset_ms);
        tracing::info!(channel = %self.shared.id, media = %item.media, title = %item.title, "on air");
        let framing = crate::channel::job::framing(&self.shared.data.read().unwrap_or_else(|e| e.into_inner()), &item.media);
        self.on_air = Some(OnAir {
            item: item.clone(),
            started,
            aired_from: started,
            offset_ms,
            source,
            generation: self.generation,
            play: Some(play),
            framing,
        });
        self.sync_graphics_config();
        self.update_graphics_state();
        if !self.reframing {
            self.emit(Level::Info, EventKind::ItemStarted { item });
        }
        self.save_state();
        self.publish_status();
        true
    }

    /// Keep the rundown aligned with the actual start.
    fn replan_after_start(&mut self, item: &RundownItem, started: lvx_core::WallTime, offset_ms: i64) {
        if self.sched.manual || self.closing.is_some() || (item.origin == Origin::Rule && item.block_key.is_none()) {
            return;
        }
        let expected_end = add_ms(started, item.duration_ms - offset_ms);
        let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
        match item.origin {
            Origin::Manual | Origin::Slate if item.block_key.is_none() => self.sched.replan_hard(&data, expected_end),
            _ => self.sched.replan_soft(&data, item, expected_end),
        }
        let warnings = self.sched.rundown.warnings.len();
        let items = self.sched.rundown.items.len();
        drop(data);
        self.emit(Level::Info, EventKind::RundownChanged { items, warnings });
    }

    /// Probe media that was never probed (so audio presence is known).
    async fn ensure_probed(&mut self, media: &str) {
        if media.is_empty() {
            return;
        }
        let path = {
            let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
            match data.library.get(media) {
                Some(m) if job::needs_probe(m) => lvx_core::project::paths::resolve_str(&self.shared.root, &m.path),
                _ => return,
            }
        };
        let res = lvx_media::probe::probe(&self.shared.app.ffmpeg.ffprobe, &path).await;
        let mut data = self.shared.data.write().unwrap_or_else(|e| e.into_inner());
        if let Some(m) = data.library.get_mut(media) {
            match res {
                Ok(p) => {
                    if m.duration.ms() <= 0 {
                        m.duration = lvx_core::Dur(p.duration_ms);
                    }
                    m.probe = p.info;
                }
                Err(e) => m.probe.error = Some(e.to_string()),
            }
        }
        let _ = data.save_library();
    }

    /// A play task reported its outcome.
    pub(super) async fn on_finished(&mut self, generation: u64, outcome: PlayOutcome) {
        let Some(cur) = self.on_air.as_ref() else { return };
        if cur.generation != generation {
            return; // stale (item was skipped)
        }
        let cur = self.on_air.take().unwrap();
        let t = now();
        let played = diff_ms(t, cur.started);
        match outcome {
            PlayOutcome::Completed if self.needs_fail_over(&cur, played) => {
                self.write_asrun(&cur.item, cur.aired_from, t, AsRunStatus::Interrupted, "stream ended early");
                self.fail_over(&cur, played, "the stream ended").await;
            }
            PlayOutcome::Completed => {
                self.fail_streak = 0;
                let status = if cur.item.truncated { AsRunStatus::Truncated } else { AsRunStatus::Completed };
                self.write_asrun(&cur.item, cur.aired_from, t, status, "");
                self.start_next_if_running().await;
            }
            PlayOutcome::Failed { error, bytes } => {
                let aired = bytes > 0 || cur.aired_from < cur.started;
                let status = if aired { AsRunStatus::Interrupted } else { AsRunStatus::Skipped };
                self.write_asrun(&cur.item, cur.aired_from, t, status, &error);
                self.rescue_missed(&cur.item);
                if self.needs_fail_over(&cur, played) {
                    self.fail_over(&cur, played, &error).await;
                } else {
                    self.fail_streak += 1;
                    self.emit(Level::Warning, EventKind::Message { text: format!("'{}' failed: {error}", cur.item.title) });
                    self.start_next_if_running().await;
                }
            }
            PlayOutcome::Stopped => {
                // stop requested while still current (should not happen): move on
                self.write_asrun(&cur.item, cur.aired_from, t, AsRunStatus::Interrupted, "stopped");
                self.start_next_if_running().await;
            }
            PlayOutcome::EncoderGone => {
                // resume this item once the encoder is back; its as-run
                // record is written when it ends, from its first start
                let offset = (cur.offset_ms + played).min(cur.item.duration_ms - 500).max(0);
                self.resume = Some(Resume { item: cur.item, offset_ms: offset, aired: Some((cur.aired_from, t)) });
            }
        }
        self.publish_status();
    }

    pub(super) async fn start_next_if_running(&mut self) {
        if self.running && self.output.running() {
            self.start_next().await;
        }
    }

    /// Stop the current item (skip / interrupt) and record it.
    pub(super) fn interrupt_current(&mut self, note: &str) -> Option<OnAir> {
        let cur = self.on_air.take()?;
        if let Some(p) = &cur.play {
            p.stop();
        }
        let t = now();
        self.write_asrun(&cur.item, cur.aired_from, t, AsRunStatus::Interrupted, note);
        Some(cur)
    }

    /// Forget the item waiting for the encoder; what of it aired goes to
    /// the as-run log.
    pub(super) fn drop_resume(&mut self, note: &str) {
        if let Some(Resume { item, aired: Some((from, until)), .. }) = self.resume.take() {
            self.write_asrun(&item, from, until, AsRunStatus::Interrupted, note);
        }
    }

    pub(super) fn write_asrun(
        &mut self,
        item: &RundownItem,
        started: lvx_core::WallTime,
        ended: lvx_core::WallTime,
        status: AsRunStatus,
        note: &str,
    ) {
        self.program.aired(item, diff_ms(ended, started));
        let rec = AsRunRecord {
            channel: self.shared.id.clone(),
            uid: item.uid.clone(),
            media: item.media.clone(),
            title: item.title.clone(),
            kind: item.kind,
            category: item.category.clone(),
            block: item.block.clone(),
            rule: item.rule.clone(),
            block_title: item.block_title.clone(),
            block_key: item.block_key.clone(),
            origin: Some(item.origin),
            planned_start: item.start,
            started,
            ended,
            planned_duration_ms: item.duration_ms,
            seek_ms: Some(item.seek_ms),
            played_ms: diff_ms(ended, started).max(0),
            status,
            note: note.to_string(),
        };
        let dir = self.shared.data.read().unwrap_or_else(|e| e.into_inner()).asrun_dir();
        if let Err(e) = asrun::append(&dir, &rec) {
            tracing::warn!("as-run write failed: {e}");
        }
        self.sched.on_end(&rec);
        self.emit(Level::Info, EventKind::ItemEnded { record: rec });
    }

    /// Push the on-air context to the graphics thread.
    pub(super) fn update_graphics_state(&mut self) {
        let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
        let on_air = self.on_air.as_ref().map(|o| &o.item);
        let next = self.sched.peek_next();
        let next_program = self.sched.next_program(on_air);
        let mut v = vars::build(&data, on_air, next, next_program, &self.user_vars);
        let upcoming: Vec<&lvx_core::rundown::RundownItem> = self.sched.upcoming().take(200).collect();
        vars::rule_next(&data, &data.graphics.rules, on_air, &upcoming, &mut v);
        let np_start = next_program.map(|p| p.start);
        let started = self.on_air.as_ref().map(|o| (o.item.clone(), add_ms(o.started, -o.offset_ms)));
        let program = self.program_clock();
        if let Ok(mut g) = self.gfx.lock() {
            g.program = program;
            g.on_air = started;
            g.next_program_start = np_start;
            g.vars = v;
            g.profile = data.config.graphics.profile.clone();
        }
        drop(data);
        self.sample_stats();
    }

    /// Copy the graphics configuration to the graphics thread: the
    /// channel's, with the own graphics of a scene on air merged in
    /// (nothing while graphics are switched off). Unchanged — left alone,
    /// so the thread does not rebuild its sprites on every item.
    pub(super) fn sync_graphics_config(&mut self) {
        let cfg = if self.graphics_muted() {
            Default::default()
        } else {
            let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
            let scene =
                self.on_air.as_ref().and_then(|o| data.library.get(&o.item.media)).and_then(|m| Some((m.id.as_str(), m.scene.as_ref()?)));
            match scene {
                Some((id, s)) => data.graphics.with_scene(id, &s.graphics, s.channel_graphics),
                None => data.graphics.clone(),
            }
        };
        if let Ok(mut g) = self.gfx.lock()
            && g.cfg != cfg
        {
            g.cfg = cfg;
            g.cfg_version += 1;
        }
    }
}
