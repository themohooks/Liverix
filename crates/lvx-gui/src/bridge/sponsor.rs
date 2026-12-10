//! SponsorBlock in the media edit sheet: segments of a downloaded YouTube
//! video (loaded from the server when the item has none yet); they are cut
//! on the video track of the editor. Also the rows of the download dialog
//! and of the editor's track.

use std::collections::HashSet;

use serde_json::json;
use slint::{Color, ComponentHandle, SharedString};

use lvx_core::media::web::{self, SPONSOR_DEFAULT_CUT, SponsorSegment};
use lvx_core::media::{MediaItem, WebSource};

use super::{Ctx, vec_model, with};
use crate::fmt::hms;
use crate::net::Msg;
use crate::shell::{AppWindow, Sb, SponsorRow};

#[derive(Default)]
pub struct SponsorState {
    /// Item shown in the edit sheet.
    media: Option<String>,
    /// Items already asked automatically this session (not again on reopen).
    asked: HashSet<String>,
}

pub fn connect(ui: &AppWindow) {
    let g = ui.global::<Sb>();
    g.on_refresh(|| with(|c| refresh(c, false)));
    g.on_cut(|| {
        with(|c| {
            if let Some(id) = c.sb.media.clone() {
                super::editor::open_cutting(c, &id);
            }
        })
    });
    g.on_open_page(|| {
        with(|c| {
            let Some(w) = current(c).and_then(|m| source_of(&m)) else { return };
            let url = if w.url.is_empty() { format!("https://www.youtube.com/watch?v={}", w.id) } else { w.url };
            if let Err(e) = crate::update::local::open(&url) {
                c.toast(e, true);
            }
        })
    });
}

/// SponsorBlock's colours for its categories.
pub fn tint(category: &str) -> Color {
    let rgb = match category {
        "sponsor" => 0x00d400,
        "selfpromo" => 0xd6c800,
        "interaction" => 0xcc00ff,
        "intro" => 0x00b8b8,
        "outro" => 0x2a4cf0,
        "preview" => 0x008fd6,
        "hook" => 0x395699,
        "music_offtopic" => 0xff9900,
        "filler" => 0x7300ff,
        "poi_highlight" => 0xff1684,
        "exclusive_access" => 0x008a5c,
        _ => 0x888888,
    };
    Color::from_rgb_u8((rgb >> 16) as u8, (rgb >> 8 & 0xff) as u8, (rgb & 0xff) as u8)
}

/// `0:12 – 0:45 · 33 с`.
fn range(s: &SponsorSegment) -> String {
    let len = (s.end_ms - s.start_ms).max(0);
    if s.action == "poi" {
        return hms(s.start_ms);
    }
    if s.action == "full" {
        return "всё видео".into();
    }
    let len = if len >= 60_000 { hms(len) } else { format!("{} с", (len as f64 / 1000.0).round() as i64) };
    format!("{} – {} · {len}", hms(s.start_ms), hms(s.end_ms))
}

/// Rows for the segments of a video of `duration` ms (original length).
pub fn segment_rows(segments: &[SponsorSegment], duration: i64, chosen: &HashSet<String>) -> Vec<SponsorRow> {
    let total = segments.iter().map(|s| s.end_ms).fold(duration, i64::max).max(1) as f32;
    segments
        .iter()
        .map(|s| SponsorRow {
            key: s.uuid.clone().into(),
            title: web::category_name(&s.category).into(),
            range: range(s).into(),
            tint: tint(&s.category),
            x: s.start_ms as f32 / total,
            w: if s.action == "full" { 1.0 } else { (s.end_ms - s.start_ms).max(0) as f32 / total },
            checked: s.removed || (s.cuttable() && chosen.contains(&s.uuid)),
            removed: s.removed,
            enabled: s.cuttable(),
        })
        .collect()
}

/// Rows for whole categories (a playlist: segments are not known yet).
pub fn category_rows(chosen: &HashSet<String>) -> Vec<SponsorRow> {
    web::SPONSOR_CATEGORIES
        .iter()
        .filter(|(c, _)| *c != "poi_highlight" && *c != "exclusive_access")
        .map(|(c, name)| SponsorRow {
            key: (*c).into(),
            title: (*name).into(),
            range: SharedString::new(),
            tint: tint(c),
            x: 0.0,
            w: 0.0,
            checked: chosen.contains(*c),
            removed: false,
            enabled: true,
        })
        .collect()
}

/// Segments cut by default: the obvious advertising categories.
pub fn default_choice(segments: &[SponsorSegment]) -> HashSet<String> {
    segments.iter().filter(|s| s.cuttable() && SPONSOR_DEFAULT_CUT.contains(&s.category.as_str())).map(|s| s.uuid.clone()).collect()
}

fn source_of(m: &MediaItem) -> Option<WebSource> {
    m.web.clone().or_else(|| m.meta.get("source_url").and_then(|u| WebSource::from_url(u))).filter(WebSource::is_youtube)
}

fn current(c: &Ctx) -> Option<MediaItem> {
    let id = c.sb.media.as_ref()?;
    c.model.library.iter().find(|m| &m.id == id).cloned()
}

/// The edit sheet opened for `m`.
pub fn load(c: &mut Ctx, m: &MediaItem) {
    c.sb.media = Some(m.id.clone());
    if let Some(ui) = c.window() {
        let g = ui.global::<Sb>();
        g.set_loading(false);
        g.set_status_error(false);
    }
    let sponsor = m.web.as_ref().and_then(|w| w.sponsor.as_ref());
    show(c);
    // asked once: an item without segments from before ids were kept
    if source_of(m).is_some() && sponsor.is_none() && c.sb.asked.insert(m.id.clone()) {
        refresh(c, true);
    }
}

/// The library changed (a cut finished, another window edited the item).
pub fn library_changed(c: &mut Ctx) {
    if c.sb.media.is_some() {
        show(c);
    }
}

fn show(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Sb>();
    let Some(m) = current(c) else {
        g.set_video_id(SharedString::new());
        return;
    };
    let Some(w) = source_of(&m) else {
        g.set_video_id(SharedString::new());
        g.set_rows(vec_model(Vec::new()));
        return;
    };
    g.set_video_id(w.id.clone().into());
    g.set_page(w.url.clone().into());
    let Some(s) = &w.sponsor else {
        g.set_rows(vec_model(Vec::new()));
        g.set_cuttable(0);
        if !g.get_loading() && !g.get_status_error() {
            g.set_status("Сегменты ещё не загружены".into());
        }
        return;
    };
    // the original length: the file plus what was taken out of it
    let original = s.original_time(m.duration.ms());
    let all: HashSet<String> = s.segments.iter().map(|x| x.uuid.clone()).collect();
    g.set_rows(vec_model(segment_rows(&s.segments, original, &all)));
    g.set_cuttable(s.cuttable().filter(|x| s.file_range(x).is_some()).count() as i32);
    if !g.get_loading() && !g.get_status_error() {
        let when = s.fetched_at.format("%d.%m.%Y %H:%M");
        let text = if s.segments.is_empty() {
            format!("В SponsorBlock нет сегментов этого видео · проверено {when}")
        } else {
            let gone = s.segments.iter().filter(|x| x.removed).count();
            let mut t = format!("Сегментов: {} · загружены {when}", s.segments.len());
            if gone > 0 {
                t.push_str(&format!(" · вырезано {gone}"));
            }
            t
        };
        g.set_status(text.into());
    }
}

/// Ask the server to read the segments again; `quiet`: an automatic try.
fn refresh(c: &mut Ctx, quiet: bool) {
    let Some(id) = c.sb.media.clone() else { return };
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Sb>();
    g.set_loading(true);
    g.set_status_error(false);
    g.set_status("Загрузка сегментов SponsorBlock…".into());
    let ch = c.model.ch();
    let api = c.worker.api().patient(40);
    c.worker.spawn(move |_| {
        let r: Result<WebSource, String> = api
            .post(&format!("/channels/{ch}/media/{id}/sponsor"), &json!({}))
            .and_then(|v| serde_json::from_value(v).map_err(|e| e.to_string()));
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            match r {
                Ok(w) => {
                    // the server stored it: keep the local copy in step until the library reloads
                    if let Some(m) = c.model.library.iter_mut().find(|m| m.id == id) {
                        m.web = Some(w.clone());
                    }
                    if let Some(ui) = c.window() {
                        ui.global::<Sb>().set_loading(false);
                    }
                    show(c);
                }
                Err(e) => {
                    if let Some(ui) = c.window() {
                        let g = ui.global::<Sb>();
                        g.set_loading(false);
                        g.set_status_error(true);
                        g.set_status(format!("SponsorBlock: {}", crate::ru::server(&e)).into());
                    }
                    if !quiet {
                        c.toast(format!("SponsorBlock: {}", crate::ru::server(&e)), true);
                    }
                }
            }
        })))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(uuid: &str, cat: &str, a: i64, b: i64) -> SponsorSegment {
        SponsorSegment { uuid: uuid.into(), category: cat.into(), action: "skip".into(), start_ms: a, end_ms: b, removed: false }
    }

    #[test]
    fn rows_and_default_choice() {
        let segs = vec![seg("a", "sponsor", 10_000, 40_000), seg("b", "intro", 0, 5_000)];
        let chosen = default_choice(&segs);
        assert!(chosen.contains("a") && !chosen.contains("b"));
        let rows = segment_rows(&segs, 100_000, &chosen);
        assert_eq!(rows[0].title, "Спонсорская реклама");
        assert!(rows[0].checked && !rows[1].checked);
        assert!((rows[0].x - 0.1).abs() < 1e-6 && (rows[0].w - 0.3).abs() < 1e-6);
        assert_eq!(rows[0].range.as_str(), format!("{} – {} · 30 с", hms(10_000), hms(40_000)));
    }
}
