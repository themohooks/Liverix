//! Automation of the channel (`automation.json`): macro chains, "if — then"
//! scenarios, the action schedule, premieres, timecode events inside clips
//! and the protection of the sound.
//!
//! Runs on the actor's tick. Events are read from the channel's own event
//! stream, so every source of an event (items, encoder, signal) is covered
//! without hooks. A chain runs its actions in order; `wait` parks it until
//! its time comes, the channel keeps working meanwhile.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use tokio::sync::broadcast;

use lvx_core::automation::{Action, Automation, Premiere, SignalKind, Trigger, countdown_text};
use lvx_core::graphics::{ElementKind, Manual};
use lvx_core::media::MediaKind;
use lvx_core::rundown::RundownItem;
use lvx_core::{WallTime, diff_ms};

use super::super::Command;
use super::super::events::{Event, EventKind, Level, SignalProblem};
use super::{Runtime, now};

/// Clipping is reported at most this often.
const CLIP_REPORT_EVERY: Duration = Duration::from_secs(60);
/// A moment missed by more than this (the channel was busy, the computer
/// slept) is skipped rather than run late.
const LATE: i64 = 120_000;

struct Chain {
    source: String,
    actions: VecDeque<Action>,
    resume_at: Option<Instant>,
}

#[derive(Default)]
pub(crate) struct AutoState {
    events: Option<broadcast::Receiver<Event>>,
    chains: Vec<Chain>,
    last_tick: Option<WallTime>,
    /// Scenarios whose condition holds (their `after` is owed).
    active: HashSet<String>,
    fired: HashMap<String, Instant>,
    /// Premieres: (id, stage) done — "countdown", "telegram", "start".
    premiere_done: HashSet<(String, &'static str)>,
    /// Cues of the item on air already run: (media, index).
    cues_done: HashSet<(String, usize)>,
    cue_media: String,
    live_on_air: bool,
    clipped_seen: u64,
    clip_reported: Option<Instant>,
    others: Option<(Instant, Vec<(String, Automation)>)>,
}

impl AutoState {
    pub(crate) fn subscribe(&mut self, events: &broadcast::Sender<Event>) {
        self.events = Some(events.subscribe());
    }
}

/// Item and position (ms of the file) on air, for cues.
fn file_position(item: &RundownItem, started: WallTime, offset_ms: i64, t: WallTime) -> i64 {
    item.seek_ms + offset_ms + diff_ms(t, started)
}

impl Runtime {
    fn automation(&self) -> Automation {
        self.shared.data.read().unwrap_or_else(|e| e.into_inner()).automation.clone()
    }

    /// Run a macro (Air › Кнопки, hotkey, the API).
    pub(super) fn run_macro(&mut self, id: &str) -> Result<String, String> {
        let auto = self.automation();
        let m = auto.macro_(id).ok_or_else(|| format!("unknown macro '{id}'"))?;
        let name = if m.name.is_empty() { m.id.clone() } else { m.name.clone() };
        let actions = auto.expand_macro(id);
        let n = actions.len();
        self.push_chain(format!("макрос «{name}»"), actions);
        Ok(format!("macro '{id}': {n} actions"))
    }

    pub(super) fn push_chain(&mut self, source: String, actions: Vec<Action>) {
        if actions.is_empty() {
            return;
        }
        let auto = self.automation();
        let actions = auto.expand(&actions);
        self.auto.chains.push(Chain { source, actions: actions.into(), resume_at: None });
    }

    pub(super) async fn automation_tick(&mut self) {
        let t = now();
        let prev = self.auto.last_tick.replace(t).unwrap_or(t);
        let auto = self.automation();
        if !auto.paused {
            self.scenario_events(&auto);
            self.timed_actions(&auto, prev, t);
            self.premieres(&auto, t).await;
            self.cues(t).await;
        } else if let Some(rx) = &mut self.auto.events {
            while rx.try_recv().is_ok() {}
        }
        // overload is reported even while the automation is paused
        self.clipping();
        self.run_chains().await;
    }

    // ------------------------------------------------------- scenarios

    fn scenario_events(&mut self, auto: &Automation) {
        let mut events = Vec::new();
        if let Some(rx) = &mut self.auto.events {
            loop {
                match rx.try_recv() {
                    Ok(ev) => events.push(ev.kind),
                    Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
        }
        for kind in events {
            // a live input: a stream item on air
            if let EventKind::ItemStarted { item } = &kind {
                let live = item.kind == MediaKind::Stream;
                if live != self.auto.live_on_air {
                    self.auto.live_on_air = live;
                    self.scenarios_on(auto, &if live { Trigger::LiveStarted } else { Trigger::LiveEnded }, None);
                }
            }
            if matches!(kind, EventKind::Stopped) && self.auto.live_on_air {
                self.auto.live_on_air = false;
                self.scenarios_on(auto, &Trigger::LiveEnded, None);
            }
            let item = match &kind {
                EventKind::ItemStarted { item } => Some(item.clone()),
                _ => None,
            };
            let trigger = match &kind {
                EventKind::ItemStarted { .. } => None,
                EventKind::Started => Some(Trigger::AirStarted),
                EventKind::Stopped => Some(Trigger::AirStopped),
                EventKind::EncoderStarted { .. } => Some(Trigger::EncoderUp),
                EventKind::EncoderStopped { .. } => Some(Trigger::EncoderDown),
                EventKind::SignalProblem { problem } => Some(Trigger::SignalProblem {
                    problem: Some(match problem {
                        SignalProblem::Silence => SignalKind::Silence,
                        SignalProblem::Black => SignalKind::Black,
                        SignalProblem::Freeze => SignalKind::Freeze,
                    }),
                }),
                EventKind::SignalRestored { .. } => Some(Trigger::SignalRestored),
                _ => continue,
            };
            match trigger {
                Some(tr) => self.scenarios_on(auto, &tr, None),
                None => self.scenarios_on(auto, &Trigger::ItemStarted { filter: Default::default() }, item.as_ref()),
            }
        }
    }

    /// Fire the scenarios matching an event; for items, also close those
    /// whose condition no longer holds.
    pub(super) fn scenarios_on(&mut self, auto: &Automation, ev: &Trigger, item: Option<&RundownItem>) {
        for s in auto.scenarios.iter().filter(|s| s.enabled) {
            let hit = match (&s.when, ev, item) {
                (Trigger::ItemStarted { filter }, Trigger::ItemStarted { .. }, Some(it)) => {
                    filter.matches(&it.media, &it.title, it.kind, it.category.as_deref())
                }
                (Trigger::ItemStarted { .. }, _, _) => continue,
                (Trigger::SignalProblem { problem: None }, Trigger::SignalProblem { .. }, _) => true,
                (a, b, _) => a == b,
            };
            // the opposite event ends a condition
            let ends = matches!(
                (&s.when, ev),
                (Trigger::LiveStarted, Trigger::LiveEnded)
                    | (Trigger::SignalProblem { .. }, Trigger::SignalRestored)
                    | (Trigger::EncoderDown, Trigger::EncoderUp)
                    | (Trigger::AirStarted, Trigger::AirStopped)
            ) || (matches!(s.when, Trigger::ItemStarted { .. }) && !hit);
            if hit {
                let cooled = s.cooldown_secs == 0
                    || self.auto.fired.get(&s.id).is_none_or(|t| t.elapsed() >= Duration::from_secs(s.cooldown_secs as u64));
                // an item scenario that keeps matching does not fire again
                let repeat = matches!(s.when, Trigger::ItemStarted { .. }) && self.auto.active.contains(&s.id);
                if cooled && !repeat {
                    self.auto.fired.insert(s.id.clone(), Instant::now());
                    let name = if s.name.is_empty() { s.id.clone() } else { s.name.clone() };
                    self.emit(Level::Info, EventKind::Message { text: format!("Сценарий «{name}»: {}", s.when.label()) });
                    self.push_chain(format!("сценарий «{name}»"), s.actions.clone());
                }
                self.auto.active.insert(s.id.clone());
            } else if ends && self.auto.active.remove(&s.id) {
                let name = if s.name.is_empty() { s.id.clone() } else { s.name.clone() };
                self.push_chain(format!("сценарий «{name}» (после)"), s.after.clone());
            }
        }
    }

    // -------------------------------------------------- action schedule

    fn timed_actions(&mut self, auto: &Automation, prev: WallTime, t: WallTime) {
        for a in &auto.timers {
            if let Some(at) = a.due(prev, t)
                && diff_ms(t, at) < LATE
            {
                let name = if a.name.is_empty() { a.id.clone() } else { a.name.clone() };
                self.emit(Level::Info, EventKind::Message { text: format!("Действие по расписанию «{name}» ({})", at.format("%H:%M")) });
                self.push_chain(format!("расписание «{name}»"), a.actions.clone());
            }
        }
    }

    // ------------------------------------------------------- premieres

    async fn premieres(&mut self, auto: &Automation, t: WallTime) {
        let others = self.other_automations();
        let channel = self.shared.id.clone();
        // (key, premiere, countdown element on this channel, origin)
        let list: Vec<(String, Premiere, Option<String>, Option<String>)> = {
            let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
            let has = |e: &str| data.graphics.elements.iter().any(|x| x.id == e);
            auto.premieres_for(&channel, &others)
                .filter(|s| s.premiere.enabled)
                .map(|s| (s.key(), s.premiere.clone(), s.countdown_element(&channel, has), s.origin.map(String::from)))
                .collect()
        };
        let mut countdown: Option<(i64, String)> = None;
        for (key, p, element, origin) in &list {
            let left = diff_ms(p.at, t);
            let from = origin.as_ref().map(|o| format!(" с канала {o}")).unwrap_or_default();
            // countdown before the start
            if left > 0 && left <= p.countdown_min as i64 * 60_000 {
                if countdown.as_ref().is_none_or(|(l, _)| left < *l) {
                    countdown = Some((left, p.title.clone()));
                }
                if self.auto.premiere_done.insert((key.clone(), "countdown")) {
                    if let Some(e) = element {
                        self.push_chain(format!("премьера «{}»", p.title), vec![Action::ShowGraphic { element: e.clone() }]);
                    }
                    if !self.has_media(&p.media) {
                        self.emit(
                            Level::Warning,
                            EventKind::Message {
                                text: format!("Премьера «{}»{from}: ролика «{}» нет в медиатеке канала", p.title, p.media),
                            },
                        );
                    }
                }
            }
            // announcement: by the channel the premiere belongs to only
            if origin.is_none()
                && p.telegram_min > 0
                && left > 0
                && left <= p.telegram_min as i64 * 60_000
                && left > p.telegram_min as i64 * 60_000 - LATE
                && self.auto.premiere_done.insert((key.clone(), "telegram"))
            {
                self.telegram(&p.announcement());
            }
            // the start
            if left <= 0 && -left < LATE && self.auto.premiere_done.insert((key.clone(), "start")) {
                if !self.has_media(&p.media) {
                    self.emit(
                        Level::Critical,
                        EventKind::Message {
                            text: format!("Премьера «{}»{from} не вышла: ролика «{}» нет в медиатеке канала", p.title, p.media),
                        },
                    );
                    continue;
                }
                let mut actions = Vec::new();
                if let Some(e) = element {
                    actions.push(Action::AutoGraphic { element: e.clone() });
                }
                actions.push(if p.interrupt {
                    Action::PlayNow { media: p.media.clone() }
                } else {
                    Action::Queue { media: p.media.clone() }
                });
                self.emit(Level::Info, EventKind::Message { text: format!("Премьера «{}»{from}", p.title) });
                self.push_chain(format!("премьера «{}»", p.title), actions);
            }
        }
        let vars =
            [("premiere_countdown", countdown.as_ref().map(|(l, _)| countdown_text(*l))), ("premiere_title", countdown.map(|(_, t)| t))];
        let mut changed = false;
        for (k, v) in vars {
            if self.user_vars.get(k) != v.as_ref() {
                match v {
                    Some(v) => self.user_vars.insert(k.into(), v),
                    None => self.user_vars.remove(k),
                };
                changed = true;
            }
        }
        if changed {
            self.update_graphics_state();
        }
    }

    fn has_media(&self, id: &str) -> bool {
        self.shared.data.read().unwrap_or_else(|e| e.into_inner()).library.get(id).is_some()
    }

    /// Automations of the other channels of the project (simulcast
    /// premieres), read from their folders twice a minute.
    fn other_automations(&mut self) -> Vec<(String, Automation)> {
        if let Some((t, v)) = &self.auto.others
            && t.elapsed() < Duration::from_secs(30)
        {
            return v.clone();
        }
        let dir = self.shared.data.read().unwrap_or_else(|e| e.into_inner()).dir.clone();
        let mut v = Vec::new();
        if let Some(parent) = dir.parent()
            && let Ok(rd) = std::fs::read_dir(parent)
        {
            for e in rd.flatten() {
                let id = e.file_name().to_string_lossy().to_string();
                if id == self.shared.id {
                    continue;
                }
                if let Ok(a) = lvx_core::project::files::read_json::<Automation>(&e.path().join("automation.json")) {
                    v.push((id, a));
                }
            }
        }
        self.auto.others = Some((Instant::now(), v.clone()));
        v
    }

    // ------------------------------------------------------------ cues

    async fn cues(&mut self, t: WallTime) {
        let Some(cur) = &self.on_air else { return };
        if cur.item.media != self.auto.cue_media {
            // a new clip (its continuation after a mid-roll keeps the set)
            self.auto.cue_media = cur.item.media.clone();
            self.auto.cues_done.clear();
        }
        let pos = file_position(&cur.item, cur.started, cur.offset_ms, t);
        let cues = {
            let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
            data.library.get(&cur.item.media).map(|m| m.cues.clone()).unwrap_or_default()
        };
        let media = cur.item.media.clone();
        for (i, c) in cues.iter().enumerate() {
            let at = c.at.ms();
            if pos < at || self.auto.cues_done.contains(&(media.clone(), i)) {
                continue;
            }
            self.auto.cues_done.insert((media.clone(), i));
            // passed long ago (the clip resumed after this point)
            if pos - at > 5_000 {
                continue;
            }
            self.push_chain(format!("таймкод {} «{media}»", c.at), c.actions.clone());
            if let Some(brk) = &c.ad_break {
                self.mid_roll(brk, at).await;
            }
        }
    }

    /// Ad break inside the clip on air: the break, then the clip from `at`.
    async fn mid_roll(&mut self, ad_break: &str, at: i64) {
        let items = {
            let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
            self.sched.ad_break_items(&data, ad_break, now())
        };
        if items.is_empty() {
            self.emit(
                Level::Warning,
                EventKind::Message {
                    text: format!("Рекламный разрыв «{ad_break}»: нет подходящих роликов")
                },
            );
            return;
        }
        let Some(cur) = self.interrupt_current("mid-roll ad break") else { return };
        let mut rest = cur.item.clone();
        let played = at - rest.seek_ms;
        rest.uid = format!("{}-mid{at}", rest.uid);
        rest.seek_ms = at;
        rest.duration_ms = (rest.duration_ms - played).max(1000);
        self.sched.queue.push_front(rest);
        for it in items.into_iter().rev() {
            self.sched.queue.push_front(it);
        }
        self.start_next().await;
    }

    // --------------------------------------------------------- overload

    /// True peaks above 0 dBTP: a warning in the journal with the clip's
    /// title (at most once a minute) and the "signal problem: overload"
    /// scenarios.
    fn clipping(&mut self) {
        if !self.running || !self.output.running() {
            return;
        }
        let levels = self.output.stats().signal;
        if levels.clipped_frames < self.auto.clipped_seen {
            // the encoder was restarted
            self.auto.clipped_seen = levels.clipped_frames;
        }
        if levels.clipped_frames == self.auto.clipped_seen {
            return;
        }
        let n = levels.clipped_frames - self.auto.clipped_seen;
        self.auto.clipped_seen = levels.clipped_frames;
        if self.auto.clip_reported.is_some_and(|t| t.elapsed() < CLIP_REPORT_EVERY) {
            return;
        }
        self.auto.clip_reported = Some(Instant::now());
        let title = self.on_air.as_ref().map(|a| a.item.title.clone()).unwrap_or_default();
        self.emit(Level::Warning, EventKind::Message { text: format!("Перегрузка звука: {n} кадр(ов) выше 0 dBTP · «{title}»") });
        let auto = self.automation();
        if !auto.paused {
            self.scenarios_on(&auto, &Trigger::SignalProblem { problem: Some(SignalKind::Clipping) }, None);
        }
    }

    // ---------------------------------------------------------- chains

    async fn run_chains(&mut self) {
        let mut i = 0;
        while i < self.auto.chains.len() {
            loop {
                let chain = &mut self.auto.chains[i];
                if chain.resume_at.is_some_and(|t| Instant::now() < t) {
                    break;
                }
                chain.resume_at = None;
                let Some(action) = chain.actions.pop_front() else { break };
                let source = chain.source.clone();
                if let Action::Wait { secs } = action {
                    self.auto.chains[i].resume_at = Some(Instant::now() + Duration::from_secs_f64(secs.clamp(0.0, 86_400.0)));
                    continue;
                }
                if let Err(e) = self.run_action(action.clone()).await {
                    self.emit(Level::Warning, EventKind::Message { text: format!("{source}: «{}» не выполнено: {e}", action.label()) });
                }
            }
            if self.auto.chains[i].actions.is_empty() && self.auto.chains[i].resume_at.is_none() {
                self.auto.chains.remove(i);
            } else {
                i += 1;
            }
        }
    }

    async fn run_action(&mut self, a: Action) -> Result<String, String> {
        let cmd = match a {
            Action::PlayNow { media } => Command::PlayNow { media },
            Action::Queue { media } => Command::Queue { media },
            Action::AdBreak { ad_break, now } => Command::AdBreak { ad_break, now },
            Action::Skip => Command::Skip,
            Action::Standby => Command::Standby,
            Action::PauseSchedule => Command::Manual { enabled: true },
            Action::ResumeSchedule => Command::Manual { enabled: false },
            Action::ShowGraphic { element } => Command::Graphic { element, action: Manual::Show },
            Action::HideGraphic { element } => Command::Graphic { element, action: Manual::Hide },
            Action::AutoGraphic { element } => Command::GraphicAuto { element },
            Action::SetVar { key, value } => Command::SetVar { key, value },
            Action::SwitchSchedule { schedule } => Command::SwitchSchedule { schedule },
            Action::RestartEncoder => Command::RestartEncoder,
            Action::StartAir => Command::Start,
            Action::StopAir => Command::Stop,
            Action::SetImage { element, path } => return self.set_image(&element, &path).await,
            Action::Telegram { text } => {
                self.telegram(&text);
                return Ok("sent".into());
            }
            Action::Log { text } => {
                self.emit(Level::Info, EventKind::Message { text });
                return Ok("logged".into());
            }
            Action::PlaySound { path, volume_db } => return self.play_sound(&path, volume_db),
            // expanded / handled by the chain
            Action::Wait { .. } | Action::RunMacro { .. } => return Ok(String::new()),
        };
        Box::pin(self.execute(cmd)).await
    }

    async fn set_image(&mut self, element: &str, path: &str) -> Result<String, String> {
        {
            let mut data = self.shared.data.write().unwrap_or_else(|e| e.into_inner());
            let el = data.graphics.elements.iter_mut().find(|e| e.id == element).ok_or_else(|| format!("unknown element '{element}'"))?;
            match &mut el.kind {
                ElementKind::Image { path: p } => *p = path.to_string(),
                _ => return Err(format!("'{element}' is not an image")),
            }
            data.save().map_err(|e| e.to_string())?;
        }
        Box::pin(self.execute(Command::Reload)).await
    }

    /// Decode `path` (up to 10 minutes) and lay it over the programme.
    pub(super) fn play_sound(&self, path: &str, volume_db: f32) -> Result<String, String> {
        let Some(t) = self.gfx_thread.as_ref() else {
            return Err("звуковые вставки идут через слой графики: включите графику канала".into());
        };
        let file = lvx_core::project::paths::resolve(&self.shared.root, path);
        if !file.is_file() {
            return Err(format!("нет файла {}", file.display()));
        }
        let (inserts, ffmpeg, id) = (t.inserts.clone(), self.shared.app.ffmpeg.ffmpeg.clone(), self.shared.id.clone());
        tokio::spawn(async move {
            let out = lvx_media::process::command(&ffmpeg)
                .args(["-hide_banner", "-loglevel", "error", "-t", "600", "-i"])
                .arg(&file)
                .args(["-vn", "-f", "f32le", "-ar", "48000", "-ac", "2", "-"])
                .stdin(std::process::Stdio::null())
                .output()
                .await;
            match out {
                Ok(o) if o.status.success() && !o.stdout.is_empty() => {
                    let pcm: Vec<f32> = o.stdout.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
                    let mut v = inserts.lock().unwrap_or_else(|e| e.into_inner());
                    v.push(super::super::gfx::Insert::new(pcm.into(), volume_db));
                }
                other => tracing::warn!(channel = %id, file = %file.display(), "sound insert not decoded: {other:?}"),
            }
        });
        Ok("playing".into())
    }

    /// A message to the channel's Telegram chats (in the background).
    pub(super) fn telegram(&self, text: &str) {
        let (cfg, root) = {
            let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
            (data.config.telegram.clone(), self.shared.root.clone())
        };
        if !cfg.active() {
            self.emit(
                Level::Warning,
                EventKind::Message {
                    text: "Telegram не настроен: сообщение автоматизации не отправлено".into()
                },
            );
            return;
        }
        let vars = crate::telegram::message_vars(&self.shared, &self.status_tx.borrow(), None);
        let mut text = text.to_string();
        for (k, v) in &vars {
            text = text.replace(&format!("{{{k}}}"), v);
        }
        let out = crate::telegram::Outgoing {
            token: cfg.token.trim().to_string(),
            chats: cfg.chats.iter().map(|c| c.id.clone()).collect(),
            text,
            html: false,
            silent: false,
            card: None,
            vars,
            frame: None,
            root,
        };
        let id = self.shared.id.clone();
        tokio::task::spawn_blocking(move || {
            for e in crate::telegram::deliver(&out) {
                tracing::warn!(channel = %id, "telegram: {e}");
            }
        });
    }
}
