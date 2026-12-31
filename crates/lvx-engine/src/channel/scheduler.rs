//! Runtime scheduling: keeps the rundown aligned with real time, picks the
//! next item, handles the manual queue and manual mode. Pure logic (no IO)
//! so it can be tested without FFmpeg.

use std::collections::VecDeque;

use lvx_core::history::{AsRunRecord, AsRunStatus, MemHistory};
use lvx_core::media::MediaKind;
use lvx_core::planner::{self, PlanInput, PlanMode, PlanRequest, PlanState};
use lvx_core::playlist::Playlist;
use lvx_core::project::ChannelData;
use lvx_core::rundown::{Origin, Rundown, RundownItem};
use lvx_core::{Ms, WallTime, add_ms, diff_ms};

/// Items starting this much before their fixed time are held back and the
/// gap is filled instead.
const EARLY_TOLERANCE_MS: Ms = 2_000;

/// An upcoming item the operator skipped in the queue. Rundown items get new
/// uids on every replan, so a replan finds it again by its media, block and
/// (roughly) its planned time.
#[derive(Debug, Clone)]
struct Skipped {
    media: String,
    block_key: Option<String>,
    start: WallTime,
}

/// How far a replan may move a skipped item and still be the same one.
const SKIP_MATCH_MS: Ms = 3 * 3_600_000;

pub struct Scheduler {
    /// Upcoming items; `items[0]` plays next. The on-air item is not here.
    pub rundown: Rundown,
    /// Committed planning state (items that actually started).
    pub plan: PlanState,
    pub history: MemHistory,
    pub manual: bool,
    pub queue: VecDeque<RundownItem>,
    /// Off air for maintenance: only this media ("" = the channel's standby
    /// slate) plays, the queue waits. Implies `manual`.
    pub maintenance: Option<String>,
    pub force_schedule: Option<String>,
    /// Block of the last started item and how many main items of it aired.
    pub block_key: Option<String>,
    pub block_items_done: usize,
    /// Something of that block already aired (intro, `block_start` rule):
    /// a replan does not open it again.
    pub block_opened: bool,
    /// Incremented whenever the rundown is replaced.
    pub version: u64,
    seq: u64,
    skipped: Vec<Skipped>,
    /// Playlists of the last plan: the saved positions belong to them.
    planned_from: Vec<Playlist>,
    /// The last plan ran up to the horizon: its last block may go on.
    cut_by_horizon: bool,
}

impl Scheduler {
    pub fn new(plan: PlanState, history: MemHistory) -> Self {
        Scheduler {
            rundown: Rundown::default(),
            plan,
            history,
            manual: false,
            queue: VecDeque::new(),
            maintenance: None,
            force_schedule: None,
            block_key: None,
            block_items_done: 0,
            block_opened: false,
            version: 0,
            seq: 0,
            skipped: Vec::new(),
            planned_from: Vec::new(),
            cut_by_horizon: false,
        }
    }

    fn input<'a>(&'a self, data: &'a ChannelData) -> PlanInput<'a> {
        PlanInput {
            library: &data.library,
            playlists: &data.playlists,
            schedules: &data.schedules,
            rules: &data.rules,
            history: &self.history,
            mode: &data.config.planning.mode,
            seed: data.config.planning.seed,
            force_schedule: self.force_schedule.as_deref(),
        }
    }

    fn horizon(data: &ChannelData) -> Ms {
        data.config.planning.horizon.ms().max(3_600_000)
    }

    pub fn broadcast_bookend(&self, data: &ChannelData, at: WallTime, opening: bool) -> Vec<RundownItem> {
        planner::broadcast_bookend(&self.input(data), &self.plan, at, opening)
    }

    /// Playlists edited since the last plan: move the saved positions, so
    /// the broadcast goes on after the clip that aired last. Smart playlists
    /// are left out: their clips are picked anew by every plan.
    fn follow_edits(&mut self, data: &ChannelData) {
        if self.planned_from == data.playlists {
            return;
        }
        let seed = data.config.planning.seed;
        for old in self.planned_from.iter().filter(|p| p.smart.is_none()) {
            let Some(new) = data.playlists.iter().find(|p| p.id == old.id && p.smart.is_none() && *p != old) else { continue };
            if let Some(c) = self.plan.cursors.get_mut(&old.id) {
                *c = c.follow(old, new, seed);
            }
            let owed = self.plan.last_main.as_mut().and_then(|l| l.cursor_after.as_mut());
            // a soft replan keeps the rest of the block as it was decided
            let planned = self.rundown.items.iter_mut().filter_map(|i| i.cursor_after.as_mut());
            for (_, c) in owed.into_iter().chain(planned).filter(|(id, _)| *id == old.id) {
                *c = c.follow(old, new, seed);
            }
        }
        self.planned_from = data.playlists.clone();
    }

    fn plan_rundown(&mut self, data: &ChannelData, req: &PlanRequest) {
        self.rundown = planner::plan_req(&self.input(data), &self.plan, req);
        self.cut_by_horizon = self.rundown.items.last().is_some_and(|i| i.end() >= req.until);
        self.drop_skipped();
        self.version += 1;
    }

    /// Full replan from `from`, continuing the block of the last started item.
    pub fn replan_hard(&mut self, data: &ChannelData, from: WallTime) {
        self.follow_edits(data);
        let mut req = PlanRequest::new(from, add_ms(from, Self::horizon(data)));
        req.current_block = self.block_key.clone();
        req.block_items_done = self.block_items_done;
        req.block_opened = self.block_opened;
        self.plan_rundown(data, &req);
    }

    /// Start the schedule over at `from`: the first block of that day's grid
    /// (or the sequential playlist) from its first entry, nothing remembered
    /// of what aired before. The play history stays: it keeps ad limits and
    /// "not aired recently" conditions true.
    pub fn restart_schedule(&mut self, data: &ChannelData, from: WallTime) {
        self.plan = PlanState { grid_start: Some(from), ..Default::default() };
        self.manual = false;
        self.maintenance = None;
        self.queue.clear();
        self.skipped.clear();
        self.leave_block();
        self.replan_hard(data, from);
    }

    /// The next replan does not continue the block of the last item.
    pub fn leave_block(&mut self) {
        self.block_key = None;
        self.block_items_done = 0;
        self.block_opened = false;
    }

    /// Replan after `current` started: keep the rest of its block as decided
    /// and plan the following blocks from the expected end.
    pub fn replan_soft(&mut self, data: &ChannelData, current: &RundownItem, expected_end: WallTime) {
        let Some(key) = current.block_key.clone() else {
            self.replan_hard(data, expected_end);
            return;
        };
        self.follow_edits(data);
        let prefix: Vec<RundownItem> =
            self.rundown.items.iter().take_while(|i| i.block_key.as_deref() == Some(key.as_str())).cloned().collect();
        // the plan ended inside this block, not the block itself: what is
        // left of it is not decided yet
        if self.cut_by_horizon && prefix.len() == self.rundown.items.len() && matches!(data.config.planning.mode, PlanMode::Grid) {
            self.replan_hard(data, expected_end);
            return;
        }
        let mut req = PlanRequest::new(expected_end, add_ms(expected_end, Self::horizon(data)));
        req.prefix = prefix;
        req.after_block = Some(key);
        self.plan_rundown(data, &req);
    }

    /// Take an upcoming item (queued or planned) off the air: it will not
    /// play, also after replans. Returns it, or `None` when it is not there.
    pub fn skip_item(&mut self, uid: &str) -> Option<RundownItem> {
        if let Some(p) = self.queue.iter().position(|i| i.uid == uid) {
            return self.queue.remove(p);
        }
        let p = self.rundown.items.iter().position(|i| i.uid == uid)?;
        let it = self.rundown.items.remove(p);
        if !it.media.is_empty() {
            self.skipped.push(Skipped { media: it.media.clone(), block_key: it.block_key.clone(), start: it.start });
        }
        self.version += 1;
        Some(it)
    }

    /// Remove the skipped items a replan brought back.
    fn drop_skipped(&mut self) {
        if self.skipped.is_empty() {
            return;
        }
        let mut left = self.skipped.clone();
        self.rundown.items.retain(|i| {
            let hit = left
                .iter()
                .position(|s| s.media == i.media && s.block_key == i.block_key && diff_ms(i.start, s.start).abs() <= SKIP_MATCH_MS);
            // each skip removes one item: the next airing of the same media stays
            if let Some(h) = hit {
                left.remove(h);
            }
            hit.is_none()
        });
    }

    /// Next item to air at `now`, or `None` when nothing is available
    /// (manual mode with empty queue, or empty rundown).
    pub fn take_next(&mut self, data: &ChannelData, now: WallTime) -> Option<RundownItem> {
        if self.maintenance.is_some() {
            return None;
        }
        if let Some(mut q) = self.queue.pop_front() {
            q.start = now;
            return Some(q);
        }
        if self.manual {
            return None;
        }
        // drop items that ended in the past (engine was stopped / stalled)
        while self.rundown.items.first().is_some_and(|i| i.end() <= now && !i.is_slate() && i.fixed_start.is_none()) {
            if self.rundown.items.len() <= 1 {
                break;
            }
            self.rundown.items.remove(0);
        }
        let front = self.rundown.items.first()?;
        if front.fixed_start.is_some_and(|f| diff_ms(f, now) > EARLY_TOLERANCE_MS) {
            // early for a fixed block: fill the gap first
            self.replan_hard(data, now);
        }
        if self.rundown.items.is_empty() {
            return None;
        }
        Some(self.rundown.items.remove(0))
    }

    /// Item started on air.
    pub fn on_start(&mut self, item: &RundownItem) {
        self.plan.commit(item);
        // skips of times long gone can no longer match anything
        self.skipped.retain(|s| diff_ms(item.start, s.start) <= SKIP_MATCH_MS);
        if item.origin == Origin::Manual || (item.origin == Origin::Rule && item.block_key.is_none()) {
            return;
        }
        if item.block_key != self.block_key {
            self.block_key = item.block_key.clone();
            self.block_items_done = 0;
        }
        self.block_opened = self.block_key.is_some();
        if item.origin == Origin::Main {
            self.block_items_done += 1;
        }
    }

    /// Item finished (any status).
    pub fn on_end(&mut self, rec: &AsRunRecord) {
        if rec.status != AsRunStatus::Skipped && !rec.media.is_empty() {
            self.history.record(&rec.media, rec.started);
        }
    }

    /// Item for a library media, inserted manually.
    pub fn manual_item(&mut self, data: &ChannelData, media: &str, now: WallTime) -> Option<RundownItem> {
        let m = data.library.get(media)?;
        self.seq += 1;
        Some(RundownItem {
            uid: format!("manual-{}-{}", now.format("%H%M%S"), self.seq),
            media: m.id.clone(),
            title: if m.title.is_empty() { m.id.clone() } else { m.title.clone() },
            kind: m.kind,
            origin: Origin::Manual,
            category: m.category.clone(),
            block: None,
            block_title: None,
            block_key: None,
            playlist: None,
            rule: None,
            start: now,
            duration_ms: m.play_duration().max(1000),
            seek_ms: m.in_point.map(|d| d.ms()).unwrap_or(0),
            truncated: false,
            optional: false,
            priority: 0,
            fixed_start: None,
            fade_in_ms: 0,
            fade_out_ms: 0,
            cursor_after: None,
            skip_on_manual: false,
            end_at: None,
        })
    }

    /// Unscheduled ad break items.
    pub fn ad_break_items(&self, data: &ChannelData, ad_break: &str, now: WallTime) -> Vec<RundownItem> {
        let mut items = planner::ad_break_now(&self.input(data), &self.plan, ad_break, now);
        for i in &mut items {
            i.origin = if i.is_slate() { Origin::Slate } else { Origin::Manual };
        }
        items
    }

    /// Standby item used when nothing else can play.
    pub fn standby_item(&mut self, data: &ChannelData, now: WallTime, ms: Ms) -> RundownItem {
        self.seq += 1;
        // maintenance: its own media, played whole and again
        let maint = self.maintenance.as_deref().filter(|m| !m.is_empty()).and_then(|m| data.library.get(m));
        if let Some(m) = maint {
            let mut it = self.manual_item(data, &m.id, now).expect("media exists");
            it.uid = format!("maintenance-{}-{}", now.format("%H%M%S"), self.seq);
            it.duration_ms = it.duration_ms.max(ms);
            return it;
        }
        let fallback = data.config.fallback.media.as_deref().and_then(|m| data.library.get(m));
        RundownItem {
            uid: format!("standby-{}-{}", now.format("%H%M%S"), self.seq),
            media: fallback.map(|m| m.id.clone()).unwrap_or_default(),
            title: fallback.map(|m| m.title.clone()).unwrap_or_else(|| "Standby".into()),
            kind: fallback.map(|m| m.kind).unwrap_or(MediaKind::Image),
            origin: if fallback.is_some() { Origin::Filler } else { Origin::Slate },
            category: None,
            block: None,
            block_title: None,
            block_key: None,
            playlist: None,
            rule: None,
            start: now,
            duration_ms: fallback.map(|m| m.play_duration().min(ms)).filter(|d| *d > 0).unwrap_or(ms),
            seek_ms: 0,
            truncated: false,
            optional: true,
            priority: -1000,
            fixed_start: None,
            fade_in_ms: 0,
            fade_out_ms: 0,
            cursor_after: None,
            skip_on_manual: true,
            end_at: None,
        }
    }

    /// Next item that will play (queue first).
    pub fn peek_next(&self) -> Option<&RundownItem> {
        self.queue.front().or_else(|| if self.manual { None } else { self.rundown.items.first() })
    }

    /// What will play after the current item, in order: the queue, then
    /// the rundown (unless manual).
    pub fn upcoming(&self) -> impl Iterator<Item = &RundownItem> {
        let planned: &[RundownItem] = if self.manual { &[] } else { &self.rundown.items };
        self.queue.iter().chain(planned.iter())
    }

    /// Next main item belonging to another block than `current`.
    pub fn next_program(&self, current: Option<&RundownItem>) -> Option<&RundownItem> {
        let key = current.and_then(|c| c.block_key.clone());
        self.rundown.items.iter().find(|i| i.origin == Origin::Main && (key.is_none() || i.block_key != key))
    }

    /// Next programme while nothing is on air (channel stopped): the item at
    /// the front of the rundown counts as the current one once its start
    /// has passed, as it would air on Start.
    pub fn next_program_idle(&self, now: WallTime) -> Option<&RundownItem> {
        match self.rundown.items.first() {
            Some(f) if f.start <= now => {
                let key = f.block_key.clone();
                self.rundown.items[1..].iter().find(|i| i.origin == Origin::Main && (key.is_none() || i.block_key != key))
            }
            _ => self.next_program(None),
        }
    }

    /// The rundown fell behind `now`: nothing advances it while the channel
    /// is stopped, so its front item or next programme lie in the past.
    pub fn is_stale(&self, now: WallTime) -> bool {
        self.rundown.items.first().is_some_and(|f| f.end() <= now) || self.next_program_idle(now).is_some_and(|p| p.start < now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;
    use lvx_core::Dur;
    use lvx_core::config::ChannelConfig;
    use lvx_core::media::MediaItem;
    use lvx_core::schedule::{Block, BlockSource, DayTemplate, Schedule, ScheduleSet, WeekMap};

    fn at(h: u32, m: u32) -> WallTime {
        NaiveDate::from_ymd_opt(2026, 10, 21).unwrap().and_hms_opt(h, m, 0).unwrap()
    }

    fn data() -> ChannelData {
        let mut d = ChannelData::new(".".into(), ChannelConfig::new("t"));
        for (id, mins) in [("a", 25), ("b", 25), ("news", 10)] {
            d.library.upsert(MediaItem::new(id, format!("{id}.mp4"), MediaKind::Program, Dur::mins(mins)));
        }
        d.playlists.push(Playlist::new("day").with_media(&["a", "b"]));
        d.playlists.push(Playlist::new("news").with_media(&["news"]));
        let t = |h| chrono::NaiveTime::from_hms_opt(h, 0, 0).unwrap();
        d.schedules = ScheduleSet {
            schedules: vec![Schedule {
                id: "s".into(),
                name: "s".into(),
                activate_at: None,
                enabled: true,
                week: WeekMap { default: Some("d".into()), ..Default::default() },
                exceptions: vec![],
                templates: vec![DayTemplate {
                    id: "d".into(),
                    name: "d".into(),
                    blocks: vec![
                        Block::new("day", Some(t(6)), BlockSource::Playlist { playlist: "day".into(), restart: false }),
                        Block::new("news", Some(t(7)), BlockSource::Playlist { playlist: "news".into(), restart: false }),
                    ],
                }],
            }],
        };
        d
    }

    /// Simulate airing: take items one by one with a given lateness.
    fn run(s: &mut Scheduler, d: &ChannelData, mut now: WallTime, n: usize, late_ms: Ms) -> Vec<(String, WallTime)> {
        let mut aired = vec![];
        for _ in 0..n {
            let Some(it) = s.take_next(d, now) else { break };
            s.on_start(&it);
            let end = add_ms(now, it.duration_ms + late_ms);
            s.replan_soft(d, &it, end);
            aired.push((it.media.clone(), now));
            now = end;
        }
        aired
    }

    #[test]
    fn fixed_block_stays_on_time_despite_lateness() {
        let d = data();
        let mut s = Scheduler::new(PlanState::default(), MemHistory::new());
        s.replan_hard(&d, at(6, 0));
        let aired = run(&mut s, &d, at(6, 0), 12, 5_000);
        let news = aired.iter().find(|(m, _)| m == "news").expect("news aired");
        // two 25-min items (+5 s each), the 10-min gap absorbs the delay
        assert!((news.1 - at(7, 0)).num_seconds().abs() <= 6, "news at {}", news.1);
    }

    /// Jingle rules take turns, one per junction, however often the channel
    /// is replanned, also right after a restart.
    #[test]
    fn jingle_rules_take_turns_through_replans() {
        let mut d = data();
        for id in ["j1", "j2"] {
            d.library.upsert(MediaItem::new(id, format!("{id}.mp4"), MediaKind::Jingle, Dur::secs(10)));
            let rule =
                format!(r#"{{"id":"{id}","trigger":{{"type":"every_n_items","n":1}},"action":{{"type":"jingle","items":["{id}"]}}}}"#);
            d.rules.rules.push(serde_json::from_str(&rule).unwrap());
        }
        d.schedules.schedules[0].templates[0].blocks.truncate(1);
        let mut s = Scheduler::new(PlanState::default(), MemHistory::new());
        let mut now = at(6, 0);
        s.replan_hard(&d, now);
        let mut aired = vec![];
        for _ in 0..8 {
            let Some(it) = s.take_next(&d, now) else { break };
            s.on_start(&it);
            let end = add_ms(now, it.duration_ms);
            s.replan_soft(&d, &it, end);
            s.plan = serde_json::from_str(&serde_json::to_string(&s.plan).unwrap()).unwrap();
            s.replan_hard(&d, end);
            aired.push(it.media.clone());
            now = end;
        }
        assert_eq!(aired, ["a", "j1", "b", "j2", "a", "j1", "b", "j2"]);
    }

    /// Hard replans while the intro of a block is on air (before its first
    /// main item) must not put the intro in again (issue #42).
    #[test]
    fn intro_is_not_repeated_by_replans_before_main_content() {
        let mut d = data();
        d.library.upsert(MediaItem::new("intro", "intro.mp4", MediaKind::Jingle, Dur::secs(10)));
        d.schedules.schedules[0].templates[0].blocks[1].intro = Some("intro".into());
        let mut s = Scheduler::new(PlanState::default(), MemHistory::new());
        let mut now = add_ms(at(7, 0), 5_000);
        s.replan_hard(&d, now);
        let mut aired = vec![];
        for _ in 0..4 {
            let Some(it) = s.take_next(&d, now) else { break };
            s.on_start(&it);
            let end = add_ms(now, it.duration_ms);
            s.replan_soft(&d, &it, end);
            // something replans the channel while the item is on air
            s.replan_hard(&d, end);
            aired.push(it.media.clone());
            now = end;
        }
        assert_eq!(aired.iter().filter(|m| *m == "intro").count(), 1, "aired: {aired:?}");
        assert_eq!(aired[1], "news", "aired: {aired:?}");
    }

    /// An ad at a fixed time that cuts the item on air still airs when the
    /// channel replans during that item and an ident "every N items" is
    /// owed after it (issue #48).
    #[test]
    fn timed_ad_survives_a_replan_with_an_owed_ident() {
        use lvx_core::rules::{Conditions, InsertAction, InsertionRule, SelectMode, TimeConflict, Trigger};
        let mut d = data();
        d.library.upsert(MediaItem::new("ad", "ad.mp4", MediaKind::Ad, Dur::secs(20)));
        d.library.upsert(MediaItem::new("ident", "ident.mp4", MediaKind::Jingle, Dur::secs(10)));
        let rule = |id: &str, trigger, action, optional| InsertionRule {
            time_conflict: Default::default(),
            id: id.into(),
            name: id.into(),
            enabled: true,
            trigger,
            action,
            conditions: Conditions::default(),
            select: SelectMode::Sequential,
            probability: 1.0,
            no_repeat: false,
            priority: 0,
            group: None,
            optional,
            skip_on_manual: true,
        };
        let mut ad = rule(
            "ads",
            Trigger::AtTimes { times: vec![chrono::NaiveTime::from_hms_opt(6, 10, 0).unwrap()] },
            InsertAction::Media { items: vec!["ad".into()] },
            false,
        );
        ad.time_conflict = TimeConflict::Truncate;
        d.rules.rules.push(ad);
        d.rules.rules.push(rule(
            "ident",
            Trigger::EveryNItems { n: 1 },
            InsertAction::Jingle { category: None, items: vec!["ident".into()] },
            true,
        ));
        let mut s = Scheduler::new(PlanState::default(), MemHistory::new());
        s.replan_hard(&d, at(6, 0));
        let a = s.take_next(&d, at(6, 0)).unwrap();
        assert_eq!((a.media.as_str(), a.duration_ms), ("a", 600_000));
        s.on_start(&a);
        s.replan_soft(&d, &a, at(6, 10));
        assert_eq!(s.rundown.items[0].media, "ad");
        // something replans the channel while "a" airs
        s.replan_hard(&d, at(6, 10));
        let next: Vec<&str> = s.rundown.items.iter().take(2).map(|i| i.media.as_str()).collect();
        assert_eq!(next, ["ad", "ident"]);
        assert_eq!(s.rundown.items[0].start, at(6, 10));
    }

    /// A one-block day of playlist "day" and a scene rule after its passes.
    fn scene_day() -> ChannelData {
        use lvx_core::rules::{Conditions, InsertAction, InsertionRule, SelectMode, Trigger};
        let mut d = data();
        d.library.upsert(MediaItem::scene("sc", MediaKind::Program, Dur::secs(60), lvx_core::media::Scene::default()));
        d.rules.rules.push(InsertionRule {
            time_conflict: Default::default(),
            id: "r".into(),
            name: "r".into(),
            enabled: true,
            trigger: Trigger::AfterPlaylist { playlist: "day".into() },
            action: InsertAction::Scene { items: vec!["sc".into()], duration: None, until: None, max: None },
            conditions: Conditions::default(),
            select: SelectMode::Sequential,
            probability: 1.0,
            no_repeat: true,
            priority: 0,
            group: None,
            optional: true,
            skip_on_manual: true,
        });
        let blocks = &mut d.schedules.schedules[0].templates[0].blocks;
        blocks.truncate(1);
        blocks[0].start = chrono::NaiveTime::from_hms_opt(0, 0, 0);
        d
    }

    #[test]
    fn scene_after_playlist_airs_after_every_pass() {
        let d = scene_day();
        let mut s = Scheduler::new(PlanState::default(), MemHistory::new());
        s.replan_hard(&d, at(6, 0));
        let aired = run(&mut s, &d, at(6, 0), 60, 0);
        let seq: Vec<&str> = aired.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(seq.windows(3).filter(|w| w == &["a", "b", "sc"]).count(), 20, "{seq:?}");
    }

    #[test]
    fn scene_after_playlist_survives_a_replan_during_the_last_entry() {
        let d = scene_day();
        let mut s = Scheduler::new(PlanState::default(), MemHistory::new());
        s.replan_hard(&d, at(6, 0));
        let a = s.take_next(&d, at(6, 0)).unwrap();
        s.on_start(&a);
        s.replan_soft(&d, &a, at(6, 25));
        let b = s.take_next(&d, at(6, 25)).unwrap();
        assert_eq!(b.media, "b");
        s.on_start(&b);
        // rules or playlists saved while the last entry airs
        s.replan_hard(&d, at(6, 50));
        let next: Vec<&str> = s.rundown.items.iter().take(3).map(|i| i.media.as_str()).collect();
        assert_eq!(next, ["sc", "a", "b"]);
        // …but not again once the scene aired
        let sc = s.take_next(&d, at(6, 50)).unwrap();
        s.on_start(&sc);
        s.replan_hard(&d, at(6, 51));
        assert_eq!(s.rundown.items[0].media, "a");
    }

    /// Playlist "day" of ten-minute clips airing endlessly.
    fn sequential_day(ids: &[&str]) -> ChannelData {
        let mut d = data();
        for id in ["a", "b", "c", "d", "e", "f", "new"] {
            d.library.upsert(MediaItem::new(id, format!("{id}.mp4"), MediaKind::Program, Dur::mins(10)));
        }
        d.playlists[0] = Playlist::new("day").with_media(ids);
        d.config.planning.mode = lvx_core::planner::PlanMode::Sequential { playlist: "day".into() };
        d
    }

    fn upcoming(s: &Scheduler, n: usize) -> Vec<&str> {
        s.rundown.items.iter().take(n).map(|i| i.media.as_str()).collect()
    }

    /// Clips added or removed while the playlist airs: the broadcast goes on
    /// from the same place, nothing is repeated or skipped.
    #[test]
    fn edited_playlist_continues_from_the_same_clip() {
        let cases: [(&[&str], &[&str]); 6] = [
            (&["new", "a", "b", "c", "d"], &["c", "d", "new", "a"]),
            (&["b", "c", "d"], &["c", "d", "b"]),
            (&["a", "c", "d"], &["c", "d", "a"]),
            (&["a", "b", "d"], &["d", "a", "b"]),
            (&["a", "b", "new", "c", "d"], &["new", "c", "d", "a"]),
            (&["a", "b", "c", "d", "new"], &["c", "d", "new", "a"]),
        ];
        for (edited, expected) in cases {
            let mut d = sequential_day(&["a", "b", "c", "d"]);
            let mut s = Scheduler::new(PlanState::default(), MemHistory::new());
            s.replan_hard(&d, at(6, 0));
            let aired = run(&mut s, &d, at(6, 0), 2, 0);
            assert_eq!(aired[1].0, "b");
            d.playlists[0].entries = Playlist::new("day").with_media(edited).entries;
            s.replan_hard(&d, at(6, 20));
            assert_eq!(upcoming(&s, expected.len()), expected, "{edited:?}");
            // a second replan with the same playlist moves nothing
            s.replan_hard(&d, at(6, 20));
            assert_eq!(upcoming(&s, expected.len()), expected, "{edited:?}");
        }
    }

    /// The same for a shuffled playlist: the pass on air keeps its order.
    #[test]
    fn edited_shuffled_playlist_repeats_nothing_in_its_pass() {
        for seed in 0..20 {
            let mut d = sequential_day(&["a", "b", "c", "d", "e", "f"]);
            d.playlists[0].shuffle = true;
            d.config.planning.seed = seed;
            let mut s = Scheduler::new(PlanState::default(), MemHistory::new());
            s.replan_hard(&d, at(6, 0));
            let rest: Vec<String> = upcoming(&s, 6)[3..].iter().map(|m| m.to_string()).collect();
            run(&mut s, &d, at(6, 0), 3, 0);
            d.playlists[0].entries.insert(0, lvx_core::playlist::PlaylistEntry::new("new"));
            s.replan_hard(&d, at(6, 30));
            let next: Vec<&str> = upcoming(&s, 4).into_iter().filter(|m| *m != "new").take(3).collect();
            assert_eq!(next, rest, "seed {seed}");
        }
    }

    #[test]
    fn stopped_rundown_goes_stale_and_replans_to_a_future_programme() {
        let d = data();
        let mut s = Scheduler::new(PlanState::default(), MemHistory::new());
        s.replan_hard(&d, at(6, 0));
        // just planned: the front item is "current", the next programme is ahead
        assert!(!s.is_stale(at(6, 1)));
        assert!(s.next_program_idle(at(6, 1)).is_some_and(|p| p.start > at(6, 1)));
        // stopped for an hour: nothing advanced the rundown
        let later = at(7, 20);
        assert!(s.is_stale(later));
        s.replan_hard(&d, later);
        assert!(!s.is_stale(later));
        let next = s.next_program_idle(later).expect("next programme");
        assert!(next.start >= later, "next programme at {} is in the past", next.start);
    }

    /// Started over in the afternoon: the first block first, the blocks whose
    /// time passed after it, the next fixed start on time — also through
    /// replans and a restart of the program.
    #[test]
    fn schedule_starts_over_from_its_first_block() {
        let mut d = data();
        let t = |h| chrono::NaiveTime::from_hms_opt(h, 0, 0);
        d.schedules.schedules[0].templates[0].blocks.push(Block::new(
            "evening",
            t(18),
            BlockSource::Playlist { playlist: "news".into(), restart: false },
        ));
        let mut s = Scheduler::new(PlanState::default(), MemHistory::new());
        s.replan_hard(&d, at(6, 0));
        let a = s.take_next(&d, at(6, 0)).unwrap();
        s.on_start(&a);
        let q = s.manual_item(&d, "news", at(6, 0)).unwrap();
        s.queue.push_back(q);
        s.manual = true;

        s.restart_schedule(&d, at(15, 0));
        assert!(!s.manual && s.queue.is_empty());
        let mut now = at(15, 0);
        let mut aired = vec![];
        for _ in 0..400 {
            let Some(it) = s.take_next(&d, now) else { break };
            s.on_start(&it);
            let end = add_ms(now, it.duration_ms);
            s.replan_soft(&d, &it, end);
            s.plan = serde_json::from_str(&serde_json::to_string(&s.plan).unwrap()).unwrap();
            s.replan_hard(&d, end);
            aired.push((it.block.clone().unwrap_or_default(), it.media.clone(), now));
            now = end;
            if now > at(18, 5) {
                break;
            }
        }
        let first: Vec<_> = aired.iter().take(3).map(|(b, m, t)| (b.as_str(), m.as_str(), *t)).collect();
        assert_eq!(first, [("day", "a", at(15, 0)), ("day", "b", at(15, 25)), ("news", "news", at(15, 50))]);
        let evening = aired.iter().find(|(b, m, _)| b == "evening" && m == "news").expect("evening aired");
        assert_eq!(evening.2, at(18, 0));
    }

    /// Before the first fixed start of the day the grid starts over at once.
    #[test]
    fn schedule_starts_over_before_its_first_time() {
        let d = data();
        let mut s = Scheduler::new(PlanState::default(), MemHistory::new());
        s.restart_schedule(&d, at(3, 0));
        let it = s.take_next(&d, at(3, 0)).unwrap();
        assert_eq!((it.block.as_deref(), it.media.as_str(), it.start), (Some("day"), "a", at(3, 0)));
        let news = s.rundown.items.iter().find(|i| i.media == "news").unwrap();
        assert_eq!(news.start, at(7, 0));
    }

    #[test]
    fn sequential_playlist_starts_over() {
        let mut d = data();
        d.config.planning.mode = lvx_core::planner::PlanMode::Sequential { playlist: "day".into() };
        let mut s = Scheduler::new(PlanState::default(), MemHistory::new());
        s.replan_hard(&d, at(6, 0));
        let a = s.take_next(&d, at(6, 0)).unwrap();
        s.on_start(&a);
        s.replan_soft(&d, &a, at(6, 25));
        assert_eq!(s.rundown.items[0].media, "b");
        s.restart_schedule(&d, at(6, 10));
        assert_eq!(s.take_next(&d, at(6, 10)).unwrap().media, "a");
    }

    #[test]
    fn queue_and_manual_mode() {
        let d = data();
        let mut s = Scheduler::new(PlanState::default(), MemHistory::new());
        s.replan_hard(&d, at(6, 0));
        let q = s.manual_item(&d, "news", at(6, 0)).unwrap();
        s.queue.push_back(q);
        assert_eq!(s.take_next(&d, at(6, 0)).unwrap().media, "news");
        s.manual = true;
        assert!(s.take_next(&d, at(6, 10)).is_none());
        s.manual = false;
        assert_eq!(s.take_next(&d, at(6, 10)).unwrap().media, "a");
    }

    #[test]
    fn skipped_item_stays_skipped_after_replans() {
        let d = data();
        let mut s = Scheduler::new(PlanState::default(), MemHistory::new());
        s.replan_hard(&d, at(6, 0));
        let a = s.take_next(&d, at(6, 0)).unwrap();
        assert_eq!(a.media, "a");
        s.on_start(&a);
        let b = s.rundown.items.iter().find(|i| i.media == "b").unwrap().uid.clone();
        assert_eq!(s.skip_item(&b).unwrap().media, "b");
        assert!(s.skip_item(&b).is_none(), "already skipped");
        s.replan_soft(&d, &a, at(6, 25));
        s.replan_hard(&d, at(6, 25));
        assert_ne!(s.rundown.items[0].media, "b", "the skip survives replans");
        // a queued item is simply removed
        let q = s.manual_item(&d, "news", at(6, 0)).unwrap();
        let uid = q.uid.clone();
        s.queue.push_back(q);
        assert!(s.skip_item(&uid).is_some());
        assert!(s.queue.is_empty());
    }

    #[test]
    fn maintenance_holds_the_queue_and_plays_its_media() {
        let d = data();
        let mut s = Scheduler::new(PlanState::default(), MemHistory::new());
        s.replan_hard(&d, at(6, 0));
        let q = s.manual_item(&d, "a", at(6, 0)).unwrap();
        s.queue.push_back(q);
        s.maintenance = Some("news".into());
        assert!(s.take_next(&d, at(6, 0)).is_none(), "nothing but the maintenance media");
        let m = s.standby_item(&d, at(6, 0), 10_000);
        assert_eq!(m.media, "news");
        assert_eq!(m.duration_ms, 10 * 60_000, "played whole, not in standby chunks");
        s.maintenance = Some(String::new());
        assert_ne!(s.standby_item(&d, at(6, 0), 10_000).media, "news");
        s.maintenance = None;
        assert_eq!(s.take_next(&d, at(6, 1)).unwrap().media, "a", "the queue waited");
    }

    #[test]
    fn early_item_for_fixed_block_waits_for_gap_fill() {
        let d = data();
        let mut s = Scheduler::new(PlanState::default(), MemHistory::new());
        s.replan_hard(&d, at(6, 0));
        // pretend everything before news failed instantly
        s.rundown.items.retain(|i| i.media == "news");
        let it = s.take_next(&d, at(6, 30)).unwrap();
        assert_ne!(it.media, "news", "must not start the 07:00 block at 06:30");
    }

    #[test]
    fn ad_break_and_standby() {
        let mut d = data();
        d.library.upsert(MediaItem::new("ad", "ad.mp4", MediaKind::Ad, Dur::secs(30)));
        d.rules.ad_breaks.push(lvx_core::rules::AdBreak {
            id: "brk".into(),
            name: "b".into(),
            items: vec!["ad".into()],
            category: None,
            order: Default::default(),
            duration: None,
            max_spots: None,
            intro: None,
            outro: None,
            fill_category: None,
        });
        let mut s = Scheduler::new(PlanState::default(), MemHistory::new());
        let items = s.ad_break_items(&d, "brk", at(6, 0));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].origin, Origin::Manual);
        let sb = s.standby_item(&d, at(6, 0), 10_000);
        assert!(sb.is_slate());
    }

    /// A grid of blocks that only follow each other: `films` runs for days.
    fn long_block() -> ChannelData {
        let mut d = data();
        for i in 0..20 {
            d.library.upsert(MediaItem::new(format!("f{i}"), format!("f{i}.mp4"), MediaKind::Program, Dur::mins(180)));
        }
        let films: Vec<String> = (0..20).map(|i| format!("f{i}")).collect();
        d.playlists.push(Playlist::new("films").with_media(&films.iter().map(String::as_str).collect::<Vec<_>>()));
        d.schedules.schedules[0].templates[0].blocks =
            ["news", "films", "day"].map(|id| Block::new(id, None, BlockSource::Playlist { playlist: id.into(), restart: false })).to_vec();
        d
    }

    /// An edit replans the rest of the block on air, also when that block
    /// began the day before yesterday or earlier.
    #[test]
    fn an_edit_keeps_a_block_that_runs_for_days() {
        let d = long_block();
        let mut s = Scheduler::new(PlanState::default(), MemHistory::new());
        let mut now = at(6, 0);
        s.replan_hard(&d, now);
        let mut aired = vec![];
        for _ in 0..23 {
            let it = s.take_next(&d, now).expect("something to air");
            s.on_start(&it);
            now = add_ms(now, it.duration_ms);
            s.replan_soft(&d, &it, now);
            s.replan_hard(&d, now); // rules saved while it airs
            aired.push(it.media);
        }
        let mut want = vec!["news".to_string()];
        want.extend((0..20).map(|i| format!("f{i}")));
        want.extend(["a".into(), "b".into()]);
        assert_eq!(aired, want);
    }

    /// The same without edits: the block after the long one is the next of
    /// its own day.
    #[test]
    fn a_block_that_ran_for_days_is_followed_by_the_next_one() {
        let d = long_block();
        let mut s = Scheduler::new(PlanState::default(), MemHistory::new());
        s.replan_hard(&d, at(6, 0));
        let aired = run(&mut s, &d, at(6, 0), 23, 0);
        let last: Vec<_> = aired[20..].iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(last, ["f19", "a", "b"]);
    }

    /// A block left days ago (manual mode since) is not picked up again once
    /// fixed blocks have started: the grid is joined by the clock.
    #[test]
    fn a_block_left_days_ago_gives_way_to_the_clock() {
        let d = data();
        let mut s = Scheduler::new(PlanState::default(), MemHistory::new());
        s.replan_hard(&d, at(6, 0));
        run(&mut s, &d, at(6, 0), 1, 0);
        s.replan_hard(&d, at(7, 0) + chrono::Duration::days(4));
        let first = &s.rundown.items[0];
        assert_eq!((first.media.as_str(), first.block_key.as_deref()), ("news", Some("2026-10-25:news")));
    }
}
