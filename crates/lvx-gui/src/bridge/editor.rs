//! Video editor: hidden areas, trim, crop and sound of a library video.
//! Local files are previewed with desktop decoders, remote files with
//! server frames. Saving starts a render job.

use std::collections::HashSet;
use std::rc::Rc;
use std::time::Duration;

use serde_json::json;
use slint::{Color, ComponentHandle, Image, Model, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};

use lvx_core::media::display::Crop;
use lvx_core::media::edit::{EditSpec, Region, RegionMode};
use lvx_core::media::web::SponsorSegment;
use lvx_core::media::{MediaItem, MediaKind};

use super::{Ctx, with};
use crate::net::Msg;
use crate::net::api::enc;
use crate::net::poller::decode_jpeg;
use crate::preview::{LocalMedia, Playback, Source, Start};
use crate::shell::{AppWindow, EditRegion, Ved};
use lvx_media::args::edit::{self as filters, Source as FilterSource};

const MODES: [RegionMode; 4] = [RegionMode::Blur, RegionMode::Pixelate, RegionMode::Fill, RegionMode::Delogo];

#[derive(Default)]
pub struct EditorState {
    media: Option<String>,
    duration: i64,
    local: Option<LocalMedia>,
    filter_source: FilterSource,
    playback: Option<Playback>,
    playback_timer: slint::Timer,
    remote_frame_at: i64,
    regions: Vec<Region>,
    /// Rows shown on the picture (updated in place while dragging).
    rows: Option<Rc<VecModel<EditRegion>>>,
    /// The selected area alone (a new model per selection).
    current: Option<Rc<VecModel<EditRegion>>>,
    selected: Option<usize>,
    loading: bool,
    load_again: bool,
    /// SponsorBlock segments still in the file, with times of the file.
    segments: Vec<SponsorSegment>,
    /// Those marked for cutting (UUIDs).
    cut: HashSet<String>,
    preview_cuts: Vec<(i64, i64)>,
    /// Plain frames of the source over its whole length, by time: shown at
    /// once while scrubbing, until the exact frame comes from the server.
    scrub: Vec<(i64, Image)>,
    /// The item they are of, times still to fetch (next last) and fetches
    /// running.
    scrub_media: Option<String>,
    scrub_queue: Vec<i64>,
    scrub_running: usize,
}

/// Width of the scrubbing frames and how many fetch at a time.
const SCRUB_WIDTH: u32 = 480;
const SCRUB_PARALLEL: usize = 2;

/// Times of the scrubbing frames, coarse to fine: each pass fills the
/// middles of the gaps the previous ones left, down to about half a second
/// apart and at most 248 frames.
fn scrub_times(duration: i64) -> Vec<i64> {
    let mut out = Vec::new();
    if duration <= 0 {
        return out;
    }
    let mut n = 8;
    while n <= 128 {
        if n > 8 && duration / n < 500 {
            break;
        }
        out.extend((0..n).map(|k| duration * (2 * k + 1) / (2 * n)));
        n *= 2;
    }
    out
}

/// The entry nearest to `at` in a list sorted by time.
fn nearest<T>(frames: &[(i64, T)], at: i64) -> Option<&T> {
    let i = frames.partition_point(|(t, _)| *t < at);
    let after = frames.get(i);
    let before = i.checked_sub(1).and_then(|i| frames.get(i));
    match (before, after) {
        (Some(b), Some(a)) => Some(if at - b.0 <= a.0 - at { &b.1 } else { &a.1 }),
        (Some(x), None) | (None, Some(x)) => Some(&x.1),
        (None, None) => None,
    }
}

pub fn connect(ui: &AppWindow) {
    let g = ui.global::<Ved>();
    g.on_select(|i| with(move |c| select(c, usize::try_from(i).ok())));
    g.on_seek(|_| with(seek));
    g.on_play_toggle(|| {
        with(|c| {
            if c.ed.playback.is_some() {
                stop_playback(c);
                frame(c);
            } else {
                start_playback(c);
            }
        })
    });
    g.on_play_stop(|| with(stop_playback));
    g.on_add_region(|x, y, w, h| with(move |c| add(c, x, y, w, h)));
    g.on_region_move(|i, x, y, w, h| {
        with(move |c| {
            edit(c, i, |r| {
                (r.x, r.y, r.w, r.h) = (x, y, w, h);
            })
        })
    });
    g.on_region_set(|i, key, v| with(move |c| set(c, i, &key, v)));
    g.on_region_color(|i, col| with(move |c| edit(c, i, |r| r.color = hex(col))));
    g.on_remove_region(|i| with(move |c| remove(c, i)));
    g.on_regions_changed(|| {
        with(|c| {
            if c.ed.playback.is_some() {
                start_playback(c);
            } else {
                frame(c);
            }
        })
    });
    g.on_reset(|| {
        with(|c| {
            if let Some(m) = c.ed.media.clone().and_then(|id| item(c, &id)) {
                fill(c, &m);
            }
        })
    });
    g.on_render(|| with(render));
    g.on_segment_toggle(|i| {
        with(move |c| {
            let Some(uuid) = c.ed.segments.get(i.max(0) as usize).map(|s| s.uuid.clone()) else { return };
            if !c.ed.cut.remove(&uuid) {
                c.ed.cut.insert(uuid);
            }
            show_segments(c);
        })
    });
}

fn item(c: &Ctx, id: &str) -> Option<MediaItem> {
    c.model.library.iter().find(|m| m.id == id).cloned()
}

/// Open the editor for a library item.
pub fn open(c: &mut Ctx, id: &str) {
    open_with(c, id, false);
}

/// Open the editor with the usual SponsorBlock segments (adverts) already
/// marked for cutting.
pub fn open_cutting(c: &mut Ctx, id: &str) {
    open_with(c, id, true);
}

pub(super) fn can_montage(m: &MediaItem) -> bool {
    !m.is_url()
        && !m.is_scene()
        && !matches!(m.kind, MediaKind::Image | MediaKind::Stream)
        && m.probe.video.is_some()
        && m.probe.error.is_none()
}

fn open_with(c: &mut Ctx, id: &str, cutting: bool) {
    let Some(m) = item(c, id) else { return };
    if !can_montage(&m) {
        c.toast("Монтаж доступен только для видеофайлов медиатеки", true);
        return;
    }
    fill(c, &m);
    if cutting {
        c.ed.cut = super::sponsor::default_choice(&c.ed.segments);
        if c.ed.cut.is_empty() {
            c.ed.cut = c.ed.segments.iter().map(|s| s.uuid.clone()).collect();
        }
        show_segments(c);
    }
    if let Some(ui) = c.window() {
        ui.global::<Ved>().set_open(true);
    }
    scrub_start(c);
}

/// Start from the item as it is (also "Сбросить").
fn fill(c: &mut Ctx, m: &MediaItem) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Ved>();
    let dur = m.duration.ms().max(0);
    let v = m.probe.video.clone().unwrap_or_default();
    stop_playback(c);
    let lang = c.channel_config.as_ref().and_then(|config| config["audio"]["preferred_lang"].as_str());
    c.ed.local = c.project.as_ref().filter(|_| !c.remote).map(|root| LocalMedia::new(root, m, lang));
    c.ed.filter_source =
        FilterSource { width: v.width, height: v.height, duration_ms: dur, has_audio: m.probe.has_audio, audio_track: m.audio_index(lang) };
    c.ed.media = Some(m.id.clone());
    c.ed.duration = dur;
    c.ed.regions.clear();
    let rows = Rc::new(VecModel::<EditRegion>::default());
    g.set_regions(rows.clone().into());
    c.ed.rows = Some(rows);
    select(c, None);
    g.set_media_title(m.title.as_str().into());
    g.set_duration_ms(dur as f32);
    g.set_aspect(if v.width > 0 && v.height > 0 { v.width as f32 / v.height as f32 } else { 16.0 / 9.0 });
    // the item's in / out points are a good first guess for the trim
    let start = m.in_point.map(|d| d.ms()).unwrap_or(0).clamp(0, dur);
    let end = m.out_point.map(|d| d.ms()).filter(|e| *e > start).unwrap_or(dur).min(dur);
    g.set_start_ms(start as f32);
    g.set_end_ms(end as f32);
    g.set_audio_start_ms(start as f32);
    g.set_audio_end_ms(end as f32);
    g.set_has_audio(m.probe.has_audio);
    g.set_audio_track(false);
    g.set_audio_fade_in(0.0);
    g.set_audio_fade_out(0.0);
    g.set_position_ms((start + (end - start) / 10) as f32);
    g.set_crop_left(0.0);
    g.set_crop_top(0.0);
    g.set_crop_right(0.0);
    g.set_crop_bottom(0.0);
    g.set_mute(false);
    g.set_volume_db(0.0);
    g.set_fade_in(0.0);
    g.set_fade_out(0.0);
    let own = m.path.replace('\\', "/").starts_with(&format!("channels/{}/media/", c.model.ch()));
    g.set_can_replace(own);
    g.set_replace(false);
    g.set_new_title(format!("{} (ред.)", m.title).into());
    // SponsorBlock segments with the times they have in the file now
    c.ed.segments = m
        .web
        .as_ref()
        .and_then(|w| w.sponsor.as_ref())
        .map(|s| {
            s.cuttable()
                .filter_map(|x| s.file_range(x).map(|(a, b)| SponsorSegment { start_ms: a, end_ms: b.min(dur), ..x.clone() }))
                .filter(|x| x.end_ms > x.start_ms)
                .collect()
        })
        .unwrap_or_default();
    c.ed.cut.clear();
    show_segments(c);
    g.set_has_frame(false);
    g.set_frame_error(SharedString::new());
    frame(c);
    timeline_media(c, m.probe.has_audio);
    if c.ed.scrub_media.as_deref() != Some(m.id.as_str()) {
        c.ed.scrub_media = Some(m.id.clone());
        c.ed.scrub.clear();
        c.ed.scrub_queue = scrub_times(dur);
        c.ed.scrub_queue.reverse();
    }
}

/// Start fetching the scrubbing frames still missing (the editor is open).
fn scrub_start(c: &mut Ctx) {
    while c.ed.scrub_running < SCRUB_PARALLEL && !c.ed.scrub_queue.is_empty() {
        c.ed.scrub_running += 1;
        scrub_fetch(c);
    }
}

/// Fetch the next scrubbing frame; each one done starts the next. A closed
/// editor stops fetching; opening it again carries on.
fn scrub_fetch(c: &mut Ctx) {
    let open = c.window().is_some_and(|ui| ui.global::<Ved>().get_open());
    let next = if open { c.ed.scrub_queue.pop() } else { None };
    let (Some(media), Some(at)) = (c.ed.scrub_media.clone(), next) else {
        c.ed.scrub_running = c.ed.scrub_running.saturating_sub(1);
        return;
    };
    let ch = c.model.ch();
    let api = c.worker.api().patient(40);
    c.worker.spawn(move |_| {
        let img = api
            .post_bytes(&format!("/channels/{ch}/media/{media}/edit/frame.jpg?at={at}&w={SCRUB_WIDTH}"), &EditSpec::default())
            .ok()
            .and_then(|b| decode_jpeg(&b));
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            // another item opened meanwhile: this fetch goes on with its frames
            if c.ed.scrub_media.as_deref() == Some(media.as_str())
                && let Some(f) = img.filter(|f| f.rgba.len() == (f.width * f.height * 4) as usize)
            {
                let image = Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&f.rgba, f.width, f.height));
                let i = c.ed.scrub.partition_point(|(t, _)| *t < at);
                c.ed.scrub.insert(i, (at, image));
            }
            scrub_fetch(c);
        })))
    });
}

/// The cursor moved: the nearest scrubbing frame at once, the exact frame
/// with the areas drawn as soon as the server has it.
fn seek(c: &mut Ctx) {
    if c.ed.playback.is_some() {
        start_playback(c);
        return;
    }
    if let Some(ui) = c.window() {
        let g = ui.global::<Ved>();
        let at = g.get_position_ms().round() as i64;
        if let Some(img) = nearest(&c.ed.scrub, at) {
            g.set_frame(img.clone());
            g.set_has_frame(true);
            g.set_frame_error(SharedString::new());
        }
    }
    frame(c);
}

/// Fetch source thumbnails independently of edited preview frames.
fn timeline_media(c: &mut Ctx, has_audio: bool) {
    let Some(ui) = c.window() else { return };
    let Some(media) = c.ed.media.clone() else { return };
    let g = ui.global::<Ved>();
    g.set_thumbnails(Rc::new(VecModel::<Image>::default()).into());
    g.set_has_waveform(false);
    g.set_audio_status(if has_audio { "Загрузка звуковой волны…" } else { "Нет звуковой дорожки" }.into());
    let ch = c.model.ch();
    let duration = c.ed.duration;
    let api = c.worker.api().patient(40);
    for i in 0..8 {
        let (api, media, ch) = (api.clone(), media.clone(), ch.clone());
        c.worker.spawn(move |_| {
            let at = duration * i / 8;
            let img = api
                .post_bytes(&format!("/channels/{ch}/media/{media}/edit/frame.jpg?at={at}&w=160"), &EditSpec::default())
                .ok()
                .and_then(|b| decode_jpeg(&b));
            Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
                if c.ed.media.as_deref() != Some(media.as_str()) {
                    return;
                }
                let Some(ui) = c.window() else { return };
                let g = ui.global::<Ved>();
                let mut images: Vec<Image> = g.get_thumbnails().iter().collect();
                images.resize(8, Image::default());
                if let Some(f) = img {
                    images[i as usize] = Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&f.rgba, f.width, f.height));
                }
                g.set_thumbnails(Rc::new(VecModel::from(images)).into());
            })))
        });
    }
    if !has_audio {
        return;
    }
    c.worker.spawn(move |_| {
        let img = api
            .get_bytes(&format!("/channels/{ch}/media/{media}/edit/waveform.png"))
            .ok()
            .and_then(|b| image::load_from_memory(&b).ok())
            .map(|img| {
                let rgba = img.to_rgba8();
                crate::net::Frame { width: rgba.width(), height: rgba.height(), rgba: rgba.into_raw() }
            });
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            if c.ed.media.as_deref() != Some(media.as_str()) {
                return;
            }
            let Some(ui) = c.window() else { return };
            let g = ui.global::<Ved>();
            if let Some(f) = img {
                g.set_waveform(Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&f.rgba, f.width, f.height)));
                g.set_has_waveform(true);
            } else {
                g.set_audio_status("Звуковая волна недоступна".into());
            }
        })))
    });
}

fn row(r: &Region, dur: i64) -> EditRegion {
    EditRegion {
        x: r.x,
        y: r.y,
        w: r.w,
        h: r.h,
        mode: MODES.iter().position(|m| *m == r.mode).unwrap_or(0) as i32,
        strength: r.strength,
        color: parse_hex(&r.color),
        timed: r.from_ms.is_some() || r.to_ms.is_some(),
        from_ms: r.from_ms.unwrap_or(0) as f32,
        to_ms: r.to_ms.unwrap_or(dur) as f32,
    }
}

fn hex(c: Color) -> String {
    format!("#{:02x}{:02x}{:02x}", c.red(), c.green(), c.blue())
}

fn parse_hex(s: &str) -> Color {
    let h = s.trim_start_matches('#');
    let b = |i: usize| h.get(i..i + 2).and_then(|x| u8::from_str_radix(x, 16).ok()).unwrap_or(0);
    Color::from_rgb_u8(b(0), b(2), b(4))
}

fn select(c: &mut Ctx, i: Option<usize>) {
    let i = i.filter(|i| *i < c.ed.regions.len());
    c.ed.selected = i;
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Ved>();
    g.set_selected(i.map(|i| i as i32).unwrap_or(-1));
    let cur = Rc::new(VecModel::from(i.map(|i| vec![row(&c.ed.regions[i], c.ed.duration)]).unwrap_or_default()));
    g.set_current(cur.clone().into());
    c.ed.current = Some(cur);
}

fn add(c: &mut Ctx, x: f32, y: f32, w: f32, h: f32) {
    if c.ed.regions.len() >= 16 {
        c.toast("Не больше 16 областей", true);
        return;
    }
    let r = Region { x, y, w, h, mode: RegionMode::Blur, strength: 0.5, color: "#000000".into(), from_ms: None, to_ms: None };
    if let Some(rows) = &c.ed.rows {
        rows.push(row(&r, c.ed.duration));
    }
    c.ed.regions.push(r);
    select(c, Some(c.ed.regions.len() - 1));
    frame(c);
}

/// Change area `i` and show it (picture and, when selected, its settings).
fn edit(c: &mut Ctx, i: i32, f: impl FnOnce(&mut Region)) {
    let Some(i) = usize::try_from(i).ok().filter(|i| *i < c.ed.regions.len()) else { return };
    f(&mut c.ed.regions[i]);
    let shown = row(&c.ed.regions[i], c.ed.duration);
    if let Some(rows) = &c.ed.rows {
        rows.set_row_data(i, shown.clone());
    }
    if c.ed.selected == Some(i)
        && let Some(cur) = &c.ed.current
        && cur.row_count() == 1
    {
        cur.set_row_data(0, shown);
    }
}

fn set(c: &mut Ctx, i: i32, key: &str, v: f32) {
    let dur = c.ed.duration;
    let pos = c.window().map(|ui| ui.global::<Ved>().get_position_ms() as i64).unwrap_or(0);
    edit(c, i, |r| match key {
        "mode" => r.mode = MODES.get(v as usize).copied().unwrap_or_default(),
        "strength" => r.strength = (v * 100.0).round() / 100.0,
        "timed" if v > 0.5 => {
            // from the current frame to the end, then adjust
            r.from_ms = Some(pos.clamp(0, dur));
            r.to_ms = Some(dur);
        }
        "timed" => (r.from_ms, r.to_ms) = (None, None),
        "from" => {
            let t = v as i64;
            r.from_ms = Some(t);
            r.to_ms = Some(r.to_ms.unwrap_or(dur).max(t));
        }
        "to" => {
            let t = v as i64;
            r.to_ms = Some(t);
            r.from_ms = Some(r.from_ms.unwrap_or(0).min(t));
        }
        _ => {}
    });
}

fn remove(c: &mut Ctx, i: i32) {
    let Some(i) = usize::try_from(i).ok().filter(|i| *i < c.ed.regions.len()) else { return };
    c.ed.regions.remove(i);
    if let Some(rows) = &c.ed.rows {
        rows.remove(i);
    }
    select(c, None);
    frame(c);
}

/// The segments on the video track.
fn show_segments(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Ved>();
    let rows = super::sponsor::segment_rows(&c.ed.segments, c.ed.duration, &c.ed.cut);
    g.set_segments(super::vec_model(rows));
    let cuts: Vec<(i64, i64)> = c.ed.segments.iter().filter(|s| c.ed.cut.contains(&s.uuid)).map(|s| (s.start_ms, s.end_ms)).collect();
    c.ed.preview_cuts = lvx_core::media::web::merged(&cuts, c.ed.duration);
    let total: i64 = c.ed.preview_cuts.iter().map(|(a, b)| b - a).sum();
    g.set_cut_ms(total as f32);
}

/// Everything set in the dialog.
fn spec(c: &Ctx) -> Option<EditSpec> {
    let ui = c.window()?;
    let g = ui.global::<Ved>();
    let ms = |v: f32| v.round() as i64;
    let end = ms(g.get_end_ms());
    Some(EditSpec {
        start_ms: ms(g.get_start_ms()),
        end_ms: (end < c.ed.duration).then_some(end),
        audio_start_ms: (ms(g.get_audio_start_ms()) != ms(g.get_start_ms())).then(|| ms(g.get_audio_start_ms())),
        audio_end_ms: (ms(g.get_audio_end_ms()) != end).then(|| ms(g.get_audio_end_ms())),
        audio_fade_in_ms: (g.get_audio_fade_in() != g.get_fade_in()).then(|| ms(g.get_audio_fade_in() * 1000.0)),
        audio_fade_out_ms: (g.get_audio_fade_out() != g.get_fade_out()).then(|| ms(g.get_audio_fade_out() * 1000.0)),
        regions: c.ed.regions.clone(),
        crop: Crop { left: g.get_crop_left(), top: g.get_crop_top(), right: g.get_crop_right(), bottom: g.get_crop_bottom() },
        mute: g.get_mute(),
        volume_db: (g.get_volume_db() * 10.0).round() / 10.0,
        fade_in_ms: ms(g.get_fade_in() * 1000.0),
        fade_out_ms: ms(g.get_fade_out() * 1000.0),
        cuts: c.ed.segments.iter().filter(|s| c.ed.cut.contains(&s.uuid)).map(|s| [s.start_ms, s.end_ms]).collect(),
    })
}

pub(super) fn stop(c: &mut Ctx) {
    c.ed = EditorState::default();
    if let Some(ui) = c.window() {
        let g = ui.global::<Ved>();
        g.set_open(false);
        g.set_playing(false);
        g.set_loading_frame(false);
        g.set_frame(Image::default());
    }
}

fn stop_playback(c: &mut Ctx) {
    c.ed.playback = None;
    c.ed.playback_timer.stop();
    if let Some(ui) = c.window() {
        ui.global::<Ved>().set_playing(false);
    }
}

fn audio_gain(g: &Ved<'_>, at: f32) -> f32 {
    let a = g.get_audio_start_ms().max(g.get_start_ms());
    let b = g.get_audio_end_ms().min(g.get_end_ms());
    if g.get_mute() || at < a || at >= b {
        return 0.0;
    }
    let incoming_ms = (g.get_audio_fade_in() * 1000.0).min(b - a);
    let outgoing_ms = g.get_audio_fade_out() * 1000.0;
    let incoming = if incoming_ms > 0.0 { ((at - a) / incoming_ms).clamp(0.0, 1.0) } else { 1.0 };
    let outgoing = if outgoing_ms > 0.0 && b - a > outgoing_ms { ((b - at) / outgoing_ms).clamp(0.0, 1.0) } else { 1.0 };
    incoming * outgoing * 10_f32.powf(g.get_volume_db().clamp(-40.0, 20.0) / 20.0)
}

fn cut_end(c: &Ctx, at: i64) -> i64 {
    c.ed.preview_cuts.iter().find(|&&(a, b)| a <= at && at < b).map_or(at, |&(_, b)| b)
}

fn start_playback(c: &mut Ctx) {
    let (Some(ui), Some(media), Some(mut edit)) = (c.window(), c.ed.media.as_ref(), spec(c)) else { return };
    let g = ui.global::<Ved>();
    let (start, end) = edit.range(c.ed.duration);
    let requested = g.get_position_ms().round() as i64;
    let at = cut_end(c, if requested >= end { start } else { requested.max(start) });
    if at >= end {
        stop_playback(c);
        return;
    }
    let (source, video_filter) = if let Some(file) = c.ed.local.clone() {
        // Keep filter timestamps in source time so timed regions stay active
        // over the same frames after a seek. The canvas applies crop and fade.
        edit.start_ms = 0;
        edit.end_ms = None;
        edit.crop = Crop::default();
        edit.fade_in_ms = 0;
        edit.fade_out_ms = 0;
        let graph = filters::video_graph(&edit, &c.ed.filter_source, None).replace("[0:v:0]", "[source]");
        let graph = format!("[0:v:0]setpts=PTS-STARTPTS+{:.3}/TB[source];{graph}", at as f64 / 1000.0);
        (Source::Local(file), Some(graph))
    } else {
        let base = format!("/channels/{}/media/{}/play", enc(&c.model.ch()), enc(media));
        (Source::Remote { api: c.worker.api().clone(), base }, None)
    };
    let sound = g.get_has_audio();
    let picture = video_filter.is_some();
    c.ed.playback = Some(Playback::start(Start {
        source,
        video_filter,
        at_ms: at as u64,
        sound,
        picture,
        fps: 15,
        width: 960,
        volume: audio_gain(&g, at as f32),
    }));
    c.ed.remote_frame_at = at - 125;
    g.set_position_ms(at as f32);
    g.set_playing(true);
    g.set_frame_error(SharedString::new());
    c.ed.playback_timer.start(slint::TimerMode::Repeated, Duration::from_millis(32), || with(tick_playback));
}

fn tick_playback(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Ved>();
    if !g.get_open() {
        stop_playback(c);
        return;
    }
    let Some(p) = c.ed.playback.as_ref() else { return };
    let at = p.position() as i64;
    let end = g.get_end_ms().round() as i64;
    if at >= end || (p.finished() && (c.ed.local.is_some() || g.get_has_audio())) {
        let err = p.error();
        g.set_position_ms(at.min(end) as f32);
        stop_playback(c);
        if let Some(err) = err {
            c.toast(format!("Монтаж: {err}"), true);
        }
        frame(c);
        return;
    }
    let after_cut = cut_end(c, at);
    if at < g.get_start_ms() as i64 || after_cut > at {
        g.set_position_ms(after_cut.min(end) as f32);
        if after_cut >= end {
            stop_playback(c);
            frame(c);
        } else {
            start_playback(c);
        }
        return;
    }
    g.set_position_ms(at as f32);
    p.set_volume(audio_gain(&g, at as f32));
    if let Some(f) = p.take_frame() {
        g.set_frame(Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&f.rgba, f.width, f.height)));
        g.set_has_frame(true);
    }
    if c.ed.local.is_none() && !c.ed.loading && at >= c.ed.remote_frame_at + 125 {
        c.ed.remote_frame_at = at;
        frame(c);
    }
}

/// The frame under the cursor with the areas drawn; requests made while one
/// is running coalesce into one more.
fn frame(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let (Some(media), Some(spec)) = (c.ed.media.clone(), spec(c)) else { return };
    if c.ed.loading {
        c.ed.load_again = true;
        return;
    }
    c.ed.loading = true;
    let g = ui.global::<Ved>();
    g.set_loading_frame(true);
    let at = g.get_position_ms().round() as i64;
    let ch = enc(&c.model.ch());
    let media_id = enc(&media);
    let api = c.worker.api().patient(40);
    let local = c.ed.local.clone();
    let source = c.ed.filter_source;
    c.worker.spawn(move |_| {
        let r = if let Some(file) = local {
            let at = at.clamp(0, (source.duration_ms - 40).max(0));
            let args = filters::frame_args(&file.path.to_string_lossy(), &spec, &source, at, 960);
            let mut cmd = file.command();
            cmd.args(args);
            crate::preview::capture(cmd)
        } else {
            api.post_bytes(&format!("/channels/{ch}/media/{media_id}/edit/frame.jpg?at={at}&w=960"), &spec)
        };
        let img = r.as_ref().ok().and_then(|b| decode_jpeg(b));
        let err = r.err();
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            c.ed.loading = false;
            if c.ed.media.as_deref() != Some(media.as_str()) {
                frame(c);
                return;
            }
            let again = std::mem::take(&mut c.ed.load_again);
            let Some(ui) = c.window() else { return };
            let g = ui.global::<Ved>();
            g.set_loading_frame(false);
            if c.ed.playback.is_some() && c.ed.local.is_some() {
                return;
            }
            // the cursor moved on and a scrubbing frame already shows its
            // place: an exact frame of where it was would jump back
            let passed = again && g.get_position_ms().round() as i64 != at && nearest(&c.ed.scrub, at).is_some();
            match img.filter(|f| f.rgba.len() == (f.width * f.height * 4) as usize) {
                Some(_) if passed => {}
                Some(f) => {
                    g.set_frame(Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&f.rgba, f.width, f.height)));
                    g.set_has_frame(true);
                    g.set_frame_error(SharedString::new());
                }
                None => {
                    g.set_has_frame(false);
                    let e = err.map(|e| crate::ru::server(&e)).unwrap_or_else(|| "пустой ответ".into());
                    g.set_frame_error(format!("Кадр недоступен: {e}").into());
                }
            }
            if again {
                frame(c);
            }
        })))
    });
}

fn render(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Ved>();
    let (Some(media), Some(spec)) = (c.ed.media.clone(), spec(c)) else { return };
    if spec.output_ms(c.ed.duration) < 500 {
        c.toast("Оставьте хотя бы полсекунды ролика", true);
        return;
    }
    if spec == (EditSpec { end_ms: spec.end_ms, ..EditSpec::default() }) && spec.end_ms.is_none() {
        c.toast("Ничего не изменено", true);
        return;
    }
    let replace = g.get_replace();
    let title = g.get_new_title().trim().to_string();
    let body = json!({ "spec": spec, "replace": replace, "title": if replace || title.is_empty() { None } else { Some(title) } });
    if replace {
        c.ask(
            "Заменить исходный файл?",
            "Обработанный ролик займёт место исходного: он останется в плейлистах и расписании, а старый файл будет удалён без возможности вернуть.",
            "Заменить",
            move |c| start(c, media, body),
        );
    } else {
        start(c, media, body);
    }
}

fn start(c: &mut Ctx, media: String, body: serde_json::Value) {
    let Some(ui) = c.window() else { return };
    ui.global::<Ved>().set_starting(true);
    let ch = c.model.ch();
    let api = c.worker.api().patient(30);
    c.worker.spawn(move |_| {
        let r = api.post(&format!("/channels/{ch}/media/{media}/edit"), &body);
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            let Some(ui) = c.window() else { return };
            let g = ui.global::<Ved>();
            g.set_starting(false);
            match r {
                Ok(r) => {
                    super::jobs::started(c, r["job"].as_u64().unwrap_or_default());
                    g.set_open(false);
                    c.toast("Обработка видео началась — прогресс в шапке окна", false);
                }
                Err(e) => c.toast(format!("Монтаж: {}", crate::ru::server(&e)), true),
            }
        })))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubbing_frames_go_coarse_to_fine_and_the_nearest_is_found() {
        let times = scrub_times(80_000);
        assert_eq!(&times[..2], &[5_000, 15_000]);
        assert_eq!(times.len(), 8 + 16 + 32 + 64 + 128);
        assert!(times.iter().all(|t| (0..80_000).contains(t)));
        // short clips stop at about half a second apart
        assert_eq!(scrub_times(10_000).len(), 8 + 16);
        assert!(scrub_times(0).is_empty());
        let frames = [(1_000, 'a'), (2_000, 'b'), (4_000, 'c')];
        assert_eq!(nearest(&frames, 0), Some(&'a'));
        assert_eq!(nearest(&frames, 1_400), Some(&'a'));
        assert_eq!(nearest(&frames, 1_600), Some(&'b'));
        assert_eq!(nearest(&frames, 3_500), Some(&'c'));
        assert_eq!(nearest(&frames, 9_000), Some(&'c'));
        assert_eq!(nearest::<char>(&[], 5), None);
    }

    #[test]
    fn colours_round_trip() {
        assert_eq!(hex(parse_hex("#1a2b3c")), "#1a2b3c");
        assert_eq!(hex(parse_hex("oops")), "#000000");
    }

    #[test]
    fn rows_show_the_time_window() {
        let r = Region {
            x: 0.1,
            y: 0.2,
            w: 0.3,
            h: 0.4,
            mode: RegionMode::Fill,
            strength: 0.5,
            color: "#ffffff".into(),
            from_ms: Some(2_000),
            to_ms: None,
        };
        let row = row(&r, 10_000);
        assert!(row.timed);
        assert_eq!((row.from_ms, row.to_ms, row.mode), (2_000.0, 10_000.0, 2));
    }
}
