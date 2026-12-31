//! Videos screen: playlists put together into separate files with graphics
//! over them, and the finished files (exports of the air as well).
//!
//! The form edits a draft; its contents and preview picture come from the
//! server for the draft as it is, saved or not. The video's own graphics
//! are edited in the graphics editor and saved apart: the draft always
//! goes out with their latest copy.

use std::collections::HashMap;

use chrono::NaiveTime;
use serde_json::{Value, json};
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};

use lvx_core::graphics::GraphicsConfig;
use lvx_core::rules::RuleSet;
use lvx_core::rundown::Origin;
use lvx_core::schedule::ScheduleSet;
use lvx_core::video::VideoProject;

use super::export_format::{self, Choices};
use super::graphics::scope::{self, Scope};
use super::{Ctx, vec_model, with};
use crate::fmt::hms;
use crate::logic::rule_check::{action_text, trigger_text};
use crate::net::Msg;
use crate::net::api::enc;
use crate::shell::{AppWindow, ExportRow, VideoItemRow, VideoRow, VideoRuleRow, Videos};

/// Width of the preview picture asked from the server.
const FRAME_WIDTH: u32 = 960;

#[derive(Default)]
pub struct VideosState {
    /// The list came from the server at least once.
    pub loaded: bool,
    selected: Option<String>,
    /// The saved video the draft was made from.
    base: Option<VideoProject>,
    draft: Option<VideoProject>,
    /// The start field holds something that is not a time.
    bad_start: bool,
    /// A video just created: select it when the list arrives.
    pending: Option<String>,
    items: Vec<PlanLine>,
    /// What the shown contents were asked for (stale answers are dropped).
    plan_ticket: u64,
    frame_busy: bool,
    /// The picture changed while the previous one was on its way.
    frame_again: bool,
    frame_ticket: u64,
    /// Video id → its job while it runs.
    renders: HashMap<String, u64>,
    files: Vec<ExportFile>,
}

#[derive(Debug, Clone, serde::Deserialize)]
struct PlanLine {
    #[serde(default)]
    title: String,
    media: String,
    #[serde(default = "listed")]
    origin: Origin,
    at_ms: i64,
    duration_ms: i64,
}

/// A server that does not tell has only what the playlist lists.
fn listed() -> Origin {
    Origin::Main
}

#[derive(serde::Deserialize)]
struct Plan {
    duration_ms: i64,
    items: Vec<PlanLine>,
    #[serde(default)]
    warnings: Vec<String>,
}

#[derive(Debug, Clone, serde::Deserialize)]
struct ExportFile {
    name: String,
    path: String,
    size: u64,
    created: String,
}

impl VideosState {
    pub fn dirty(&self) -> bool {
        self.bad_start || self.draft != self.base
    }
}

pub fn connect(ui: &AppWindow) {
    let g = ui.global::<Videos>();
    g.on_tab_changed(|i| {
        with(move |c| {
            if i == 1 {
                load_files(c);
            }
        })
    });
    g.on_query_edited(|| with(rows));
    g.on_select(|i| with(move |c| select(c, i)));
    g.on_open_create(|| with(|c| open_create(c, None)));
    g.on_validate_new_id(|id| with(move |c| validate_new_id(c, id.as_str())));
    g.on_create(|| with(create));
    g.on_duplicate(|| with(duplicate));
    g.on_remove(|| with(remove));
    g.on_form_changed(|| with(form_changed));
    g.on_seek(|v| with(move |c| seek(c, v as i64)));
    g.on_go_to(|i| {
        with(move |c| {
            let Some(at) = c.videos.items.get(i as usize).map(|l| l.at_ms) else { return };
            if let Some(ui) = c.window() {
                ui.global::<Videos>().set_at_ms(at as f32);
            }
            seek(c, at);
        })
    });
    g.on_channel_toggled(|on| {
        with(move |c| {
            if let Some(v) = c.videos.draft.as_mut() {
                v.channel_graphics = on;
            }
            graphics(c);
            touched(c);
            frame(c);
        })
    });
    g.on_rule_toggled(|id, on| {
        with(move |c| {
            if let Some(v) = c.videos.draft.as_mut() {
                v.hidden_rules.retain(|r| *r != id.as_str());
                if !on {
                    v.hidden_rules.push(id.to_string());
                }
            }
            graphics(c);
            touched(c);
            frame(c);
        })
    });
    g.on_air_rules_toggled(|on| {
        with(move |c| {
            if let Some(v) = c.videos.draft.as_mut() {
                v.channel_rules = on;
            }
            insertions(c);
            touched(c);
            preview(c);
        })
    });
    g.on_insert_rule_toggled(|id, on| {
        with(move |c| {
            if let Some(v) = c.videos.draft.as_mut() {
                v.skipped_rules.retain(|r| *r != id.as_str());
                if !on {
                    v.skipped_rules.push(id.to_string());
                }
            }
            insertions(c);
            touched(c);
            preview(c);
        })
    });
    g.on_open_graphics(|| {
        with(|c| {
            if let Some(id) = c.videos.selected.clone() {
                scope::open(c, Scope::Video(id));
            }
        })
    });
    g.on_save(|| with(|c| save(c, false)));
    g.on_revert(|| {
        with(|c| {
            reset(c);
            refresh(c);
            preview(c);
        })
    });
    g.on_render(|| with(render));
    g.on_cancel_render(|| {
        with(|c| {
            let Some(job) = c.videos.selected.as_ref().and_then(|id| c.videos.renders.get(id)).copied() else { return };
            c.worker.spawn(move |api| {
                api.delete(&format!("/jobs/{job}"))?;
                Ok(Msg::Apply(Box::new(|_| {})))
            });
        })
    });
    g.on_files_reload(|| with(load_files));
    g.on_file_action(|a, name| with(move |c| file_action(c, a.as_str(), name.to_string())));
}

pub fn apply_prefs(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    if let Some(w) = c.prefs.panels.get("videos.list") {
        ui.global::<Videos>().set_list_width(*w);
    }
}

fn name_of(v: &VideoProject) -> &str {
    if v.name.is_empty() { &v.id } else { &v.name }
}

/// The channel's videos in title order; `all`: whatever the search says.
fn list(c: &Ctx, all: bool) -> Vec<&VideoProject> {
    let q = match c.window() {
        Some(ui) if !all => ui.global::<Videos>().get_query().trim().to_lowercase(),
        _ => String::new(),
    };
    let mut v: Vec<&VideoProject> =
        c.model.videos.iter().filter(|v| q.is_empty() || name_of(v).to_lowercase().contains(&q) || v.id.contains(&q)).collect();
    v.sort_by_key(|v| name_of(v).to_lowercase());
    v
}

/// The videos came from the server.
pub fn loaded(c: &mut Ctx, v: Vec<VideoProject>) {
    c.model.videos = v;
    c.videos.loaded = true;
    refresh(c);
    scope::library_changed(c);
    if c.section() == "videos" {
        preview(c);
    }
}

/// The screen opened.
pub fn opened(c: &mut Ctx) {
    refresh(c);
    preview(c);
    if c.window().is_some_and(|ui| ui.global::<Videos>().get_tab() == 1) {
        load_files(c);
    }
}

/// The draft back to the saved video.
fn reset(c: &mut Ctx) {
    let s = &mut c.videos;
    s.base = s.selected.as_ref().and_then(|id| c.model.videos.iter().find(|v| &v.id == id)).cloned();
    s.draft = s.base.clone();
    s.bad_start = false;
}

/// Something the screen shows changed: the list and the form.
pub fn refresh(c: &mut Ctx) {
    if let Some(id) = c.videos.pending.take() {
        if c.model.videos.iter().any(|v| v.id == id) {
            c.videos.selected = Some(id);
            reset(c);
        } else {
            c.videos.pending = Some(id);
        }
    }
    let gone = c.videos.selected.as_ref().is_some_and(|id| !c.model.videos.iter().any(|v| &v.id == id));
    if gone && c.videos.loaded && !c.videos.dirty() {
        c.videos.selected = None;
    }
    if !c.videos.dirty() {
        reset(c);
    }
    rows(c);
    form(c);
}

fn playlist_name(c: &Ctx, id: &str) -> Option<String> {
    c.model.playlists.iter().find(|p| p.id == id).map(|p| if p.name.is_empty() { p.id.clone() } else { p.name.clone() })
}

/// The list on the left.
fn rows(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Videos>();
    let videos = list(c, false);
    let rows: Vec<VideoRow> = videos
        .iter()
        .map(|v| {
            let playlist = playlist_name(c, &v.playlist);
            VideoRow {
                id: v.id.as_str().into(),
                title: name_of(v).into(),
                problem: match playlist {
                    None => format!("плейлист «{}» не найден", v.playlist),
                    Some(_) => String::new(),
                }
                .into(),
                detail: playlist.map_or("плейлист не найден".to_string(), |p| format!("плейлист «{p}»")).into(),
                progress: c.videos.renders.get(&v.id).map_or(-1.0, |job| super::jobs::find(c, *job).map_or(0.0, |j| j.progress)),
            }
        })
        .collect();
    g.set_selected(match &c.videos.selected {
        // a video the search hides stays open
        Some(id) => videos.iter().position(|v| &v.id == id).map_or(rows.len() as i32, |i| i as i32),
        None => -1,
    });
    g.set_rows(vec_model(rows));
}

fn form(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Videos>();
    g.set_local(c.server_is_local());
    let names: Vec<slint::SharedString> =
        c.model.playlists.iter().map(|p| if p.name.is_empty() { p.id.as_str().into() } else { p.name.as_str().into() }).collect();
    g.set_playlists(vec_model(names));
    g.set_dirty(c.videos.dirty());
    if let Some(v) = c.videos.draft.clone() {
        g.set_f_id(v.id.as_str().into());
        // fields being typed in are left alone
        if g.get_f_name() != name_of(&v) {
            g.set_f_name(name_of(&v).into());
        }
        g.set_f_playlist(c.model.playlists.iter().position(|p| p.id == v.playlist).map_or(-1, |i| i as i32));
        if !c.videos.bad_start {
            g.set_f_clock(v.start.is_some() as i32);
            g.set_f_start(v.start.map(|t| t.format("%H:%M:%S").to_string()).unwrap_or_default().into());
            g.set_e_start("".into());
        }
        g.set_f_library(v.to_library);
        let choices = choices(c);
        g.set_sizes(choices.sizes());
        g.set_rates(choices.rates());
        g.set_qualities(choices.qualities());
        g.set_speeds(choices.speeds());
        g.set_sounds(choices.sounds());
        g.set_f_format(choices.form(&v.format));
    }
    insertions(c);
    graphics(c);
    progress(c);
}

fn choices(c: &Ctx) -> Choices {
    let f = c.videos.base.as_ref().map(|v| v.format.clone()).unwrap_or_default();
    Choices::new(&f, export_format::channel(c))
}

/// The channel's insertion rules as the video takes them.
fn insert_rules(set: &RuleSet, v: &VideoProject) -> Vec<VideoRuleRow> {
    set.rules
        .iter()
        // switched off in the channel: nothing to switch here
        .filter(|r| r.enabled)
        .map(|r| VideoRuleRow {
            id: r.id.as_str().into(),
            name: if r.name.is_empty() { r.id.as_str() } else { r.name.as_str() }.into(),
            detail: format!("{} → {}", trigger_text(&r.trigger), action_text(&r.action)).into(),
            on: !v.skipped_rules.contains(&r.id),
        })
        .collect()
}

/// Programmes of the grid a video can air as, `(id, name)`, in the order of
/// the list shown (which has "none" before them). `chosen` is there even
/// when the grid has lost it.
fn blocks(grid: &ScheduleSet, chosen: Option<&str>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for b in grid.schedules.iter().flat_map(|s| &s.templates).flat_map(|t| &t.blocks) {
        if !out.iter().any(|(id, _)| *id == b.id) {
            out.push((b.id.clone(), if b.title.is_empty() { b.id.clone() } else { b.title.clone() }));
        }
    }
    // two programmes of one name are told apart by their ids
    let names: Vec<String> = out.iter().map(|(_, n)| n.clone()).collect();
    for (id, name) in &mut out {
        if names.iter().filter(|n| *n == name).count() > 1 && id != name {
            *name = format!("{name} ({id})");
        }
    }
    out.sort_by_key(|(_, name)| name.to_lowercase());
    if let Some(id) = chosen.filter(|c| !out.iter().any(|(id, _)| id == c)) {
        out.push((id.to_string(), format!("{id} — нет в сетке")));
    }
    out
}

/// The rules of the air in the form.
fn insertions(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Videos>();
    let Some(v) = c.videos.draft.as_ref() else { return };
    let rules = insert_rules(&c.model.rules, v);
    let on = rules.iter().filter(|r| r.on).count();
    g.set_insert_summary(
        match rules.len() {
            0 => "У канала нет включённых правил вставок.".to_string(),
            n if on == n => format!("Работают как в эфире, правил: {n}."),
            n => format!("Работают как в эфире, правил: {on} из {n}."),
        }
        .into(),
    );
    g.set_insert_rules(vec_model(rules));
    g.set_air_rules(v.channel_rules);
    let blocks = blocks(&c.model.schedules, v.block.as_deref());
    let i = v.block.as_ref().and_then(|b| blocks.iter().position(|(id, _)| id == b)).map_or(0, |i| i as i32 + 1);
    let names = std::iter::once("Не выбрана".into()).chain(blocks.into_iter().map(|(_, n)| n.into()));
    g.set_blocks(vec_model(names.collect()));
    g.set_f_block(i);
}

/// The graphics block of the form.
fn graphics(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Videos>();
    let Some(v) = current(c) else { return };
    let cfg = &c.model.graphics;
    let rules: Vec<VideoRuleRow> = cfg
        .rules
        .iter()
        // switched off in the channel: nothing to switch here
        .filter(|r| r.enabled)
        .map(|r| VideoRuleRow {
            id: r.id.as_str().into(),
            name: if r.name.is_empty() { r.id.as_str() } else { r.name.as_str() }.into(),
            detail: cfg
                .element(&r.element)
                .map(|e| if e.name.is_empty() { e.id.as_str() } else { e.name.as_str() })
                .unwrap_or(&r.element)
                .into(),
            on: !v.hidden_rules.contains(&r.id),
        })
        .collect();
    let on = rules.iter().filter(|r| r.on).count();
    g.set_rules_summary(
        match rules.len() {
            0 => "У канала нет включённых правил показа.".to_string(),
            n if on == n => format!("Показывается по правилам канала: {n}."),
            n => format!("Показывается по правилам канала: {on} из {n}."),
        }
        .into(),
    );
    g.set_rules(vec_model(rules));
    g.set_gfx_channel(v.channel_graphics);
    g.set_gfx_summary(gfx_summary(&v.graphics).into());
}

fn gfx_summary(g: &GraphicsConfig) -> String {
    if g.elements.is_empty() {
        return "Своей графики у ролика нет.".into();
    }
    let on = g.rules.iter().filter(|r| r.enabled).count();
    let always = match g.without_rules().count() {
        0 => String::new(),
        n => format!(" Без правил — {n}: видны весь ролик."),
    };
    format!("Своя графика: элементов — {}, правил показа — {on}.{always}", g.elements.len())
}

/// The draft with the latest graphics: they are saved apart from the form.
fn current(c: &Ctx) -> Option<VideoProject> {
    let mut v = c.videos.draft.clone()?;
    if let Some(saved) = c.model.videos.iter().find(|x| x.id == v.id) {
        v.graphics = saved.graphics.clone();
    }
    Some(v)
}

fn touched(c: &mut Ctx) {
    if let Some(ui) = c.window() {
        ui.global::<Videos>().set_dirty(c.videos.dirty());
    }
}

/// `HH:MM:SS` or `HH:MM`.
fn parse_time(t: &str) -> Option<NaiveTime> {
    let t = t.trim();
    NaiveTime::parse_from_str(t, "%H:%M:%S").or_else(|_| NaiveTime::parse_from_str(t, "%H:%M")).ok()
}

/// The form into the draft.
fn form_changed(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Videos>();
    let Some(mut v) = c.videos.draft.clone() else { return };
    let before = v.clone();
    let name = g.get_f_name().trim().to_string();
    // an empty name is shown as the id: only a real change makes it dirty
    if name != name_of(&v) {
        v.name = name;
    }
    if let Some(p) = usize::try_from(g.get_f_playlist()).ok().and_then(|i| c.model.playlists.get(i)) {
        v.playlist = p.id.clone();
    }
    v.block = usize::try_from(g.get_f_block() - 1)
        .ok()
        .and_then(|i| blocks(&c.model.schedules, before.block.as_deref()).into_iter().nth(i))
        .map(|(id, _)| id);
    if g.get_f_clock() == 0 {
        v.start = None;
        c.videos.bad_start = false;
    } else {
        if g.get_f_start().is_empty() && before.start.is_none() && !c.videos.bad_start {
            g.set_f_start("12:00:00".into());
        }
        match parse_time(g.get_f_start().as_str()) {
            Some(t) => {
                v.start = Some(t);
                c.videos.bad_start = false;
            }
            None => c.videos.bad_start = true,
        }
    }
    g.set_e_start(if c.videos.bad_start { "ЧЧ:ММ:СС" } else { "" }.into());
    v.to_library = g.get_f_library();
    v.format = choices(c).format(&g.get_f_format());
    let contents = v.playlist != before.playlist || v.start != before.start || v.block != before.block;
    let picture = contents || (v.format.width, v.format.height) != (before.format.width, before.format.height);
    c.videos.draft = Some(v);
    touched(c);
    if contents {
        preview(c);
    } else if picture {
        frame(c);
    }
}

pub fn select(c: &mut Ctx, i: i32) {
    let id = usize::try_from(i).ok().and_then(|i| list(c, false).get(i).map(|v| v.id.clone()));
    if id == c.videos.selected && id.is_some() {
        return;
    }
    leave(c, move |c| {
        c.videos.selected = id;
        show_selected(c);
    });
}

/// The selection changed: its saved copy, contents and picture from the
/// beginning.
fn show_selected(c: &mut Ctx) {
    reset(c);
    c.videos.items.clear();
    if let Some(ui) = c.window() {
        let g = ui.global::<Videos>();
        g.set_at_ms(0.0);
        g.set_has_frame(false);
        g.set_frame_error("".into());
        g.set_plan_error("".into());
        g.set_summary("".into());
        g.set_duration_ms(0.0);
        g.set_items(vec_model(vec![]));
        g.set_warnings(vec_model(vec![]));
    }
    refresh(c);
    preview(c);
}

/// Run `f`, asking first when the form has unsaved changes.
fn leave(c: &mut Ctx, f: impl FnOnce(&mut Ctx) + 'static) {
    if !c.videos.dirty() {
        return f(c);
    }
    c.ask(
        "Сохранить изменения ролика?",
        "Изменения выбранного ролика ещё не сохранены.",
        "Не сохранять",
        move |c| {
            reset(c);
            f(c);
        },
    );
}

// ------------------------------------------------------------ contents and picture

/// Contents of the draft, then its picture.
fn preview(c: &mut Ctx) {
    let Some(v) = current(c) else { return };
    let ch = c.model.ch();
    c.videos.plan_ticket += 1;
    let ticket = c.videos.plan_ticket;
    let saved = !c.videos.dirty();
    c.worker.spawn(move |api| {
        let path = format!("/channels/{ch}/videos/{}/plan", v.id);
        // a viewer may look at saved videos only
        let r = if saved {
            api.get::<Plan>(&path)
        } else {
            api.post(&path, &v).and_then(|r| serde_json::from_value::<Plan>(r).map_err(|e| e.to_string()))
        };
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            if c.videos.plan_ticket == ticket {
                planned(c, r);
            }
        })))
    });
}

fn planned(c: &mut Ctx, r: Result<Plan, String>) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Videos>();
    match r {
        Ok(p) => {
            g.set_plan_error("".into());
            g.set_summary(contents_text(&p).into());
            g.set_warnings(vec_model(p.warnings.iter().map(|w| crate::ru::server(w).into()).collect()));
            g.set_duration_ms(p.duration_ms as f32);
            if g.get_at_ms() > p.duration_ms as f32 {
                g.set_at_ms(0.0);
            }
            c.videos.items = p.items;
        }
        Err(e) => {
            g.set_plan_error(crate::ru::server(&e).into());
            g.set_warnings(vec_model(vec![]));
            g.set_duration_ms(0.0);
            g.set_has_frame(false);
            c.videos.items.clear();
        }
    }
    position(c);
    frame(c);
}

fn contents_text(p: &Plan) -> String {
    let inserted = p.items.iter().filter(|i| i.origin != Origin::Main).count();
    let by_rules = if inserted > 0 { format!(", из них вставок: {inserted}") } else { String::new() };
    format!("Длительность {} · элементов: {}{by_rules}", hms(p.duration_ms), p.items.len())
}

/// Index of the item on screen at `at`.
fn item_at(items: &[PlanLine], at: i64) -> Option<usize> {
    items.iter().rposition(|l| l.at_ms <= at)
}

/// Texts and the marked item of the preview position.
fn position(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Videos>();
    let at = g.get_at_ms() as i64;
    let now = item_at(&c.videos.items, at);
    let title = |l: &PlanLine| if l.title.is_empty() { l.media.clone() } else { l.title.clone() };
    g.set_at_text(format!("{} / {}", hms(at), hms(g.get_duration_ms() as i64)).into());
    g.set_at_title(now.map(|i| title(&c.videos.items[i])).unwrap_or_default().into());
    let rows: Vec<VideoItemRow> = c
        .videos
        .items
        .iter()
        .enumerate()
        .map(|(i, l)| VideoItemRow {
            title: title(l).into(),
            at: hms(l.at_ms).into(),
            duration: hms(l.duration_ms).into(),
            inserted: l.origin != Origin::Main,
            current: Some(i) == now,
        })
        .collect();
    g.set_items(super::same_rows(g.get_items(), rows));
}

fn seek(c: &mut Ctx, _at: i64) {
    position(c);
    frame(c);
}

/// Ask for the picture at the slider; while one is on its way only the
/// last position is remembered.
fn frame(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Videos>();
    if c.videos.items.is_empty() {
        g.set_frame_loading(false);
        return;
    }
    if c.videos.frame_busy {
        c.videos.frame_again = true;
        return;
    }
    let Some(v) = current(c) else { return };
    let ch = c.model.ch();
    let at = (g.get_at_ms() as i64).max(0);
    let saved = !c.videos.dirty();
    c.videos.frame_busy = true;
    c.videos.frame_ticket += 1;
    let ticket = c.videos.frame_ticket;
    let id = v.id.clone();
    g.set_frame_loading(true);
    let api = c.worker.api().patient(60);
    c.worker.spawn(move |_| {
        let path = format!("/channels/{ch}/videos/{}/frame.jpg?at={at}&w={FRAME_WIDTH}", v.id);
        let r = if saved { api.get_bytes(&path) } else { api.post_bytes(&path, &v) };
        let r = r.and_then(|b| crate::net::poller::decode_jpeg(&b).ok_or_else(|| "bad picture".to_string()));
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            // another channel was opened meanwhile
            if c.videos.frame_ticket != ticket || c.model.ch() != ch {
                return;
            }
            c.videos.frame_busy = false;
            let Some(ui) = c.window() else { return };
            let g = ui.global::<Videos>();
            g.set_frame_loading(false);
            if c.videos.selected.as_deref() == Some(id.as_str()) {
                match r {
                    Ok(f) => {
                        let b = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&f.rgba, f.width, f.height);
                        g.set_frame(Image::from_rgba8(b));
                        g.set_has_frame(true);
                        g.set_frame_error("".into());
                    }
                    Err(e) => g.set_frame_error(format!("Кадр не получился: {}", crate::ru::server(&e)).into()),
                }
            }
            if std::mem::take(&mut c.videos.frame_again) {
                frame(c);
            }
        })))
    });
}

// ------------------------------------------------------------ editing

/// Ctrl+S on this screen.
pub fn shortcut(c: &mut Ctx, name: &str) {
    if name == "save" && c.videos.dirty() {
        save(c, false);
    }
}

/// Save the form; `then_render`: and make the file of it.
fn save(c: &mut Ctx, then_render: bool) {
    if c.videos.bad_start {
        c.toast("Исправьте время начала ролика: ЧЧ:ММ:СС", true);
        return;
    }
    let Some(v) = current(c) else { return };
    let ch = c.model.ch();
    c.worker.spawn(move |api| {
        api.put(&format!("/channels/{ch}/videos/{}", v.id), &v)?;
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            if c.model.ch() != ch {
                return;
            }
            let name = name_of(&v).to_string();
            match c.model.videos.iter_mut().find(|x| x.id == v.id) {
                Some(x) => *x = v.clone(),
                None => c.model.videos.push(v.clone()),
            }
            if c.videos.base.as_ref().is_some_and(|b| b.id == v.id) {
                // changes made while it was being saved stay
                if current(c).as_ref() == Some(&v) {
                    c.videos.draft = Some(v.clone());
                }
                c.videos.base = Some(v.clone());
            }
            refresh(c);
            if then_render {
                start(c, v.id);
            } else {
                c.toast(format!("Ролик «{name}» сохранён"), false);
            }
        })))
    });
}

fn render(c: &mut Ctx) {
    if c.videos.dirty() {
        return save(c, true);
    }
    if let Some(id) = c.videos.selected.clone() {
        start(c, id);
    }
}

fn start(c: &mut Ctx, id: String) {
    let ch = c.model.ch();
    c.worker.spawn(move |api| {
        let r = api.post(&format!("/channels/{ch}/videos/{id}/render"), &json!({}))?;
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            let Some(job) = r["job"].as_u64() else { return };
            super::jobs::started(c, job);
            if c.model.ch() == ch {
                c.videos.renders.insert(id, job);
                rows(c);
                progress(c);
            }
            c.toast("Ролик собирается в фоне, эфир не прерывается", false);
        })))
    });
}

/// The server's jobs moved on.
pub fn jobs_changed(c: &mut Ctx) {
    if c.videos.renders.is_empty() {
        return;
    }
    let ended: Vec<String> = c
        .videos
        .renders
        .iter()
        .filter(|(_, job)| super::jobs::find(c, **job).is_some_and(|j| j.state != "running"))
        .map(|(id, _)| id.clone())
        .collect();
    for id in ended {
        c.videos.renders.remove(&id);
    }
    rows(c);
    progress(c);
}

/// The render of the selected video.
fn progress(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Videos>();
    let Some(job) = c.videos.selected.as_ref().and_then(|id| c.videos.renders.get(id)) else {
        g.set_progress(-1.0);
        return;
    };
    let j = super::jobs::find(c, *job);
    g.set_progress(j.map_or(0.0, |j| j.progress));
    g.set_progress_text(j.map_or("Сборка видео".to_string(), |j| format!("Сборка видео · {}", super::jobs::state_text(j))).into());
}

fn open_create(c: &mut Ctx, playlist: Option<&str>) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Videos>();
    form(c);
    let i = playlist.and_then(|id| c.model.playlists.iter().position(|p| p.id == id));
    let name = i.and_then(|i| playlist_name(c, &c.model.playlists[i].id)).unwrap_or_default();
    let id = if name.is_empty() { String::new() } else { unique_id(c, &crate::logic::slug::slug(&name)) };
    g.set_new_playlist(i.map_or(-1, |i| i as i32));
    g.set_new_name(name.into());
    g.set_new_id(id.into());
    g.set_new_id_error("".into());
    g.set_create_open(true);
}

/// "Make a video" of a playlist.
pub fn from_playlist(c: &mut Ctx, playlist: &str) {
    open_create(c, Some(playlist));
}

/// `id`, or with a number when it is taken.
fn unique_id(c: &Ctx, id: &str) -> String {
    let id = if id.is_empty() { "video" } else { id };
    let free = |x: &String| !c.model.videos.iter().any(|v| &v.id == x);
    std::iter::once(id.to_string()).chain((2..).map(|n| format!("{id}-{n}"))).find(free).unwrap_or_default()
}

fn validate_new_id(c: &mut Ctx, id: &str) {
    let Some(ui) = c.window() else { return };
    let id = id.trim();
    let err = if id.is_empty() {
        ""
    } else if !lvx_core::playlist::valid_id(id) {
        "Допустимы латиница, цифры, «-» и «_»"
    } else if c.model.videos.iter().any(|v| v.id == id) {
        "Ролик с таким идентификатором уже есть"
    } else {
        ""
    };
    ui.global::<Videos>().set_new_id_error(err.into());
}

fn create(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Videos>();
    let id = g.get_new_id().trim().to_string();
    validate_new_id(c, &id);
    let Some(playlist) = usize::try_from(g.get_new_playlist()).ok().and_then(|i| c.model.playlists.get(i)).map(|p| p.id.clone()) else {
        return;
    };
    if id.is_empty() || !g.get_new_id_error().is_empty() {
        return;
    }
    let mut v = VideoProject::new(id, playlist);
    let name = g.get_new_name().trim().to_string();
    if !name.is_empty() {
        v.name = name;
    }
    g.set_create_open(false);
    leave(c, move |c| add(c, v));
}

/// Store a new video and open it.
fn add(c: &mut Ctx, v: VideoProject) {
    let ch = c.model.ch();
    c.worker.spawn(move |api| {
        api.post(&format!("/channels/{ch}/videos"), &v)?;
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            if c.model.ch() != ch {
                return;
            }
            c.toast(format!("Ролик «{}» создан", name_of(&v)), false);
            c.videos.selected = Some(v.id.clone());
            if !c.model.videos.iter().any(|x| x.id == v.id) {
                c.model.videos.push(v);
            }
            if let Some(ui) = c.window() {
                let g = ui.global::<Videos>();
                g.set_query("".into());
                g.set_tab(0);
            }
            show_selected(c);
            if c.section() != "videos" {
                super::shell::navigate(c, "videos");
            }
            scope::library_changed(c);
        })))
    });
}

fn duplicate(c: &mut Ctx) {
    let Some(mut v) = current(c) else { return };
    v.name = format!("{} (копия)", name_of(&v));
    v.id = unique_id(c, &v.id);
    leave(c, move |c| add(c, v));
}

fn remove(c: &mut Ctx) {
    let Some(v) = c.videos.draft.clone() else { return };
    let name = name_of(&v).to_string();
    c.ask(
        &format!("Удалить ролик «{name}»?"),
        "Проект ролика и его графика будут удалены. Уже собранные файлы останутся.",
        "Удалить",
        move |c| {
            c.videos.selected = None;
            show_selected(c);
            let ch = c.model.ch();
            c.change(move |api| {
                api.delete(&format!("/channels/{ch}/videos/{}", v.id))?;
                Ok(format!("Ролик «{name}» удалён"))
            });
        },
    );
}

// ------------------------------------------------------------ finished files

/// "Show" of a finished export.
pub fn show_files(c: &mut Ctx) {
    if let Some(ui) = c.window() {
        ui.global::<Videos>().set_tab(1);
    }
    super::shell::navigate(c, "videos");
}

pub fn load_files(c: &mut Ctx) {
    let ch = c.model.ch();
    if ch.is_empty() {
        return;
    }
    if let Some(ui) = c.window() {
        ui.global::<Videos>().set_files_loading(true);
    }
    c.worker.spawn(move |api| {
        let r = api.get::<Vec<ExportFile>>(&format!("/channels/{ch}/exports"));
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            if c.model.ch() != ch {
                return;
            }
            if let Some(ui) = c.window() {
                ui.global::<Videos>().set_files_loading(false);
            }
            match r {
                Ok(v) => c.videos.files = v,
                Err(e) => return c.toast(crate::ru::server(&e), true),
            }
            files(c);
        })))
    });
}

/// `2026-10-21 10:05:09` → `21.10.2026 10:05`.
fn when(created: &str) -> String {
    chrono::NaiveDateTime::parse_from_str(created, "%Y-%m-%d %H:%M:%S")
        .map(|t| t.format("%d.%m.%Y %H:%M").to_string())
        .unwrap_or_else(|_| created.to_string())
}

fn files(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let rows: Vec<ExportRow> = c
        .videos
        .files
        .iter()
        .map(|f| {
            // library paths are relative to the project or absolute
            let tail = format!("exports/{}", f.name);
            let media = c.model.library.iter().find(|m| m.path.replace('\\', "/").ends_with(&tail));
            ExportRow {
                name: f.name.as_str().into(),
                detail: format!("{} · {}", when(&f.created), crate::fmt::bytes(f.size)).into(),
                media: media.map(|m| if m.title.is_empty() { m.id.as_str() } else { m.title.as_str() }).unwrap_or_default().into(),
            }
        })
        .collect();
    ui.global::<Videos>().set_files(vec_model(rows));
}

fn file_action(c: &mut Ctx, action: &str, name: String) {
    let Some(f) = c.videos.files.iter().find(|f| f.name == name).cloned() else { return };
    let r = match action {
        "open" => crate::update::local::open(&f.path),
        "reveal" => crate::update::local::reveal(std::path::Path::new(&f.path)),
        "download" => {
            download(c, name);
            Ok(())
        }
        "delete" => {
            c.ask(
                &format!("Удалить файл «{name}»?"),
                "Файл будет удалён с диска без возможности восстановить.",
                "Удалить",
                move |c| {
                    let ch = c.model.ch();
                    c.worker.spawn(move |api| {
                        api.delete(&format!("/channels/{ch}/exports/{}", enc(&name)))?;
                        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
                            c.toast(format!("Файл «{name}» удалён"), false);
                            load_files(c);
                        })))
                    });
                },
            );
            Ok(())
        }
        _ => Ok(()),
    };
    if let Err(e) = r {
        c.toast(e, true);
    }
}

/// Bring a file made on the server to this computer.
fn download(c: &mut Ctx, name: String) {
    let Some(target) = rfd::FileDialog::new().set_file_name(&name).save_file() else { return };
    let ch = c.model.ch();
    let shown = target.display().to_string();
    super::jobs::transfer(
        c,
        format!("Скачивание «{name}»"),
        None,
        move |api, progress| {
            api.download_to(&format!("/channels/{ch}/exports/{}", enc(&name)), &target, progress)?;
            Ok(Value::Null)
        },
        move |c, r| match r {
            Ok(_) => c.toast(format!("Видео сохранено: {shown}"), false),
            Err(e) => c.toast(format!("Скачивание видео: {e}"), true),
        },
    );
}

/// Snapshot tool: open the `i`-th video at `at` ms.
#[cfg(feature = "snapshot")]
pub fn demo_open(c: &mut Ctx, i: i32, at: i64) {
    select(c, i);
    if let Some(ui) = c.window() {
        ui.global::<Videos>().set_at_ms(at as f32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_and_dates() {
        assert_eq!(parse_time(" 09:30 "), NaiveTime::from_hms_opt(9, 30, 0));
        assert_eq!(parse_time("23:59:59"), NaiveTime::from_hms_opt(23, 59, 59));
        assert_eq!(parse_time("25:00"), None);
        assert_eq!(when("2026-10-21 10:05:09"), "21.10.2026 10:05");
        assert_eq!(when("?"), "?");
    }

    #[test]
    fn the_item_under_the_slider() {
        let l = |at_ms| PlanLine { title: String::new(), media: "a".into(), origin: Origin::Main, at_ms, duration_ms: 1000 };
        let v = [l(0), l(1000), l(2000)];
        assert_eq!(item_at(&v, 0), Some(0));
        assert_eq!(item_at(&v, 1999), Some(1));
        assert_eq!(item_at(&v, 9000), Some(2));
        assert_eq!(item_at(&[], 0), None);
    }

    #[test]
    fn rules_of_the_air_in_a_video() {
        let set: RuleSet = serde_json::from_value(json!({"rules": [
            {"id": "a", "name": "Заставка", "trigger": {"type": "every_n_items", "n": 2}, "action": {"type": "jingle"}},
            {"id": "b", "trigger": {"type": "block_end"}, "action": {"type": "promos", "count": 1}},
            {"id": "off", "enabled": false, "trigger": {"type": "block_end"}, "action": {"type": "jingle"}},
        ]}))
        .unwrap();
        let v = VideoProject { skipped_rules: vec!["b".into()], ..VideoProject::new("v", "p") };
        let rows = insert_rules(&set, &v);
        assert_eq!(rows.iter().map(|r| (r.name.as_str(), r.on)).collect::<Vec<_>>(), [("Заставка", true), ("b", false)]);
        assert!(rows.iter().all(|r| r.detail.contains(" → ")));
        let p: Plan = serde_json::from_value(json!({"duration_ms": 65_000, "items": [
            {"media": "a", "origin": "main", "at_ms": 0, "duration_ms": 60_000},
            {"media": "j", "origin": "rule", "at_ms": 60_000, "duration_ms": 5_000},
        ]}))
        .unwrap();
        assert_eq!(contents_text(&p), "Длительность 00:01:05 · элементов: 2, из них вставок: 1");
    }

    #[test]
    fn programmes_a_video_can_air_as() {
        let block = |id: &str, title: &str| json!({"id": id, "title": title, "source": {"type": "media", "items": []}});
        let day = json!([block("news-1", "Новости"), block("film", "Кино"), block("news-2", "Новости"), block("x", "")]);
        let grid: ScheduleSet = serde_json::from_value(json!({"schedules": [{"id": "s", "templates": [
            {"id": "mon", "blocks": day}, {"id": "tue", "blocks": [block("film", "Кино")]},
        ]}]}))
        .unwrap();
        let of = |chosen| blocks(&grid, chosen).into_iter().map(|(_, n)| n).collect::<Vec<_>>();
        assert_eq!(of(Some("film")), ["x", "Кино", "Новости (news-1)", "Новости (news-2)"]);
        assert_eq!(of(Some("gone")).last().unwrap(), "gone — нет в сетке");
    }

    #[test]
    fn a_draft_is_dirty_until_it_is_the_saved_one() {
        let v = VideoProject::new("v", "p");
        let mut s = VideosState { base: Some(v.clone()), draft: Some(v), ..Default::default() };
        assert!(!s.dirty());
        s.draft.as_mut().unwrap().to_library = true;
        assert!(s.dirty());
        s.draft.as_mut().unwrap().to_library = false;
        assert!(!s.dirty());
        s.bad_start = true;
        assert!(s.dirty());
    }
}
