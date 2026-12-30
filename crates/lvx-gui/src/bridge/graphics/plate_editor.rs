//! Plate editor: an exact preview of the selected plate (a server render
//! of that element alone, cropped to what it draws; a video plate to its
//! whole video frame at a moment of its show), the video's details, and
//! ready-made styles that redesign the plate while keeping its lines' text.

use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::json;
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer, SharedString};

use lvx_core::graphics::{
    Accent, AnimKind, ElementKind, PlateField, PlateLayout, PlateStyle, PlateVideo, ShapeStyle, Side, TextAlign, TextStyle, VAlign,
};

use super::{mutate, props, refresh, s, update_item, with};
use crate::bridge::{Ctx, vec_model};
use crate::net::Msg;
use crate::shell::{AppWindow, Gfx};

/// Margin around the plate in the preview, pixels of the frame.
const MARGIN: u32 = 24;

pub fn connect(ui: &AppWindow) {
    let g = ui.global::<Gfx>();
    g.set_pe_presets(vec_model(PRESETS.iter().map(|(n, _)| s(*n)).collect()));
    g.on_open_plate_editor(|| with(open));
    g.on_plate_preset(|i| with(move |c| apply_preset(c, i.max(0) as usize)));
    g.on_pick_plate_icon(|| with(pick_icon));
    g.on_plate_style_save(|| with(save_style));
    g.on_plate_style_apply(|i| with(move |c| apply_style(c, i.max(0) as usize)));
    g.on_plate_style_remove(|i| with(move |c| remove_style(c, i.max(0) as usize)));
    g.on_pick_plate_video(|| with(pick_video));
    g.on_pick_plate_part(|i| with(move |c| pick_part(c, i == 1)));
    g.on_plate_video_area(|| with(|c| about(c, Defaults::Area)));
    g.on_pe_seek(|_| with(preview));
    g.on_pe_play(|| with(play));
    g.on_pe_frame_changed(|| with(preview));
    g.on_plate_style_export(|i| with(move |c| export_style(c, i.max(0) as usize)));
    g.on_plate_style_import(|| with(import_style));
}

/// What the editor keeps between frames.
#[derive(Default)]
pub struct EditorState {
    /// Video whose details are shown (or being read).
    about: Option<String>,
    /// Entrance and exit files whose lengths are shown (or being read).
    parts_about: Option<(String, String)>,
    /// Playing the show since then.
    play: Option<(Instant, slint::Timer)>,
    /// A preview is being drawn; `again`: the plate changed meanwhile.
    busy: bool,
    again: bool,
}

/// `GET /graphics/video`.
#[derive(Debug, Clone, Deserialize)]
pub(super) struct VideoAbout {
    width: u32,
    height: u32,
    duration_ms: u32,
    codec: String,
    area: [f32; 4],
}

impl VideoAbout {
    pub(super) fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
}

/// What a freshly read video sets in the fields.
#[derive(Clone, Copy, PartialEq)]
enum Defaults {
    None,
    /// Only the text area (the «По картинке» button).
    Area,
    /// A new file: text area, marks A / B at a third and two thirds,
    /// playing in a loop at full size.
    All,
}

fn pick_video(c: &mut Ctx) {
    let Some(path) =
        rfd::FileDialog::new().set_title("Видео для плашки").add_filter("Видео с прозрачностью", &["webm", "mov", "mkv"]).pick_file()
    else {
        return;
    };
    super::use_file(c, path, crate::net::upload::Kind::Asset, |c, path| {
        if let Some(ui) = c.window() {
            let g = ui.global::<Gfx>();
            g.set_pv_path(s(path));
            g.set_pv_on(true);
        }
        about(c, Defaults::All);
    });
}

/// A file of its own for the entrance (`outro` false) or the exit.
fn pick_part(c: &mut Ctx, outro: bool) {
    let title = if outro { "Видео выхода плашки" } else { "Видео входа плашки" };
    let Some(path) = rfd::FileDialog::new().set_title(title).add_filter("Видео с прозрачностью", &["webm", "mov", "mkv"]).pick_file()
    else {
        return;
    };
    super::use_file(c, path, crate::net::upload::Kind::Asset, move |c, path| {
        if let Some(ui) = c.window() {
            let g = ui.global::<Gfx>();
            if outro {
                g.set_pv_outro(s(path));
            } else {
                g.set_pv_intro(s(path));
            }
        }
        super::props_changed(c);
    });
}

/// Read the lengths of the entrance and exit files on the server.
fn about_parts(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Gfx>();
    let files = (g.get_pv_intro().trim().to_string(), g.get_pv_outro().trim().to_string());
    let ch = c.model.ch();
    c.gfx.pe.parts_about = Some(files.clone());
    if ch.is_empty() {
        return;
    }
    let (intro, outro) = files.clone();
    c.worker.spawn(move |api| {
        let len = |path: &str| -> Result<u32, String> {
            if path.is_empty() {
                return Ok(0);
            }
            let url = format!("/channels/{ch}/graphics/video?path={}", super::fonts::encode(path));
            api.get::<VideoAbout>(&url).map(|v| v.duration_ms).map_err(|e| format!("{path}: {e}"))
        };
        let r = (len(&intro), len(&outro));
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            let Some(ui) = c.window() else { return };
            let g = ui.global::<Gfx>();
            if (g.get_pv_intro().trim(), g.get_pv_outro().trim()) != (files.0.as_str(), files.1.as_str()) {
                return;
            }
            let (i, o) = r;
            g.set_pv_intro_ms(*i.as_ref().unwrap_or(&0) as i32);
            g.set_pv_outro_ms(*o.as_ref().unwrap_or(&0) as i32);
            if let Some(e) = i.err().or(o.err()) {
                g.set_pv_error(s(format!("Не читается: {e}")));
            }
            preview(c);
        })))
    });
}

/// Read the chosen video's size, length and visible part on the server.
fn about(c: &mut Ctx, defaults: Defaults) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Gfx>();
    let path = g.get_pv_path().trim().to_string();
    let ch = c.model.ch();
    if path.is_empty() || ch.is_empty() {
        return;
    }
    c.gfx.pe.about = Some(path.clone());
    g.set_pv_error("".into());
    g.set_pv_about(s("Читаю видео…"));
    let url = format!("/channels/{ch}/graphics/video?path={}", super::fonts::encode(&path));
    c.worker.spawn(move |api| {
        let r = api.get::<VideoAbout>(&url);
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            let Some(ui) = c.window() else { return };
            let g = ui.global::<Gfx>();
            if g.get_pv_path().trim() != path {
                return;
            }
            match r {
                Ok(v) => {
                    show_about(&g, &v);
                    super::video_size_known(c, &path, v.size());
                    if defaults != Defaults::None {
                        set_defaults(&g, &v, defaults == Defaults::All);
                        if defaults == Defaults::All {
                            g.set_pe_time((v.duration_ms / 3) as f32);
                        }
                        super::props_changed(c);
                        props(c);
                    }
                }
                Err(e) => {
                    g.set_pv_about("".into());
                    g.set_pv_duration(0);
                    g.set_pv_error(s(format!("Видео не читается: {e}")));
                    if defaults == Defaults::All {
                        // the plate still becomes a video plate: its text shows
                        super::props_changed(c);
                        props(c);
                    }
                }
            }
        })))
    });
}

fn show_about(g: &Gfx, v: &VideoAbout) {
    g.set_pv_about(s(format!(
        "{}×{} · {} с · {}",
        v.width,
        v.height,
        super::fmt_num((v.duration_ms as f32 / 100.0).round() / 10.0),
        v.codec
    )));
    g.set_pv_duration(v.duration_ms as i32);
    g.set_pv_width(v.width as i32);
    g.set_pv_height(v.height as i32);
}

fn set_defaults(g: &Gfx, v: &VideoAbout, all: bool) {
    let n = |x: f32| s(super::fmt_num(x.round()));
    let [x, y, w, h] = v.area;
    g.set_pv_x(n(x));
    g.set_pv_y(n(y));
    g.set_pv_w(n(w));
    g.set_pv_h(n(h));
    if all {
        let d = PlateVideo::new("");
        let sec = |ms: u32| s(super::fmt_num((ms as f32 / 100.0).round() / 10.0));
        g.set_pv_scale(s("100"));
        g.set_pv_mode(0);
        g.set_pv_a(sec(v.duration_ms / 3));
        g.set_pv_b(sec(v.duration_ms * 2 / 3));
        g.set_pv_text_effect(0);
        g.set_pv_text_delay(s(d.text_in.delay_ms.to_string()));
        g.set_pv_text_ms(s(d.text_in.duration_ms.to_string()));
    }
}

/// Play the whole show of a video plate in the preview (again: stop).
fn play(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Gfx>();
    if c.gfx.pe.play.take().is_some() {
        g.set_pe_playing(false);
        return;
    }
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(40), || {
        with(|c| {
            let Some(ui) = c.window() else { return };
            let g = ui.global::<Gfx>();
            let Some((start, _)) = &c.gfx.pe.play else { return };
            let t = start.elapsed().as_millis() as f32;
            let parts = !g.get_pv_intro().trim().is_empty() || !g.get_pv_outro().trim().is_empty();
            let end = (g.get_pv_duration() + if parts { g.get_pv_intro_ms() + g.get_pv_outro_ms() } else { 0 }) as f32;
            if !g.get_pe_open() || t >= end {
                c.gfx.pe.play = None;
                g.set_pe_playing(false);
                g.set_pe_time(end.min(t));
            } else {
                g.set_pe_time(t);
            }
            preview(c);
        })
    });
    c.gfx.pe.play = Some((Instant::now(), timer));
    g.set_pe_playing(true);
    g.set_pe_time(0.0);
}

// ------------------------------------------------------------ the user's styles

/// Names of the saved styles into the editor.
pub fn show_styles(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    ui.global::<Gfx>().set_pe_mine(vec_model(c.prefs.plate_styles.iter().map(|st| s(st.name.clone())).collect()));
}

/// Save the selected plate's design under the typed name (the same name
/// replaces the old style).
fn save_style(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Gfx>();
    let name = g.get_pe_mine_name().trim().to_string();
    if name.is_empty() {
        c.toast("Введите название стиля", true);
        return;
    }
    let Some((sel, _)) = selected_plate(c) else { return };
    let Some(st) = c.gfx.draft.as_ref().and_then(|d| d.elements.get(sel)).and_then(|e| PlateStyle::capture(&name, &e.kind)) else { return };
    let styles = &mut c.prefs.plate_styles;
    let replaced = match styles.iter_mut().find(|x| x.name.eq_ignore_ascii_case(&name)) {
        Some(x) => {
            *x = st;
            true
        }
        None => {
            styles.push(st);
            false
        }
    };
    c.prefs.save();
    g.set_pe_mine_name("".into());
    show_styles(c);
    c.toast(
        if replaced {
            format!("Стиль «{name}» обновлён")
        } else {
            format!("Стиль «{name}» сохранён — он доступен для любой плашки")
        },
        false,
    );
}

fn apply_style(c: &mut Ctx, i: usize) {
    let Some((sel, _)) = selected_plate(c) else { return };
    let Some(st) = c.prefs.plate_styles.get(i).cloned() else { return };
    mutate(c, None, |cfg| {
        if let Some(e) = cfg.elements.get_mut(sel) {
            st.apply(&mut e.kind);
        }
    });
    update_item(c, sel);
    refresh(c);
    c.toast(format!("Стиль «{}» применён — текст строк сохранён", st.name), false);
}

/// Save style `i` as a `.lvxstyle` file (the server packs its files).
fn export_style(c: &mut Ctx, i: usize) {
    let Some(st) = c.prefs.plate_styles.get(i).cloned() else { return };
    let ch = c.model.ch();
    if ch.is_empty() {
        return;
    }
    let file: String = st.name.chars().map(|ch| if r#"\/:*?"<>|"#.contains(ch) { '_' } else { ch }).collect();
    let Some(path) = rfd::FileDialog::new()
        .set_title("Экспорт стиля")
        .set_file_name(format!("{file}.lvxstyle"))
        .add_filter("Стиль плашки", &["lvxstyle"])
        .save_file()
    else {
        return;
    };
    let name = st.name.clone();
    c.worker.spawn(move |api| {
        let r = api
            .patient(300)
            .post_bytes(&format!("/channels/{ch}/graphics/style-export"), &st)
            .and_then(|zip| std::fs::write(&path, zip).map_err(|e| format!("{}: {e}", path.display())));
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| match r {
            Ok(()) => c.toast(format!("Стиль «{name}» сохранён в файл"), false),
            Err(e) => c.toast(format!("Экспорт стиля «{name}»: {e}"), true),
        })))
    });
}

/// Add a style from a `.lvxstyle` file: its files go into the channel, a
/// taken name gets « (2)».
fn import_style(c: &mut Ctx) {
    let Some(path) = rfd::FileDialog::new().set_title("Импорт стиля").add_filter("Стиль плашки", &["lvxstyle", "zip"]).pick_file()
    else {
        return;
    };
    super::use_file(c, path, crate::net::upload::Kind::Asset, |c, stored| {
        let ch = c.model.ch();
        c.worker.spawn(move |api| {
            let r = api
                .patient(300)
                .post(&format!("/channels/{ch}/graphics/style-import"), &json!({ "path": stored }))
                .and_then(|v| serde_json::from_value::<PlateStyle>(v).map_err(|e| e.to_string()));
            Ok(Msg::Apply(Box::new(move |c: &mut Ctx| match r {
                Ok(mut st) => {
                    st.name = free_name(&c.prefs.plate_styles, &st.name);
                    let name = st.name.clone();
                    c.prefs.plate_styles.push(st);
                    c.prefs.save();
                    show_styles(c);
                    c.toast(format!("Стиль «{name}» добавлен в «Мои стили»"), false);
                }
                Err(e) => c.toast(format!("Импорт стиля: {e}"), true),
            })))
        });
    });
}

/// `name`, or `name (2)`, `name (3)`… when taken.
fn free_name(styles: &[PlateStyle], name: &str) -> String {
    let base = if name.trim().is_empty() { "Стиль" } else { name.trim() };
    let taken = |n: &str| styles.iter().any(|s| s.name.eq_ignore_ascii_case(n));
    let mut out = base.to_string();
    let mut k = 2;
    while taken(&out) {
        out = format!("{base} ({k})");
        k += 1;
    }
    out
}

fn remove_style(c: &mut Ctx, i: usize) {
    let Some(name) = c.prefs.plate_styles.get(i).map(|st| st.name.clone()) else { return };
    c.ask(
        "Удалить стиль?",
        &format!("Стиль «{name}» пропадёт из списка. Плашки, к которым он применён, не изменятся."),
        "Удалить",
        move |c| {
            if let Some(j) = c.prefs.plate_styles.iter().position(|st| st.name == name) {
                c.prefs.plate_styles.remove(j);
                c.prefs.save();
            }
            show_styles(c);
        },
    );
}

pub fn open(c: &mut Ctx) {
    // a drag on the canvas whose release was lost would hold every render
    super::drag_end(c);
    if let Some(ui) = c.window() {
        let g = ui.global::<Gfx>();
        g.set_pe_open(true);
        g.set_pe_playing(false);
    }
    c.gfx.pe.play = None;
    c.gfx.pe.about = None;
    c.gfx.pe.parts_about = None;
    // a video plate opens on the frame it holds
    let hold = selected_plate(c).and_then(|(i, _)| match &c.gfx.draft.as_ref()?.elements.get(i)?.kind {
        ElementKind::Plate { video: Some(v), .. } => Some(v.mark_a_ms),
        _ => None,
    });
    if let Some(ui) = c.window() {
        ui.global::<Gfx>().set_pe_time(hold.unwrap_or(0) as f32);
    }
    show_styles(c);
    preview(c);
}

/// Snapshots: the selected plate saved as styles `names`.
#[cfg(feature = "snapshot")]
pub fn demo_styles(c: &mut Ctx, names: &[&str]) {
    let Some((sel, _)) = selected_plate(c) else { return };
    let Some(e) = c.gfx.draft.as_ref().and_then(|d| d.elements.get(sel)) else { return };
    c.prefs.plate_styles = names.iter().filter_map(|n| PlateStyle::capture(n, &e.kind)).collect();
}

/// The selected element, when it is a plate.
fn selected_plate(c: &Ctx) -> Option<(usize, String)> {
    let i = c.gfx.selected?;
    let e = c.gfx.draft.as_ref()?.elements.get(i)?;
    matches!(e.kind, ElementKind::Plate { .. }).then(|| (i, e.id.clone()))
}

/// Render the selected plate alone (when the editor is open).
pub fn preview(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Gfx>();
    if !g.get_pe_open() {
        return;
    }
    let Some((sel, id)) = selected_plate(c) else {
        g.set_pe_open(false);
        return;
    };
    let Some(cfg) = c.gfx.draft.clone() else { return };
    let ch = c.model.ch();
    if ch.is_empty() {
        return;
    }
    // the details of a video typed or chosen elsewhere
    let path = g.get_pv_path().trim().to_string();
    if g.get_pv_on() && !path.is_empty() && c.gfx.pe.about.as_deref() != Some(path.as_str()) {
        about(c, Defaults::None);
    }
    let files = (g.get_pv_intro().trim().to_string(), g.get_pv_outro().trim().to_string());
    if g.get_pv_on() && c.gfx.pe.parts_about.as_ref() != Some(&files) {
        about_parts(c);
    }
    if c.gfx.pe.busy {
        c.gfx.pe.again = true;
        return;
    }
    let Some(el) = cfg.elements.get(sel) else { return };
    c.gfx.pe.busy = true;
    g.set_pe_busy(true);
    let phase = match &el.kind {
        ElementKind::Plate { video: Some(v), .. } => Some(phase(&shown(&g, v), &el.animation, g.get_pe_time().max(0.0) as u32)),
        _ => None,
    };
    let video = phase.is_some();
    let labels: Vec<String> = match &el.kind {
        ElementKind::Plate { fields, .. } => fields.iter().map(|f| f.label.clone()).collect(),
        _ => Vec::new(),
    };
    let (t_ms, hiding_ms) = phase.unwrap_or((None, None));
    // on the frame: the whole picture at a preview size
    let frame = g.get_pe_frame();
    let vars = cfg.vars.clone();
    c.worker.spawn(move |api| {
        let mut body = json!({ "config": cfg, "vars": vars, "elements": [id], "t_ms": t_ms, "hiding_ms": hiding_ms });
        if frame {
            body["width"] = json!(FRAME_W);
        } else if video {
            // all of it, also what is outside the frame: the text area is
            // set on the whole video
            body["whole"] = json!(true);
        }
        let r = api.post_bytes_header(&format!("/channels/{ch}/graphics/render"), &body, "x-lvx-plate-box");
        let (b, header) = r.ok().unzip();
        let header = header.flatten();
        let warnings = warnings(header.as_deref(), &labels);
        // where the plate is on the frame picture: the handles to move it
        let frame_box = header.as_deref().and_then(parse_box).filter(|_| frame);
        let cropped = b.and_then(|b| match header.as_deref().and_then(parse_box) {
            _ if frame => whole(&b),
            Some(bx) if video => crop_to_box(&b, bx),
            _ => crop_to_content(&b),
        });
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            c.gfx.pe.busy = false;
            if std::mem::take(&mut c.gfx.pe.again) {
                preview(c);
            }
            let Some(ui) = c.window() else { return };
            let g = ui.global::<Gfx>();
            g.set_pe_busy(c.gfx.pe.busy);
            g.set_pe_warnings(vec_model(warnings.into_iter().map(SharedString::from).collect()));
            let [bx, by, bw, bh] = frame_box.unwrap_or_default().map(|v| v as f32);
            g.set_pe_box(slint::ModelRc::new(slint::VecModel::from(vec![bx, by, bw, bh])));
            match cropped {
                Some((w, h, rgba)) => {
                    g.set_pe_preview(Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, w, h)));
                    g.set_pe_has_preview(true);
                }
                None => g.set_pe_has_preview(false),
            }
        })))
    });
}

/// The moment `t` ms into a video plate's show as the render API takes
/// it: time since shown, time since it began to leave (past mark B of a
/// mode with an outro).
/// The video as it plays on air: with an entrance / exit of their own,
/// one time line through the files (lengths as read).
fn shown(g: &Gfx, v: &PlateVideo) -> PlateVideo {
    if !v.has_parts() || g.get_pv_duration() <= 0 {
        return v.clone();
    }
    let intro = if v.intro.trim().is_empty() { 0 } else { g.get_pv_intro_ms().max(0) as u32 };
    v.joined(intro, g.get_pv_duration() as u32)
}

fn phase(v: &PlateVideo, anim: &lvx_core::graphics::Animation, t: u32) -> (Option<i64>, Option<i64>) {
    let d_in = if anim.anim_in == AnimKind::None { 0 } else { anim.duration.ms().max(0) };
    if v.mode.has_outro() && t > v.mark_b_ms { (None, Some((t - v.mark_b_ms) as i64)) } else { (Some(d_in + t as i64), None) }
}

/// Largest side of a video plate (as the server draws it).
const MAX_BOX: i64 = 4096;

/// Width of the «На кадре» preview picture.
const FRAME_W: u32 = 960;

/// `x,y,w,h` of the `x-lvx-plate-box` header (before the `;` notes).
fn parse_box(v: &str) -> Option<[i64; 4]> {
    let head = v.split(';').next()?;
    let p: Vec<i64> = head.split(',').filter_map(|x| x.trim().parse().ok()).collect();
    p.try_into().ok()
}

/// What the server noticed about the plate (`;low=i:ratio`, `;unsafe`),
/// told by line name.
fn warnings(header: Option<&str>, labels: &[String]) -> Vec<String> {
    let Some(h) = header else { return Vec::new() };
    let mut out = Vec::new();
    for note in h.split(';').skip(1) {
        if let Some(low) = note.strip_prefix("low=") {
            let (i, ratio) = low.split_once(':').unwrap_or((low, ""));
            let name = i
                .parse::<usize>()
                .ok()
                .and_then(|i| labels.get(i).filter(|l| !l.trim().is_empty()).cloned().or(Some(format!("Строка {}", i + 1))))
                .unwrap_or_default();
            out.push(format!("«{name}» плохо читается на фоне: контраст {ratio}:1, нужно от 3:1"));
        } else if note == "unsafe" {
            out.push("Плашка выходит за безопасную зону титров (90 % кадра)".into());
        }
    }
    out
}

/// PNG → RGBA as it is.
fn whole(png: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let img = image::load_from_memory(png).ok()?.to_rgba8();
    Some((img.width(), img.height(), img.into_raw()))
}

/// PNG → the plate's whole picture (a video plate keeps its frame steady
/// while the video plays; transparent parts stay). What is outside the frame
/// picture is left empty: the text area is counted from the whole video.
fn crop_to_box(png: &[u8], [x, y, w, h]: [i64; 4]) -> Option<(u32, u32, Vec<u8>)> {
    let img = image::load_from_memory(png).ok()?.to_rgba8();
    let (iw, ih) = (img.width() as i64, img.height() as i64);
    if x >= iw || y >= ih || x + w <= 0 || y + h <= 0 || w > MAX_BOX || h > MAX_BOX {
        return None;
    }
    let mut whole = image::RgbaImage::new(w as u32, h as u32);
    image::imageops::replace(&mut whole, &img, -x, -y);
    Some((whole.width(), whole.height(), whole.into_raw()))
}

/// PNG → the box of its visible pixels plus a margin (`None`: nothing drawn).
fn crop_to_content(png: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let img = image::load_from_memory(png).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for (x, y, p) in img.enumerate_pixels() {
        if p[3] > 8 {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
    }
    if x1 < x0 || y1 < y0 {
        return None;
    }
    let (x0, y0) = (x0.saturating_sub(MARGIN), y0.saturating_sub(MARGIN));
    let (x1, y1) = ((x1 + MARGIN).min(w - 1), (y1 + MARGIN).min(h - 1));
    let sub = image::imageops::crop_imm(&img, x0, y0, x1 - x0 + 1, y1 - y0 + 1).to_image();
    Some((sub.width(), sub.height(), sub.into_raw()))
}

fn pick_icon(c: &mut Ctx) {
    let Some(path) =
        rfd::FileDialog::new().set_title("Картинка в плашке").add_filter("Изображения", &["png", "jpg", "jpeg", "webp"]).pick_file()
    else {
        return;
    };
    super::use_file(c, path, crate::net::upload::Kind::Asset, |c, path| {
        if let Some(ui) = c.window() {
            ui.global::<Gfx>().set_pl_icon(s(path));
        }
        super::props_changed(c);
        props(c);
    });
}

// ------------------------------------------------------------ ready-made styles

type Preset = fn(&mut PlateDesign);

/// What a style sets on a plate (its lines keep their text).
struct PlateDesign<'a> {
    fields: &'a mut Vec<PlateField>,
    color: &'a mut String,
    radius: &'a mut f32,
    shape: &'a mut ShapeStyle,
    min_width: &'a mut f32,
    padding_x: &'a mut f32,
    padding_y: &'a mut f32,
    spacing: &'a mut f32,
    align: &'a mut TextAlign,
    layout: &'a mut PlateLayout,
    valign: &'a mut VAlign,
}

impl PlateDesign<'_> {
    /// Text styles of the first and the other lines.
    fn lines(&mut self, first: TextStyle, rest: TextStyle) {
        for (i, f) in self.fields.iter_mut().enumerate() {
            let font = f.style.font.clone();
            f.style = if i == 0 { first.clone() } else { rest.clone() };
            // the chosen font stays: a style is about the look, not the typeface
            f.style.font = font;
            f.align = None;
            f.gap_before = 0.0;
        }
    }

    fn base(&mut self, color: &str, radius: f32, shape: ShapeStyle) {
        *self.color = color.into();
        *self.radius = radius;
        *self.shape = shape;
        *self.layout = PlateLayout::Column;
        *self.valign = VAlign::Center;
        *self.align = TextAlign::Left;
        *self.padding_x = 28.0;
        *self.padding_y = 14.0;
        *self.spacing = 2.0;
        *self.min_width = 420.0;
    }
}

fn text(size: f32, color: &str) -> TextStyle {
    TextStyle { size, color: color.into(), shadow_color: None, padding: 0.0, ..Default::default() }
}

fn bold(size: f32, color: &str) -> TextStyle {
    TextStyle { bold: true, ..text(size, color) }
}

fn shadow(hex: &str, blur: f32, dy: f32) -> ShapeStyle {
    ShapeStyle { shadow_color: Some(hex.into()), shadow_blur: blur, shadow_offset: (0.0, dy), ..Default::default() }
}

const PRESETS: [(&str, Preset); 8] = [
    ("Новости", |d| {
        d.base(
            "#101828E6",
            6.0,
            ShapeStyle {
                gradient: Some("#1E3A8AE6".into()),
                accent: Some(Accent { side: Side::Left, size: 10.0, color: "#E11D48".into() }),
                ..shadow("#00000080", 12.0, 4.0)
            },
        );
        d.lines(bold(40.0, "#FFFFFF"), text(26.0, "#FFD166"));
    }),
    ("Срочно", |d| {
        d.base("#C8102E", 0.0, ShapeStyle { gradient: Some("#8B0000".into()), gradient_angle: 90.0, ..shadow("#00000099", 10.0, 4.0) });
        d.lines(TextStyle { uppercase: true, letter_spacing: 2.0, ..bold(42.0, "#FFFFFF") }, text(26.0, "#FFE4E6"));
    }),
    ("Спорт", |d| {
        d.base(
            "#0F7B3F",
            4.0,
            ShapeStyle {
                gradient: Some("#064E2B".into()),
                skew: -12.0,
                accent: Some(Accent { side: Side::Bottom, size: 6.0, color: "#FACC15".into() }),
                ..shadow("#00000080", 10.0, 4.0)
            },
        );
        d.lines(TextStyle { uppercase: true, italic: true, ..bold(40.0, "#FFFFFF") }, TextStyle { italic: true, ..text(26.0, "#FACC15") });
    }),
    ("Минимал", |d| {
        d.base("#00000000", 0.0, ShapeStyle::default());
        *d.padding_x = 0.0;
        *d.padding_y = 0.0;
        *d.min_width = 0.0;
        let sh = |t: TextStyle| TextStyle { shadow_color: Some("#000000B0".into()), shadow_offset: (2.0, 2.0), ..t };
        d.lines(sh(bold(44.0, "#FFFFFF")), sh(text(28.0, "#E5E7EB")));
    }),
    ("Стекло", |d| {
        d.base(
            "#FFFFFF26",
            18.0,
            ShapeStyle { border_color: Some("#FFFFFF66".into()), border_width: 1.5, ..shadow("#00000060", 18.0, 6.0) },
        );
        d.lines(bold(40.0, "#FFFFFF"), text(26.0, "#F1F5F9"));
    }),
    ("Две ленты", |d| {
        d.base("#00000000", 0.0, ShapeStyle::default());
        *d.padding_x = 0.0;
        *d.padding_y = 0.0;
        *d.spacing = 0.0;
        *d.min_width = 0.0;
        let band = |t: TextStyle, bg: &str, pad: f32| TextStyle { background: Some(bg.into()), padding: pad, ..t };
        d.lines(band(bold(40.0, "#FFFFFF"), "#E11D48", 12.0), band(text(26.0, "#FFFFFF"), "#101828E6", 10.0));
    }),
    ("Прямой эфир", |d| {
        d.base("#101828E6", 8.0, shadow("#00000080", 10.0, 4.0));
        *d.layout = PlateLayout::Row;
        *d.spacing = 14.0;
        *d.padding_x = 14.0;
        *d.padding_y = 10.0;
        *d.min_width = 0.0;
        d.lines(
            TextStyle {
                uppercase: true,
                letter_spacing: 1.5,
                background: Some("#E11D48".into()),
                padding: 8.0,
                corner_radius: 4.0,
                ..bold(26.0, "#FFFFFF")
            },
            text(30.0, "#FFFFFF"),
        );
    }),
    ("По центру", |d| {
        d.base("#0B1020D9", 30.0, ShapeStyle { border_color: Some("#38BDF8".into()), border_width: 2.0, ..shadow("#00000080", 14.0, 4.0) });
        *d.align = TextAlign::Center;
        *d.padding_x = 40.0;
        d.lines(bold(40.0, "#FFFFFF"), text(26.0, "#7DD3FC"));
    }),
];

fn apply_preset(c: &mut Ctx, i: usize) {
    let Some((sel, _)) = selected_plate(c) else { return };
    let Some((name, f)) = PRESETS.get(i) else { return };
    mutate(c, None, |cfg| {
        let Some(e) = cfg.elements.get_mut(sel) else { return };
        if let ElementKind::Plate {
            fields,
            color,
            radius,
            shape,
            min_width,
            padding_x,
            padding_y,
            spacing,
            align,
            layout,
            valign,
            video,
            ..
        } = &mut e.kind
        {
            *video = None;
            f(&mut PlateDesign { fields, color, radius, shape, min_width, padding_x, padding_y, spacing, align, layout, valign });
        }
    });
    update_item(c, sel);
    refresh(c);
    c.toast(format!("Стиль «{name}» применён — текст строк сохранён"), false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_keep_the_text() {
        for (name, f) in PRESETS {
            let mut k = super::super::design::new_plate();
            let ElementKind::Plate {
                fields, color, radius, shape, min_width, padding_x, padding_y, spacing, align, layout, valign, ..
            } = &mut k
            else {
                unreachable!()
            };
            fields[0].text = "Иван".into();
            f(&mut PlateDesign { fields, color, radius, shape, min_width, padding_x, padding_y, spacing, align, layout, valign });
            assert_eq!(fields[0].text, "Иван", "{name}");
            assert_eq!(fields[1].text, "{title}", "{name}");
        }
    }

    #[test]
    fn a_video_past_the_frame_keeps_its_size() {
        let mut img = image::RgbaImage::new(200, 100);
        img.put_pixel(150, 80, image::Rgba([255, 0, 0, 255]));
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        // cut by the right and the bottom edge: the picture is still the
        // whole video, the text area is counted from its size
        let (w, h, px) = crop_to_box(&png, [120, 60, 160, 70]).unwrap();
        assert_eq!((w, h), (160, 70));
        assert_eq!(px[((20 * 160 + 30) * 4) as usize], 255);
        // past the left and the top
        let (w, h, px) = crop_to_box(&png, [-40, -10, 200, 100]).unwrap();
        assert_eq!((w, h), (200, 100));
        assert_eq!(px[((90 * 200 + 190) * 4) as usize], 255);
        assert!(crop_to_box(&png, [300, 0, 50, 50]).is_none());
    }

    #[test]
    fn crop_finds_the_drawn_box() {
        let mut img = image::RgbaImage::new(200, 100);
        for x in 50..70 {
            for y in 40..50 {
                img.put_pixel(x, y, image::Rgba([255, 0, 0, 255]));
            }
        }
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let (w, h, _) = crop_to_content(&png).unwrap();
        assert_eq!((w, h), (20 + 2 * MARGIN, 10 + 2 * MARGIN).min((200, 100)));
        let empty = image::RgbaImage::new(10, 10);
        let mut png = Vec::new();
        empty.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        assert!(crop_to_content(&png).is_none());
    }
}
