//! Nightly check of a channel and the morning report: are the library's
//! files still there and readable, and will the next day's plan play —
//! every planned file probed again, too short files, gaps filled by the
//! slate, planner warnings, configuration problems; and across the library:
//! sound out of step with the picture, a picture of another shape or much
//! smaller than the channel's frame, rights running out.
//!
//! Runs once a day at `night.at` of the channel (see [`spawn`]) or on
//! request; reports are kept in `reports/morning-<date>.json` of the
//! channel directory and announced as an event (a warning when something
//! needs a look).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use lvx_core::media::MediaKind;
use lvx_core::project::paths;
use lvx_core::rundown::WarningKind;
use lvx_core::{Ms, WallTime};

use crate::channel::ChannelHandle;
use crate::channel::events::{EventKind, Level};

/// Hours of plan the run-through covers.
pub const HOURS: i64 = 24;
/// Reports kept per channel.
const KEEP: usize = 30;
/// Rights ending this soon are reported.
pub const RIGHTS_DAYS: i64 = 7;
/// Sound this far from the picture is out of step, ms.
const SYNC_MS: i64 = 200;
/// Sound ending this far from the picture, ms.
const LENGTH_MS: i64 = 2_000;

/// What is off in a file's picture and sound for a `w`×`h` channel:
/// `("sync" | "picture", message)`.
pub fn quality(p: &lvx_core::media::ProbeInfo, w: u32, h: u32) -> Vec<(&'static str, String)> {
    let mut out = vec![];
    if let Some(d) = p.av_offset_ms.filter(|d| d.abs() > SYNC_MS) {
        let s = if d > 0 { "отстаёт от картинки" } else { "опережает картинку" };
        out.push(("sync", format!("звук {s} на {} мс", d.abs())));
    }
    if let Some(d) = p.av_length_gap_ms.filter(|d| d.abs() > LENGTH_MS) {
        let s = if d > 0 { "длиннее" } else { "короче" };
        out.push(("sync", format!("звук {s} картинки на {:.1} с", d.abs() as f64 / 1000.0)));
    }
    let Some(v) = p.video.as_ref().filter(|_| !p.cover) else { return out };
    if w > 0
        && h > 0
        && let Some(a) = v.aspect()
    {
        let frame = w as f64 / h as f64;
        if (a / frame - 1.0).abs() > 0.03 {
            out.push(("picture", format!("соотношение сторон {} при кадре канала {}", ratio(a), ratio(frame))));
        }
    }
    // less than two thirds of the frame's height: visibly soft upscaled
    if h > 0 && v.height > 0 && v.height * 3 < h * 2 {
        out.push(("picture", format!("разрешение {}×{} при кадре канала {w}×{h}", v.width, v.height)));
    }
    out
}

fn ratio(a: f64) -> String {
    for (n, d) in [(16, 9), (4, 3), (9, 16), (1, 1), (4, 5), (21, 9), (5, 4), (3, 2)] {
        if (a - n as f64 / d as f64).abs() < 0.02 {
            return format!("{n}:{d}");
        }
    }
    format!("{a:.2}:1")
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Problem {
    pub media: String,
    pub title: String,
    pub message: String,
    /// First time it airs in the checked plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub airs: Option<WallTime>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub at: WallTime,
    /// Checked plan window.
    pub from: WallTime,
    pub to: WallTime,
    /// Library items looked at (files only, not streams or scenes).
    pub files: usize,
    /// Files probed again (planned, or with an earlier error).
    pub probed: usize,
    /// Planned items in the window.
    pub items: usize,
    /// Time on the slate (gaps with nothing to play), ms.
    pub slate_ms: Ms,
    pub missing: Vec<Problem>,
    pub broken: Vec<Problem>,
    /// Planned for longer than the file lasts.
    pub short: Vec<Problem>,
    /// Sound starting or ending apart from the picture.
    #[serde(default)]
    pub sync: Vec<Problem>,
    /// Another aspect ratio than the channel's frame, or a low resolution.
    #[serde(default)]
    pub picture: Vec<Problem>,
    /// Rights ending within [`RIGHTS_DAYS`] days.
    #[serde(default)]
    pub rights: Vec<Problem>,
    /// Planner warnings (gaps, overlaps, empty sources …).
    pub warnings: Vec<String>,
    /// Configuration problems (validation errors).
    pub config: Vec<String>,
}

impl Report {
    /// Problems that put the air at risk.
    pub fn problems(&self) -> usize {
        self.missing.len() + self.broken.len() + self.short.len() + self.config.len()
    }

    /// Things to look at that do not stop the air.
    pub fn notes(&self) -> usize {
        self.sync.len() + self.picture.len() + self.rights.len()
    }

    /// One line for events and notifications.
    pub fn summary(&self) -> String {
        if self.problems() == 0 && self.warnings.is_empty() && self.slate_ms == 0 && self.notes() == 0 {
            return format!("Ночная проверка: всё в порядке · {} в плане на сутки, {} файлов", self.items, self.files);
        }
        let mut parts = Vec::new();
        if !self.missing.is_empty() {
            parts.push(format!("нет файлов: {}", self.missing.len()));
        }
        if !self.broken.is_empty() {
            parts.push(format!("не читаются: {}", self.broken.len()));
        }
        if !self.short.is_empty() {
            parts.push(format!("короче плана: {}", self.short.len()));
        }
        if !self.sync.is_empty() {
            parts.push(format!("звук не в такт: {}", self.sync.len()));
        }
        if !self.picture.is_empty() {
            parts.push(format!("картинка не по кадру: {}", self.picture.len()));
        }
        if !self.rights.is_empty() {
            parts.push(format!("права истекают: {}", self.rights.len()));
        }
        if self.slate_ms > 0 {
            parts.push(format!("заставка {} мин", (self.slate_ms + 59_999) / 60_000));
        }
        if !self.warnings.is_empty() {
            parts.push(format!("предупреждений планировщика: {}", self.warnings.len()));
        }
        if !self.config.is_empty() {
            parts.push(format!("ошибок настроек: {}", self.config.len()));
        }
        format!("Ночная проверка: {}", parts.join(", "))
    }
}

pub fn dir(channel_dir: &Path) -> PathBuf {
    channel_dir.join("reports")
}

fn file(channel_dir: &Path, date: chrono::NaiveDate) -> PathBuf {
    dir(channel_dir).join(format!("morning-{}.json", date.format("%Y-%m-%d")))
}

/// The newest report.
pub fn latest(channel_dir: &Path) -> Option<Report> {
    let mut names: Vec<PathBuf> = std::fs::read_dir(dir(channel_dir))
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("morning-") && n.ends_with(".json")))
        .collect();
    names.sort();
    let text = std::fs::read(names.last()?).ok()?;
    serde_json::from_slice(&text).ok()
}

fn save(channel_dir: &Path, r: &Report) {
    let p = file(channel_dir, r.at.date());
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Ok(json) = serde_json::to_vec_pretty(r) {
        let _ = lvx_core::project::files::write_atomic(&p, &json);
    }
    // rotate
    if let Ok(rd) = std::fs::read_dir(dir(channel_dir)) {
        let mut old: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("morning-")))
            .collect();
        old.sort();
        let n = old.len().saturating_sub(KEEP);
        for p in old.into_iter().take(n) {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Check the channel now; the report is saved and announced.
/// Automations of the other channels of the project, from their folders.
fn other_automations(dir: &std::path::Path, me: &str) -> Vec<(String, lvx_core::automation::Automation)> {
    let Some(rd) = dir.parent().and_then(|p| std::fs::read_dir(p).ok()) else { return Vec::new() };
    rd.flatten()
        .filter_map(|e| {
            let id = e.file_name().to_string_lossy().to_string();
            (id != me).then_some(())?;
            let automation = lvx_core::project::files::read_json(&e.path().join("automation.json")).ok()?;
            Some((id, automation))
        })
        .collect()
}

pub async fn run(h: &ChannelHandle) -> Report {
    let now = chrono::Local::now().naive_local();
    let to = lvx_core::add_ms(now, HOURS * 3_600_000);
    let root = h.shared.root.clone();
    let ffprobe = h.shared.app.ffmpeg.ffprobe.clone();
    let hh = h.clone();
    let Ok((data, plan, config)) = tokio::task::spawn_blocking(move || {
        hh.read(|d| {
            let plan = crate::epg::plan_window(d, now, to, None, None);
            let config: Vec<String> = lvx_core::validate::validate_channel(d)
                .issues
                .into_iter()
                .filter(|i| i.severity == lvx_core::validate::Severity::Error)
                .map(|i| format!("{}: {}", i.location, i.message))
                .collect();
            (d.clone(), plan, config)
        })
    })
    .await
    else {
        return Report { at: now, from: now, to, config: vec!["план не собрался".into()], ..Default::default() };
    };

    // first airing and the longest planned use of each media
    let mut airs: BTreeMap<&str, (WallTime, Ms)> = BTreeMap::new();
    let mut slate_ms = 0;
    for it in &plan.items {
        if it.is_slate() || it.media.is_empty() {
            slate_ms += it.duration_ms;
            continue;
        }
        let e = airs.entry(it.media.as_str()).or_insert((it.start, 0));
        e.1 = e.1.max(it.seek_ms + it.duration_ms);
    }

    let mut r = Report { at: now, from: now, to, items: plan.items.len(), slate_ms, config, ..Default::default() };
    r.warnings = plan.warnings.iter().filter(|w| w.kind != WarningKind::MissingMedia).map(|w| w.message.clone()).collect();
    // premieres in the window, the channel's own and simulcast to it
    let others = other_automations(&data.dir, h.id());
    for s in data.automation.premieres_for(h.id(), &others) {
        let p = s.premiere;
        if p.enabled && p.at >= now && p.at <= to && data.library.get(&p.media).is_none() {
            let from = s.origin.map(|o| format!(" с канала {o}")).unwrap_or_default();
            r.missing.push(Problem {
                media: p.media.clone(),
                title: p.title.clone(),
                message: format!("премьера{from} в {}: ролика «{}» нет в медиатеке канала", p.at.format("%d.%m %H:%M"), p.media),
                airs: Some(p.at),
            });
        }
    }
    let mut probed = Vec::new();
    let (fw, fh) = (data.config.video.width, data.config.video.height);
    for m in &data.library.items {
        if m.is_url() || m.is_scene() || m.kind == MediaKind::Stream {
            continue;
        }
        r.files += 1;
        let planned = airs.get(m.id.as_str()).copied();
        let problem = |message: String| Problem { media: m.id.clone(), title: m.title.clone(), message, airs: planned.map(|p| p.0) };
        if let Some(u) = m.rights.as_ref().and_then(|r| r.until)
            && u >= now.date()
            && (u - now.date()).num_days() < RIGHTS_DAYS
        {
            r.rights.push(problem(format!("права до {}", u.format("%d.%m.%Y"))));
        }
        let path = paths::resolve_str(&root, &m.path);
        if !Path::new(&path).exists() {
            r.missing.push(problem(format!("нет файла {}", m.path)));
            continue;
        }
        // images need no probe; planned files and earlier failures do
        if m.kind == MediaKind::Image {
            continue;
        }
        let look = |p: &lvx_core::media::ProbeInfo, r: &mut Report| {
            for (kind, msg) in quality(p, fw, fh) {
                if kind == "sync" { &mut r.sync } else { &mut r.picture }.push(problem(msg));
            }
        };
        // what was learned before, for files not on air tomorrow
        if planned.is_none() && m.probe.error.is_none() {
            look(&m.probe, &mut r);
            continue;
        }
        r.probed += 1;
        match lvx_media::probe::probe(&ffprobe, &path).await {
            Ok(p) => {
                if let Some((_, need)) = planned
                    && p.duration_ms > 0
                    && p.duration_ms + 1000 < need
                {
                    r.short.push(problem(format!("файл {} с, а в плане {} с", p.duration_ms / 1000, need / 1000)));
                }
                look(&p.info, &mut r);
                probed.push((m.id.clone(), Ok(p)));
            }
            Err(e) => {
                r.broken.push(problem(e.to_string()));
                probed.push((m.id.clone(), Err(e.to_string())));
            }
        }
    }
    // keep what was learned
    if !probed.is_empty() {
        let root2 = root.clone();
        let _ = h
            .modify(move |d| {
                for (id, res) in probed {
                    if let Some(m) = d.library.get_mut(&id) {
                        match res {
                            Ok(p) => {
                                m.duration = lvx_core::Dur(p.duration_ms);
                                m.probe = p.info;
                                crate::library::attach_subtitles(m, &root2);
                            }
                            Err(e) => m.probe.error = Some(e),
                        }
                    }
                }
                Ok(())
            })
            .await;
    }
    for list in [&mut r.missing, &mut r.broken, &mut r.short, &mut r.sync, &mut r.picture, &mut r.rights] {
        // what airs first comes first; what does not air at all, last
        list.sort_by_key(|p| (p.airs.is_none(), p.airs));
    }
    let channel_dir = data.dir.clone();
    let saved = r.clone();
    let _ = tokio::task::spawn_blocking(move || save(&channel_dir, &saved)).await;
    let level = if r.problems() > 0 { Level::Warning } else { Level::Info };
    h.publish(level, EventKind::Message { text: r.summary() });
    r
}

/// Check every channel once a day at its `night.at` (local time), when the
/// day's report is not there yet.
pub fn spawn(channels: Arc<RwLock<BTreeMap<String, ChannelHandle>>>) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let now = chrono::Local::now().naive_local();
            let due: Vec<ChannelHandle> = channels
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .values()
                .filter(|h| {
                    h.read(|d| {
                        let n = &d.config.night;
                        n.enabled && n.time().is_some_and(|t| now.time() >= t) && !file(&d.dir, now.date()).exists()
                    })
                })
                .cloned()
                .collect();
            for h in due {
                let r = run(&h).await;
                tracing::info!(channel = %h.shared.id, "{}", r.summary());
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_names_what_to_look_at() {
        let mut r = Report { items: 40, files: 120, ..Default::default() };
        assert!(r.summary().contains("всё в порядке"));
        r.missing.push(Problem { media: "a".into(), title: "A".into(), message: "нет файла".into(), airs: None });
        r.slate_ms = 61_000;
        let s = r.summary();
        assert!(s.contains("нет файлов: 1") && s.contains("заставка 2 мин"), "{s}");
        assert_eq!(r.problems(), 1);
    }

    #[test]
    fn picture_and_sound_off_the_channel_are_named() {
        use lvx_core::media::{ProbeInfo, VideoInfo};
        let v = |w, h, dar: &str| ProbeInfo {
            video: Some(VideoInfo { width: w, height: h, fps: 25.0, codec: "h264".into(), dar: dar.into() }),
            has_audio: true,
            ..Default::default()
        };
        assert!(quality(&v(1920, 1080, "16:9"), 1920, 1080).is_empty());
        // anamorphic SD shown 16:9 is right; shown 4:3 is not, and small
        let sd = quality(&v(720, 576, "4:3"), 1920, 1080);
        assert_eq!(sd.len(), 2, "{sd:?}");
        assert!(sd[0].1.contains("4:3") && sd[0].1.contains("16:9"), "{sd:?}");
        assert!(sd[1].1.contains("720×576"), "{sd:?}");
        assert_eq!(quality(&v(720, 576, "16:9"), 1920, 1080).len(), 1);
        let mut late = v(1920, 1080, "");
        late.av_offset_ms = Some(400);
        late.av_length_gap_ms = Some(-5_000);
        let q = quality(&late, 1920, 1080);
        assert_eq!(q.iter().filter(|(k, _)| *k == "sync").count(), 2, "{q:?}");
        assert!(q[0].1.contains("отстаёт") && q[1].1.contains("короче картинки на 5.0 с"), "{q:?}");
        let r = Report {
            sync: vec![Problem { media: "a".into(), title: "A".into(), message: String::new(), airs: None }],
            ..Default::default()
        };
        assert!(r.summary().contains("звук не в такт: 1"), "{}", r.summary());
        assert_eq!(r.problems(), 0);
    }

    #[test]
    fn reports_are_saved_rotated_and_read_back() {
        let t = tempfile::tempdir().unwrap();
        let base = chrono::NaiveDate::from_ymd_opt(2026, 1, 1).unwrap().and_hms_opt(4, 30, 0).unwrap();
        for d in 0..(KEEP as i64 + 3) {
            let r = Report { at: base + chrono::Duration::days(d), items: d as usize, ..Default::default() };
            save(t.path(), &r);
        }
        assert_eq!(std::fs::read_dir(dir(t.path())).unwrap().count(), KEEP);
        assert_eq!(latest(t.path()).unwrap().items, KEEP + 2);
    }
}
