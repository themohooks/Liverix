//! A stretch of the air as one file. Where the channel was recorded, the
//! picture comes from the recordings, just as it aired; the rest is put
//! together again: the past by the as-run log, the future by the schedule.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use chrono::{Duration, NaiveDateTime};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use lvx_core::history::AsRunRecord;
use lvx_core::project::ChannelData;
use lvx_core::rundown::{Origin, RundownItem};
use lvx_core::video::ExportFormat;
use lvx_core::{WallTime, add_ms, diff_ms};
use lvx_media::args::offline::Cut;

use super::{Assembly, Piece, Request, Source, Work};
use crate::channel::ChannelHandle;
use crate::channel::recordings;
use crate::jobs::JobCtl;
use crate::persist::asrun;

/// The longest stretch exported at once.
const MAX_MS: i64 = 7 * 86_400_000;
/// Recordings are named to the second: a shorter hole between two files is
/// not a real one.
const SEAM_MS: i64 = 1500;
/// The end of a file still being written is not whole yet.
const UNSAFE_TAIL_MS: i64 = 4000;
/// Shorter pieces are not worth a decoder.
const MIN_PIECE_MS: i64 = 40;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AirRequest {
    pub from: WallTime,
    pub to: WallTime,
    /// Cut the recordings without encoding again (edges fall on keyframes);
    /// only where all of it was recorded.
    #[serde(default)]
    pub fast: bool,
    #[serde(default)]
    pub format: ExportFormat,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub to_library: bool,
}

impl AirRequest {
    pub fn check(&self) -> Result<(), String> {
        self.format.check().map_err(|e| e.to_string())?;
        match diff_ms(self.to, self.from) {
            d if d <= 0 => Err("the end must be later than the beginning".into()),
            d if d > MAX_MS => Err("no more than 7 days at once".into()),
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpanSource {
    Recording,
    /// Put together again by the as-run log.
    Log,
    /// Put together by the schedule: has not aired yet.
    Plan,
    /// Nothing aired: left out of the file.
    Missing,
}

/// Where one stretch comes from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Span {
    pub from: WallTime,
    pub to: WallTime,
    pub source: SpanSource,
    /// Title of the item, or the name of the recording.
    #[serde(default)]
    pub title: String,
}

/// What an export would be made of.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Preview {
    pub spans: Vec<Span>,
    /// Length of the file.
    pub duration_ms: i64,
    pub recorded_ms: i64,
    pub rebuilt_ms: i64,
    pub planned_ms: i64,
    pub missing_ms: i64,
    /// All of it is recorded: can be cut without encoding.
    pub fast: bool,
    pub warnings: Vec<String>,
}

/// A recording and the stretch of the air in it.
#[derive(Debug, Clone, PartialEq)]
struct Recorded {
    file: PathBuf,
    from: WallTime,
    to: WallTime,
    tracks: u32,
}

/// Something that aired or will: when, and how far into it that was.
#[derive(Debug, Clone)]
struct Aired {
    item: RundownItem,
    from: WallTime,
    to: WallTime,
    planned: bool,
}

#[derive(Debug, Default)]
struct Composition {
    pieces: Vec<Piece>,
    spans: Vec<Span>,
}

/// Cover `[from, to)`: recordings first, then what aired.
fn compose(from: WallTime, to: WallTime, recs: &[Recorded], aired: &[Aired]) -> Composition {
    let mut out = Composition::default();
    let mut at = from;
    for r in recs {
        let (a, b) = (r.from.max(at), r.to.min(to));
        if diff_ms(b, a) < MIN_PIECE_MS {
            continue;
        }
        let seam = !out.pieces.is_empty() && diff_ms(a, at) < SEAM_MS;
        if a > at && !seam {
            rebuild(&mut out, at, a, aired);
        }
        out.pieces.push(Piece {
            source: Source::Recorded { file: r.file.clone(), seek_ms: diff_ms(a, r.from), tracks: r.tracks },
            start: a,
            duration_ms: diff_ms(b, a),
        });
        let title = r.file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        out.spans.push(Span { from: a, to: b, source: SpanSource::Recording, title });
        at = b;
    }
    if at < to {
        rebuild(&mut out, at, to, aired);
    }
    out
}

fn rebuild(out: &mut Composition, from: WallTime, to: WallTime, aired: &[Aired]) {
    let mut at = from;
    for (index, x) in aired.iter().enumerate() {
        let (a, b) = (x.from.max(at), x.to.min(to));
        if diff_ms(b, a) < MIN_PIECE_MS {
            continue;
        }
        missing(out, at, a);
        out.pieces.push(Piece {
            source: Source::Item { index, offset_ms: diff_ms(a, x.item.start) },
            start: a,
            duration_ms: diff_ms(b, a),
        });
        let source = if x.planned { SpanSource::Plan } else { SpanSource::Log };
        out.spans.push(Span { from: a, to: b, source, title: x.item.title.clone() });
        at = b;
    }
    missing(out, at, to);
}

fn missing(out: &mut Composition, from: WallTime, to: WallTime) {
    // changing items takes a moment on air: not a hole
    if diff_ms(to, from) >= SEAM_MS {
        out.spans.push(Span { from, to, source: SpanSource::Missing, title: String::new() });
    }
}

/// The item of a log line, as if it were on air again.
fn from_record(r: &AsRunRecord, data: &ChannelData) -> Option<Aired> {
    let to = add_ms(r.started, r.played_ms);
    if r.played_ms < MIN_PIECE_MS {
        return None;
    }
    // finished, yet played less than planned: it went on from the middle
    // after a restart of the program
    let whole = matches!(r.status, lvx_core::history::AsRunStatus::Completed);
    let offset = if whole { (r.planned_duration_ms - r.played_ms).max(0) } else { 0 };
    let offset = if offset > SEAM_MS { offset } else { 0 };
    let in_point = data.library.get(&r.media).and_then(|m| m.in_point).map_or(0, |d| d.ms());
    let item = RundownItem {
        uid: r.uid.clone(),
        media: r.media.clone(),
        title: r.title.clone(),
        kind: r.kind,
        origin: r.origin.unwrap_or(if r.rule.is_some() { Origin::Rule } else { Origin::Main }),
        category: r.category.clone(),
        block: r.block.clone(),
        block_title: r.block_title.clone(),
        block_key: r.block_key.clone(),
        playlist: None,
        rule: r.rule.clone(),
        start: add_ms(r.started, -offset),
        duration_ms: r.planned_duration_ms.max(offset + r.played_ms),
        seek_ms: r.seek_ms.unwrap_or(in_point),
        truncated: false,
        optional: false,
        priority: 0,
        fixed_start: None,
        fade_in_ms: 0,
        fade_out_ms: 0,
        cursor_after: None,
        skip_on_manual: false,
        end_at: None,
    };
    Some(Aired { item, from: r.started, to, planned: false })
}

/// Everything that aired and will around `[from, to)`, in order.
fn aired(data: &ChannelData, on_air: Option<(RundownItem, WallTime)>, now: WallTime, from: WallTime, to: WallTime) -> Vec<Aired> {
    let mut out: Vec<Aired> = Vec::new();
    if from < now {
        // a little around it, for what graphics say about the neighbours
        let (a, b) = (from - Duration::hours(6), to + Duration::hours(6));
        let mut recs = asrun::read_range(&data.asrun_dir(), a.date() - Duration::days(1), b.date());
        recs.sort_by_key(|r| r.started);
        out.extend(recs.iter().filter(|r| r.ended > a && r.started < b).filter_map(|r| from_record(r, data)));
    }
    let mut next = now;
    if let Some((mut item, started)) = on_air
        && (to > now || started < to)
    {
        // until now it is a fact, from now on a plan
        let end = add_ms(started, item.duration_ms).max(now);
        item.start = started;
        next = end;
        out.push(Aired { item: item.clone(), from: started, to: now, planned: false });
        out.push(Aired { item, from: now, to: end, planned: true });
    }
    if to > now {
        // the plan goes on past the end for "next up" plates
        let plan = crate::epg::plan_window(data, next, to + Duration::hours(1), None, None);
        out.extend(plan.items.into_iter().filter(|i| !i.is_placeholder()).map(|i| Aired {
            from: i.start,
            to: i.end(),
            item: i,
            planned: true,
        }));
    }
    out
}

/// When a recording began, by its name (`<prefix>-YYYYMMDD-HHMMSS.<ext>`).
fn began(file: &Path, prefix: &str) -> Option<WallTime> {
    let stem = file.file_stem()?.to_str()?;
    NaiveDateTime::parse_from_str(stem.strip_prefix(prefix)?.strip_prefix('-')?, "%Y%m%d-%H%M%S").ok()
}

/// Recordings that hold a part of `[from, to)`.
async fn recorded(dir: &Path, prefix: &str, ffprobe: &str, from: WallTime, to: WallTime) -> Vec<Recorded> {
    let files: Vec<_> = recordings::list(dir, prefix).into_iter().filter_map(|f| Some((began(&f.path, prefix)?, f))).collect();
    let mut out = Vec::new();
    for (i, (start, f)) in files.iter().enumerate() {
        let next = files.get(i + 1).map(|n| n.0);
        if *start >= to || next.is_some_and(|n| n <= from) {
            continue;
        }
        let Ok(p) = lvx_media::probe::probe(ffprobe, &f.path.to_string_lossy()).await else {
            tracing::warn!("recording {} cannot be read", f.path.display());
            continue;
        };
        if p.info.video.is_none() || p.info.cover {
            continue;
        }
        let modified = chrono::DateTime::<chrono::Local>::from(f.modified).naive_local();
        let mut end = if p.duration_ms > 0 { add_ms(*start, p.duration_ms) } else { modified };
        let writing = SystemTime::now().duration_since(f.modified).is_ok_and(|d| d.as_secs() < 15);
        if writing {
            end = end.min(add_ms(modified, -UNSAFE_TAIL_MS));
        }
        // the next file begins where this one ends
        if let Some(n) = next {
            end = end.min(n);
        }
        if end > *start {
            out.push(Recorded { file: f.path.clone(), from: *start, to: end, tracks: u32::from(p.info.has_audio) });
        }
    }
    out
}

struct Found {
    data: ChannelData,
    items: Vec<RundownItem>,
    composition: Composition,
    warnings: Vec<String>,
}

async fn find(h: &ChannelHandle, r: &AirRequest) -> Result<Found, String> {
    r.check()?;
    let ffprobe = h.shared.app.ffmpeg.ffprobe.clone();
    let (dir, prefix) = h.read(|d| (d.dir.join(&d.config.record.dir), d.config.record.file_prefix(&d.config.id)));
    let recs = recorded(&dir, &prefix, &ffprobe, r.from, r.to).await;
    let on_air = h.status().on_air.map(|o| (o.item, o.started));
    let data = h.read(|d| d.clone());
    let (from, to) = (r.from, r.to);
    let (data, aired) = tokio::task::spawn_blocking(move || {
        let list = aired(&data, on_air, chrono::Local::now().naive_local(), from, to);
        (data, list)
    })
    .await
    .map_err(|e| e.to_string())?;
    let composition = compose(from, to, &recs, &aired);
    let mut warnings = Vec::new();
    for p in &composition.pieces {
        let Source::Item { index, .. } = p.source else { continue };
        let i = &aired[index].item;
        let problem = match data.library.get(&i.media) {
            _ if i.media.is_empty() => continue,
            None => "is no longer in the library",
            Some(m) if m.is_url() => "was a live stream",
            Some(_) => continue,
        };
        let w = format!("«{}» {problem}; an empty picture stands in for it", i.title);
        if !warnings.contains(&w) {
            warnings.push(w);
        }
    }
    Ok(Found { data, items: aired.into_iter().map(|a| a.item).collect(), composition, warnings })
}

fn summary(c: &Composition, warnings: Vec<String>) -> Preview {
    let of = |s: SpanSource| c.spans.iter().filter(|x| x.source == s).map(|x| diff_ms(x.to, x.from)).sum::<i64>();
    let (recorded_ms, rebuilt_ms, planned_ms) = (of(SpanSource::Recording), of(SpanSource::Log), of(SpanSource::Plan));
    Preview {
        spans: c.spans.clone(),
        duration_ms: recorded_ms + rebuilt_ms + planned_ms,
        recorded_ms,
        rebuilt_ms,
        planned_ms,
        missing_ms: of(SpanSource::Missing),
        fast: recorded_ms > 0 && rebuilt_ms + planned_ms == 0,
        warnings,
    }
}

/// What the export would be made of, without making it.
pub async fn preview(h: &ChannelHandle, r: &AirRequest) -> Result<Preview, String> {
    let f = find(h, r).await?;
    Ok(summary(&f.composition, f.warnings))
}

/// Job body.
pub async fn run(h: ChannelHandle, r: AirRequest, ctl: JobCtl) -> Result<Value, String> {
    ctl.progress(0.0, "поиск записей");
    let f = find(&h, &r).await?;
    if f.composition.pieces.is_empty() {
        return Err("nothing aired in this time".into());
    }
    let work = if r.fast {
        if !summary(&f.composition, vec![]).fast {
            return Err("not all of it is recorded: export without the fast mode".into());
        }
        let cut = |p: &Piece| match &p.source {
            Source::Recorded { file, seek_ms, .. } => Some(Cut { file: file.clone(), from_ms: *seek_ms, to_ms: seek_ms + p.duration_ms }),
            Source::Item { .. } => None,
        };
        Work::Copy(f.composition.pieces.iter().filter_map(cut).collect(), r.format.container)
    } else {
        Work::Render(Assembly {
            data: Arc::new(Assembly::snapshot(&f.data, &r.format)),
            root: h.shared.root.clone(),
            format: r.format.clone(),
            items: f.items,
            pieces: f.composition.pieces,
            warnings: f.warnings,
        })
    };
    let stem = match super::file_stem(&r.title) {
        s if s.is_empty() => format!("air-{}", r.from.format("%Y%m%d-%H%M%S")),
        s => s,
    };
    let title = match r.title.trim() {
        "" => format!("Эфир {}", r.from.format("%d.%m.%Y %H:%M")),
        t => t.to_string(),
    };
    super::run(h, Request { stem, title, to_library: r.to_library, work }, ctl).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use lvx_core::config::ChannelConfig;
    use lvx_core::history::AsRunStatus;
    use lvx_core::media::MediaKind;

    fn t(s: i64) -> WallTime {
        let d = chrono::NaiveDate::from_ymd_opt(2026, 10, 21).unwrap().and_hms_opt(10, 0, 0).unwrap();
        d + Duration::seconds(s)
    }

    fn rec(a: i64, b: i64) -> Recorded {
        Recorded { file: format!("a-{a}.mkv").into(), from: t(a), to: t(b), tracks: 1 }
    }

    fn line(media: &str, from: i64, played: i64, planned: i64) -> AsRunRecord {
        AsRunRecord {
            channel: "a".into(),
            uid: format!("{media}{from}"),
            media: media.into(),
            title: media.to_uppercase(),
            kind: MediaKind::Program,
            category: None,
            block: None,
            rule: None,
            block_title: None,
            block_key: None,
            origin: Some(Origin::Main),
            planned_start: t(from),
            started: t(from),
            ended: t(from + played),
            planned_duration_ms: planned * 1000,
            seek_ms: None,
            played_ms: played * 1000,
            status: AsRunStatus::Completed,
            note: String::new(),
        }
    }

    fn items(l: &[AsRunRecord]) -> Vec<Aired> {
        let d = ChannelData::new("x".into(), ChannelConfig::new("a"));
        l.iter().filter_map(|r| from_record(r, &d)).collect()
    }

    fn sources(c: &Composition) -> Vec<(SpanSource, i64, i64)> {
        c.spans.iter().map(|s| (s.source, diff_ms(s.from, t(0)) / 1000, diff_ms(s.to, t(0)) / 1000)).collect()
    }

    #[test]
    fn the_recording_wins_and_the_log_fills_the_hole() {
        let log = items(&[line("a", 0, 60, 60), line("b", 60, 60, 60), line("c", 120, 60, 60)]);
        let c = compose(t(10), t(170), &[rec(0, 50), rec(100, 200)], &log);
        use SpanSource::*;
        assert_eq!(sources(&c), [(Recording, 10, 50), (Log, 50, 60), (Log, 60, 100), (Recording, 100, 170)]);
        assert_eq!(c.pieces[0].source, Source::Recorded { file: "a-0.mkv".into(), seek_ms: 10_000, tracks: 1 });
        assert_eq!(c.pieces[1].source, Source::Item { index: 0, offset_ms: 50_000 });
        assert!(!summary(&c, vec![]).fast);
        assert_eq!(summary(&c, vec![]).duration_ms, 160_000);
    }

    #[test]
    fn a_seam_between_files_is_not_a_hole() {
        let log = items(&[line("a", 0, 200, 200)]);
        let c = compose(t(0), t(120), &[rec(0, 59), rec(60, 200)], &log);
        assert_eq!(c.pieces.len(), 2);
        assert!(summary(&c, vec![]).fast);
    }

    #[test]
    fn silence_of_the_channel_is_left_out() {
        let c = compose(t(0), t(100), &[], &items(&[line("a", 10, 20, 20), line("b", 60, 40, 40)]));
        use SpanSource::*;
        assert_eq!(sources(&c), [(Missing, 0, 10), (Log, 10, 30), (Missing, 30, 60), (Log, 60, 100)]);
        assert_eq!(summary(&c, vec![]).missing_ms, 40_000);
    }

    #[test]
    fn an_item_resumed_after_a_restart_goes_on_from_the_middle() {
        let c = compose(t(0), t(100), &[], &items(&[line("a", 20, 40, 60)]));
        assert_eq!(c.pieces[0].source, Source::Item { index: 0, offset_ms: 20_000 });
        assert_eq!(c.pieces[0].duration_ms, 40_000);
    }

    #[test]
    fn a_broken_off_item_keeps_its_planned_end() {
        let mut l = line("a", 0, 10, 60);
        l.status = AsRunStatus::Interrupted;
        let i = &items(&[l])[0];
        assert_eq!((i.item.duration_ms, i.to), (60_000, t(10)));
    }

    #[test]
    fn the_name_of_a_recording_tells_its_start() {
        assert_eq!(began(Path::new("r/my-tv-20261021-100000.mkv"), "my-tv"), Some(t(0)));
        assert_eq!(began(Path::new("r/my-tv-x.mkv"), "my-tv"), None);
    }

    #[test]
    fn a_stretch_must_make_sense() {
        let r =
            |a, b| AirRequest { from: t(a), to: t(b), fast: false, format: Default::default(), title: String::new(), to_library: false };
        assert!(r(0, 10).check().is_ok());
        assert!(r(10, 10).check().is_err());
        assert!(r(0, 8 * 86_400).check().is_err());
    }
}
