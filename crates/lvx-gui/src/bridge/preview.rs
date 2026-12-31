//! The library's viewer: plays a video or a sound file in a small player
//! (position, pause, seeking, volume), shows an image, steps through the
//! list. The playing itself is [`crate::preview::Playback`]; this keeps
//! the position across pauses and puts it on screen.

use std::cell::RefCell;
use std::time::Duration;

use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer, SharedString};

use lvx_core::media::{MediaItem, MediaKind};

use super::{Ctx, with};
use crate::fmt::{hms, kind_id};
use crate::net::Frame;
use crate::net::Msg;
use crate::net::api::enc;
use crate::net::poller::decode_jpeg;
use crate::preview::{LocalMedia, Playback, Source, Start, still};
use crate::shell::{AppWindow, Lib};

const VIDEO: i32 = 0;
const SOUND: i32 = 1;
const IMAGE: i32 = 2;
const NONE: i32 = 3;
const FPS: u32 = 15;
const WIDTH: u32 = 960;

struct Viewer {
    id: String,
    row: i32,
    mode: i32,
    source: Source,
    sound: bool,
    pos_ms: u64,
    dur_ms: u64,
    playback: Option<Playback>,
    timer: slint::Timer,
    /// A still requested for this position (paused seeking).
    still_for: u64,
}

thread_local! {
    static ON: RefCell<Option<Viewer>> = const { RefCell::new(None) };
}

pub fn connect(ui: &AppWindow) {
    let g = ui.global::<Lib>();
    g.on_preview(|row| with(move |c| open(c, row)));
    g.on_pv_toggle(|| with(toggle));
    g.on_pv_seek(|s| with(move |c| seek(c, (s.max(0.0) * 1000.0) as u64)));
    g.on_pv_skip(|d| {
        with(move |c| {
            let Some(pos) = ON.with(|on| on.borrow().as_ref().map(position)) else { return };
            seek(c, (pos as i64 + (d * 1000.0) as i64).max(0) as u64);
        })
    });
    g.on_pv_volume_changed(|v| {
        with(move |c| {
            let v = v.clamp(0.0, 1.0);
            ON.with(|on| on.borrow().as_ref().and_then(|w| w.playback.as_ref()).map(|p| p.set_volume(v)));
            if let Some(ui) = c.window() {
                ui.global::<Lib>().set_pv_volume(v);
            }
            c.prefs.preview_volume = v;
            c.prefs.save();
        })
    });
    g.on_pv_step(|d| {
        with(move |c| {
            let Some(row) = ON.with(|on| on.borrow().as_ref().map(|w| w.row)) else { return };
            let next = row + d.signum();
            if next >= 0 && (next as usize) < c.lib.shown.len() {
                open(c, next);
            }
        })
    });
    g.on_pv_close(|| with(close));
    // the edit sheet's preview: the item it shows, wherever it is in the list
    g.on_edit_preview(|| {
        with(|c| {
            let Some(ui) = c.window() else { return };
            let id = ui.global::<Lib>().get_edit().id.to_string();
            let row = c.lib.shown.iter().position(|&i| c.model.library.get(i).is_some_and(|m| m.id == id));
            if let Some(row) = row {
                open(c, row as i32);
            }
        })
    });
    g.on_pv_edit(|| {
        with(|c| {
            let Some(row) = ON.with(|on| on.borrow().as_ref().map(|w| w.row)) else { return };
            close(c);
            super::library::open_edit(c, row);
        })
    });
}

/// Show the saved volume.
pub fn apply_prefs(c: &mut Ctx) {
    if let Some(ui) = c.window() {
        ui.global::<Lib>().set_pv_volume(c.prefs.preview_volume);
    }
}

fn position(w: &Viewer) -> u64 {
    w.playback.as_ref().map(Playback::position).unwrap_or(w.pos_ms).min(w.dur_ms.max(1))
}

fn image(f: Frame) -> Image {
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&f.rgba, f.width, f.height))
}

/// Why `m` cannot be played, if it cannot.
fn no_play(m: &MediaItem) -> Option<&'static str> {
    if m.kind == MediaKind::Stream || m.is_url() {
        Some("Поток просматривается только в эфире")
    } else if m.is_scene() {
        Some("Сцена собирается в эфире: здесь только её описание")
    } else if m.probe.error.is_some() {
        Some("Файл не удалось прочитать")
    } else if m.probe.video.is_none() && !m.probe.has_audio {
        Some("В файле нет ни картинки, ни звука")
    } else {
        None
    }
}

/// Whether there is anything to look at: a still image, or a file with a
/// picture or sound (not a scene, a stream or an empty file).
pub fn playable(m: &MediaItem) -> bool {
    m.kind == MediaKind::Image || no_play(m).is_none()
}

pub fn open(c: &mut Ctx, row: i32) {
    let Some(id) = super::library::id_at(c, row) else { return };
    let Some(m) = super::library::item(c, &id) else { return };
    let Some(ui) = c.window() else { return };
    ON.with(|on| on.borrow_mut().take());
    let g = ui.global::<Lib>();
    let ch = c.model.ch();
    let mode = if m.kind == MediaKind::Image {
        IMAGE
    } else if no_play(&m).is_some() {
        NONE
    } else if m.probe.video.is_some() {
        VIDEO
    } else {
        SOUND
    };
    let dur_ms = m.duration.ms().max(0) as u64;
    g.set_pv_title(m.title.clone().into());
    g.set_pv_kind(kind_id(m.kind).into());
    let mut info = vec![super::library::format_of(&m)];
    if mode != IMAGE && dur_ms > 0 {
        info.insert(0, hms(dur_ms as i64));
    }
    g.set_pv_info(info.into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ").into());
    g.set_pv_mode(mode);
    g.set_pv_note(no_play(&m).filter(|_| mode == NONE).unwrap_or_default().into());
    g.set_pv_has_frame(false);
    g.set_pv_frame(Image::default());
    g.set_pv_has_wave(false);
    g.set_pv_wave(Image::default());
    g.set_pv_has_sound(m.probe.has_audio && mode <= SOUND);
    g.set_pv_volume(c.prefs.preview_volume);
    g.set_pv_level(0.0);
    g.set_pv_can_prev(row > 0);
    g.set_pv_can_next((row as usize + 1) < c.lib.shown.len());
    g.set_pv_open(true);

    let base = format!("/channels/{}/media/{}/play", enc(&ch), enc(&m.id));
    let local = c.project.as_ref().filter(|_| !c.remote).map(|root| {
        let lang = c.channel_config.as_ref().and_then(|config| config["audio"]["preferred_lang"].as_str());
        LocalMedia::new(root, &m, lang)
    });
    let source = local.clone().map(Source::Local).unwrap_or_else(|| Source::Remote { api: c.worker.api().clone(), base: base.clone() });
    // the poster first: video shows it until the first frame, an image is it
    if mode == VIDEO || mode == IMAGE || (mode == SOUND && m.probe.cover) {
        let (id, w) = (m.id.clone(), if mode == IMAGE { 1280 } else { WIDTH });
        let path = format!("/channels/{}/media/{}/thumb.jpg?w={w}", enc(&ch), enc(&m.id));
        let local = local.clone();
        c.worker.spawn(move |api| {
            let bytes = match local {
                Some(file) => file.poster(0, w),
                None => api.get_bytes(&path),
            };
            let f = bytes.ok().and_then(|b| decode_jpeg(&b));
            Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
                if let (Some(f), true, Some(ui)) = (f, current(&id), c.window()) {
                    let g = ui.global::<Lib>();
                    if !g.get_pv_has_frame() || mode == IMAGE || mode == SOUND {
                        g.set_pv_frame(image(f));
                        g.set_pv_has_frame(true);
                    }
                }
            })))
        });
    }
    if mode == SOUND {
        let (id, path) = (m.id.clone(), format!("{base}/waveform.png"));
        c.worker.spawn(move |api| {
            let bytes = match local {
                Some(file) => file.waveform(),
                None => api.get_bytes(&path),
            };
            let png = bytes.ok().and_then(|b| image::load_from_memory_with_format(&b, image::ImageFormat::Png).ok());
            Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
                if let (Some(png), true, Some(ui)) = (png, current(&id), c.window()) {
                    let rgba = png.to_rgba8();
                    let (w, h) = rgba.dimensions();
                    let g = ui.global::<Lib>();
                    g.set_pv_wave(Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(rgba.as_raw(), w, h)));
                    g.set_pv_has_wave(true);
                }
            })))
        });
    }

    let timer = slint::Timer::default();
    let viewer = Viewer {
        id: m.id.clone(),
        row,
        mode,
        source,
        sound: m.probe.has_audio,
        pos_ms: 0,
        dur_ms,
        playback: None,
        timer,
        still_for: u64::MAX,
    };
    ON.with(|on| *on.borrow_mut() = Some(viewer));
    if mode == VIDEO || mode == SOUND {
        play(c);
    } else {
        show(c);
    }
}

/// The viewer still shows `id`.
fn current(id: &str) -> bool {
    ON.with(|on| on.borrow().as_ref().is_some_and(|w| w.id == id))
}

fn play(c: &mut Ctx) {
    let volume = c.prefs.preview_volume;
    ON.with(|on| {
        let mut on = on.borrow_mut();
        let Some(w) = on.as_mut() else { return };
        if w.dur_ms > 0 && w.pos_ms >= w.dur_ms {
            w.pos_ms = 0;
        }
        w.playback = Some(Playback::start(Start {
            source: w.source.clone(),
            video_filter: None,
            at_ms: w.pos_ms,
            sound: w.sound,
            picture: w.mode == VIDEO,
            fps: FPS,
            width: WIDTH,
            volume,
        }));
        w.timer.start(slint::TimerMode::Repeated, Duration::from_millis(40), || with(tick));
    });
    show(c);
}

fn pause(c: &mut Ctx) {
    ON.with(|on| {
        let mut on = on.borrow_mut();
        let Some(w) = on.as_mut() else { return };
        w.pos_ms = position(w);
        w.playback = None;
        w.timer.stop();
    });
    show(c);
}

fn toggle(c: &mut Ctx) {
    match ON.with(|on| on.borrow().as_ref().map(|w| (w.playback.is_some(), w.mode))) {
        Some((true, _)) => pause(c),
        Some((false, VIDEO | SOUND)) => play(c),
        _ => {}
    }
}

fn seek(c: &mut Ctx, to_ms: u64) {
    let Some((playing, mode)) = ON.with(|on| on.borrow().as_ref().map(|w| (w.playback.is_some(), w.mode))) else { return };
    if mode != VIDEO && mode != SOUND {
        return;
    }
    ON.with(|on| {
        if let Some(w) = on.borrow_mut().as_mut() {
            w.playback = None;
            w.pos_ms = if w.dur_ms > 0 { to_ms.min(w.dur_ms) } else { to_ms };
        }
    });
    let at_end = ON.with(|on| on.borrow().as_ref().is_some_and(|w| w.dur_ms > 0 && w.pos_ms >= w.dur_ms));
    if playing && !at_end {
        play(c);
        return;
    }
    if at_end {
        pause(c);
    } else {
        show(c);
    }
    // paused video: the picture at the new place
    let Some((id, source, at)) = ON.with(|on| {
        let mut on = on.borrow_mut();
        let w = on.as_mut().filter(|w| w.mode == VIDEO)?;
        w.still_for = if w.dur_ms > 0 { w.pos_ms.min(w.dur_ms.saturating_sub(40)) } else { w.pos_ms };
        Some((w.id.clone(), w.source.clone(), w.still_for))
    }) else {
        return;
    };
    c.worker.spawn(move |_| {
        let f = still(&source, at, WIDTH);
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            let wanted = ON.with(|on| on.borrow().as_ref().is_some_and(|w| w.id == id && w.still_for == at && w.playback.is_none()));
            if let (Some(f), true, Some(ui)) = (f, wanted, c.window()) {
                let g = ui.global::<Lib>();
                g.set_pv_frame(image(f));
                g.set_pv_has_frame(true);
            }
        })))
    });
}

fn tick(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Lib>();
    let mut failed = None;
    let ended = ON.with(|on| {
        let mut on = on.borrow_mut();
        let Some(w) = on.as_mut() else { return false };
        let Some(p) = w.playback.as_ref() else { return false };
        if let Some(f) = p.take_frame() {
            g.set_pv_frame(image(f));
            g.set_pv_has_frame(true);
        }
        g.set_pv_level(p.level());
        g.set_pv_waiting(p.waiting());
        failed = p.error();
        if p.finished() {
            w.pos_ms = if failed.is_some() { position(w) } else { w.dur_ms };
            w.playback = None;
            w.timer.stop();
            return true;
        }
        false
    });
    if let Some(e) = failed.filter(|_| ended) {
        c.toast(format!("Просмотр: {e}"), true);
    }
    show(c);
}

/// Position, duration and state on screen.
fn show(c: &Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Lib>();
    ON.with(|on| {
        let on = on.borrow();
        let Some(w) = on.as_ref() else { return };
        let pos = position(w);
        g.set_pv_playing(w.playback.is_some());
        if w.playback.is_none() {
            g.set_pv_waiting(false);
            g.set_pv_level(0.0);
        }
        g.set_pv_pos(pos as f32 / 1000.0);
        g.set_pv_dur(w.dur_ms as f32 / 1000.0);
        g.set_pv_pos_text(SharedString::from(hms(pos as i64)));
        g.set_pv_dur_text(SharedString::from(hms(w.dur_ms as i64)));
    });
}

fn close(c: &mut Ctx) {
    ON.with(|on| on.borrow_mut().take());
    if let Some(ui) = c.window() {
        let g = ui.global::<Lib>();
        g.set_pv_open(false);
        g.set_pv_frame(Image::default());
        g.set_pv_wave(Image::default());
    }
}

/// Stop playing (the channel switched, the window closes).
pub fn stop(c: &mut Ctx) {
    if ON.with(|on| on.borrow().is_some()) {
        close(c);
    }
}
