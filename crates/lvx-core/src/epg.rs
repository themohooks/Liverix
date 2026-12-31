//! Programme guide (EPG): programmes cut out of the as-run log and the
//! planned rundown, written as XMLTV or JSON.
//!
//! In block mode a programme is one schedule block instance (all items with
//! the same `block_key`, inserts included). In item mode it is one main
//! video; inserts that follow it belong to it.

use chrono::NaiveDate;
use serde::Serialize;

use crate::config::EpgMode;
use crate::history::{AsRunRecord, AsRunStatus};
use crate::media::Library;
use crate::planner::PlanMode;
use crate::rundown::{Origin, RundownItem};
use crate::schedule::{Block, ScheduleSet};
use crate::{Ms, WallTime, add_ms};

/// One entry of the guide.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Programme {
    pub start: WallTime,
    pub stop: WallTime,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desc: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// Schedule block id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block: Option<String>,
    /// Media id (item mode, or a block with a single video).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media: Option<String>,
}

/// One aired or planned item, from either source.
#[derive(Debug, Clone)]
pub struct Slot {
    pub start: WallTime,
    pub duration_ms: Ms,
    pub media: String,
    pub title: String,
    pub origin: Origin,
    pub category: Option<String>,
    pub block: Option<String>,
    pub block_title: Option<String>,
    pub block_key: Option<String>,
}

impl Slot {
    fn end(&self) -> WallTime {
        add_ms(self.start, self.duration_ms)
    }
}

impl From<&RundownItem> for Slot {
    fn from(i: &RundownItem) -> Self {
        Slot {
            start: i.start,
            duration_ms: i.duration_ms,
            media: i.media.clone(),
            title: i.title.clone(),
            origin: i.origin,
            category: i.category.clone(),
            block: i.block.clone(),
            block_title: i.block_title.clone(),
            block_key: i.block_key.clone(),
        }
    }
}

impl Slot {
    /// A record of the as-run log; skipped items did not air.
    pub fn from_asrun(r: &AsRunRecord) -> Option<Slot> {
        if r.status == AsRunStatus::Skipped || r.played_ms <= 0 {
            return None;
        }
        let origin = r.origin.unwrap_or(if r.media.is_empty() {
            Origin::Slate
        } else if r.rule.is_some() {
            Origin::Rule
        } else {
            Origin::Main
        });
        Some(Slot {
            start: r.started,
            duration_ms: r.played_ms,
            media: r.media.clone(),
            title: r.title.clone(),
            origin,
            category: r.category.clone(),
            block: r.block.clone(),
            block_title: r.block_title.clone(),
            block_key: r.block_key.clone(),
        })
    }
}

/// Aired items before `until` followed by planned items from `until` on,
/// in time order. Planned items that started before `until` are clipped.
pub fn merge(asrun: &[AsRunRecord], planned: &[RundownItem], until: WallTime) -> Vec<Slot> {
    let mut out: Vec<Slot> = asrun.iter().filter_map(Slot::from_asrun).filter(|s| s.start < until).collect();
    out.sort_by_key(|s| s.start);
    for i in planned {
        let mut s = Slot::from(i);
        if s.end() <= until {
            continue;
        }
        if s.start < until {
            s.duration_ms = crate::diff_ms(s.end(), until);
            s.start = until;
        }
        out.push(s);
    }
    out
}

/// Block mode for grids, item mode for sequential planning.
pub fn resolve_mode(mode: EpgMode, plan: &PlanMode) -> EpgMode {
    match mode {
        EpgMode::Auto if matches!(plan, PlanMode::Sequential { .. }) => EpgMode::Items,
        EpgMode::Auto => EpgMode::Blocks,
        m => m,
    }
}

/// Context used to fill descriptions.
pub struct Lookup<'a> {
    pub library: &'a Library,
    pub schedules: &'a ScheduleSet,
}

impl Lookup<'_> {
    fn block(&self, key: Option<&str>, id: Option<&str>) -> Option<&Block> {
        let id = id?;
        let date = key.and_then(|k| k.split_once(':')).and_then(|(d, _)| d.parse::<NaiveDate>().ok());
        if let Some(d) = date
            && let Some(inst) = self.schedules.instances(d, None).into_iter().find(|i| i.block.id == id)
        {
            return Some(inst.block);
        }
        self.schedules.schedules.iter().flat_map(|s| &s.templates).flat_map(|t| &t.blocks).find(|b| b.id == id)
    }

    fn media_meta(&self, media: &str, key: &str) -> Option<String> {
        self.library.get(media).and_then(|m| m.meta.get(key)).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    }
}

fn meta(b: Option<&Block>, key: &str) -> Option<String> {
    b.and_then(|b| b.meta.get(key)).map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn non_empty(s: &Option<String>) -> Option<String> {
    s.as_ref().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// Cut programmes out of `slots` (time ordered). Slates are not programmes.
pub fn programmes(slots: &[Slot], mode: EpgMode, look: &Lookup) -> Vec<Programme> {
    let slots: Vec<&Slot> = slots.iter().filter(|s| s.origin != Origin::Slate && s.duration_ms > 0).collect();
    match mode {
        EpgMode::Items => by_items(&slots, look),
        _ => by_blocks(&slots, look),
    }
}

fn by_blocks(slots: &[&Slot], look: &Lookup) -> Vec<Programme> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < slots.len() {
        let key = slots[i].block_key.clone();
        let mut j = i + 1;
        // items without a block (manual, unscheduled ads) are programmes of
        // their own when they are main content, else they join the current
        while j < slots.len() && slots[j].block_key == key && key.is_some() {
            j += 1;
        }
        let group = &slots[i..j];
        i = j;
        let mains: Vec<&&Slot> = group.iter().filter(|s| matches!(s.origin, Origin::Main | Origin::Manual)).collect();
        if key.is_none() && mains.is_empty() {
            // a stray insert: extend the previous programme
            if let Some(p) = out.last_mut() {
                let p: &mut Programme = p;
                p.stop = p.stop.max(group[group.len() - 1].end());
            }
            continue;
        }
        let first = group[0];
        let block = look.block(first.block_key.as_deref(), first.block.as_deref());
        let single = (mains.len() == 1).then(|| mains[0]);
        let title = non_empty(&first.block_title)
            .or_else(|| block.map(|b| b.title.trim().to_string()).filter(|t| !t.is_empty()))
            .or_else(|| mains.first().map(|m| m.title.clone()))
            .unwrap_or_else(|| first.title.clone());
        let sub_title = single.map(|m| m.title.clone()).filter(|t| *t != title && !t.is_empty());
        let desc = meta(block, "description").or_else(|| single.and_then(|m| look.media_meta(&m.media, "description")));
        let category = block
            .and_then(|b| b.category.clone())
            .or_else(|| meta(block, "genre"))
            .or_else(|| mains.first().and_then(|m| m.category.clone()));
        out.push(Programme {
            start: first.start,
            stop: group.iter().map(|s| s.end()).max().unwrap_or(first.start),
            title,
            sub_title,
            desc,
            category,
            block: first.block.clone(),
            media: single.map(|m| m.media.clone()),
        });
    }
    out
}

fn by_items(slots: &[&Slot], look: &Lookup) -> Vec<Programme> {
    let mut out: Vec<Programme> = Vec::new();
    for s in slots {
        if matches!(s.origin, Origin::Main | Origin::Manual) {
            if let Some(p) = out.last_mut() {
                p.stop = p.stop.min(s.start).max(p.start);
            }
            out.push(Programme {
                start: s.start,
                stop: s.end(),
                title: if s.title.is_empty() { s.media.clone() } else { s.title.clone() },
                sub_title: look.media_meta(&s.media, "episode").or_else(|| non_empty(&s.block_title).filter(|b| *b != s.title)),
                desc: look.media_meta(&s.media, "description"),
                category: s.category.clone().or_else(|| look.media_meta(&s.media, "genre")),
                block: s.block.clone(),
                media: Some(s.media.clone()),
            });
        } else if let Some(p) = out.last_mut() {
            p.stop = p.stop.max(s.end());
        }
    }
    out
}

/// Channel shown in the guide.
pub struct EpgChannel<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub lang: &'a str,
}

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            c if (c as u32) < 0x20 && !matches!(c, '\n' | '\r' | '\t') => {}
            c => o.push(c),
        }
    }
    o
}

/// `±HHMM` for an offset from UTC in seconds.
fn offset_str(secs: i32) -> String {
    let sign = if secs < 0 { '-' } else { '+' };
    let m = secs.abs() / 60;
    format!("{sign}{:02}{:02}", m / 60, m % 60)
}

/// XMLTV document. `offset` gives the UTC offset (seconds) of a wall time.
pub fn to_xmltv(ch: &EpgChannel, progs: &[Programme], offset: impl Fn(WallTime) -> i32) -> String {
    let lang = if ch.lang.trim().is_empty() { String::new() } else { format!(" lang=\"{}\"", esc(ch.lang.trim())) };
    let t = |w: WallTime| format!("{} {}", w.format("%Y%m%d%H%M%S"), offset_str(offset(w)));
    let mut x = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE tv SYSTEM \"xmltv.dtd\">\n");
    x.push_str("<tv generator-info-name=\"Liverix\">\n");
    x.push_str(&format!("  <channel id=\"{}\">\n    <display-name{lang}>{}</display-name>\n  </channel>\n", esc(ch.id), esc(ch.name)));
    for p in progs {
        x.push_str(&format!("  <programme start=\"{}\" stop=\"{}\" channel=\"{}\">\n", t(p.start), t(p.stop), esc(ch.id)));
        x.push_str(&format!("    <title{lang}>{}</title>\n", esc(&p.title)));
        if let Some(s) = &p.sub_title {
            x.push_str(&format!("    <sub-title{lang}>{}</sub-title>\n", esc(s)));
        }
        if let Some(d) = &p.desc {
            x.push_str(&format!("    <desc{lang}>{}</desc>\n", esc(d)));
        }
        if let Some(c) = &p.category {
            x.push_str(&format!("    <category{lang}>{}</category>\n", esc(c)));
        }
        x.push_str("  </programme>\n");
    }
    x.push_str("</tv>\n");
    x
}

/// JSON document: channel and programmes with RFC 3339 times.
pub fn to_json(ch: &EpgChannel, progs: &[Programme], offset: impl Fn(WallTime) -> i32) -> serde_json::Value {
    let t = |w: WallTime| {
        let o = offset(w);
        let off = offset_str(o);
        format!("{}{}:{}", w.format("%Y-%m-%dT%H:%M:%S"), &off[..3], &off[3..])
    };
    let list: Vec<serde_json::Value> = progs
        .iter()
        .map(|p| {
            let mut v = serde_json::to_value(p).unwrap_or_default();
            v["start"] = t(p.start).into();
            v["stop"] = t(p.stop).into();
            v
        })
        .collect();
    serde_json::json!({ "channel": { "id": ch.id, "name": ch.name }, "programmes": list })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::MediaItem;
    use crate::media::MediaKind;
    use crate::schedule::{Block, BlockSource, DayTemplate, Schedule, WeekMap};
    use chrono::NaiveTime;

    fn at(h: u32, m: u32) -> WallTime {
        NaiveDate::from_ymd_opt(2026, 10, 21).unwrap().and_hms_opt(h, m, 0).unwrap()
    }

    fn slot(h: u32, m: u32, mins: i64, title: &str, origin: Origin, block: Option<(&str, &str)>) -> Slot {
        Slot {
            start: at(h, m),
            duration_ms: mins * 60_000,
            media: title.to_lowercase(),
            title: title.into(),
            origin,
            category: None,
            block: block.map(|b| b.0.into()),
            block_title: block.map(|b| b.1.into()),
            block_key: block.map(|b| format!("2026-10-21:{}", b.0)),
        }
    }

    fn sched() -> ScheduleSet {
        let mut news = Block::new("news", Some(NaiveTime::from_hms_opt(10, 0, 0).unwrap()), BlockSource::Media { items: vec![] });
        news.title = "Новости".into();
        news.meta.insert("description".into(), "Главное за час".into());
        news.category = Some("news".into());
        let tpl = DayTemplate { id: "d".into(), name: String::new(), blocks: vec![news] };
        ScheduleSet {
            schedules: vec![Schedule {
                id: "s".into(),
                enabled: true,
                week: WeekMap { default: Some("d".into()), ..Default::default() },
                templates: vec![tpl],
                ..Default::default()
            }],
        }
    }

    fn lib() -> Library {
        let mut m = MediaItem::new("film", "film.mp4", MediaKind::Program, crate::Dur::mins(30));
        m.meta.insert("description".into(), "Кино про <море> & горы".into());
        Library::new(vec![m])
    }

    #[test]
    fn blocks_group_inserts_and_take_block_info() {
        let s = sched();
        let l = lib();
        let look = Lookup { library: &l, schedules: &s };
        let slots = vec![
            slot(10, 0, 20, "Выпуск 1", Origin::Main, Some(("news", "Новости"))),
            slot(10, 20, 2, "Реклама", Origin::Rule, Some(("news", "Новости"))),
            slot(10, 22, 1, "", Origin::Slate, None),
            slot(10, 23, 30, "Film", Origin::Main, Some(("movie", "Кино"))),
        ];
        let p = programmes(&slots, EpgMode::Blocks, &look);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].title, "Новости");
        assert_eq!(p[0].sub_title.as_deref(), Some("Выпуск 1"));
        assert_eq!(p[0].desc.as_deref(), Some("Главное за час"));
        assert_eq!(p[0].category.as_deref(), Some("news"));
        assert_eq!((p[0].start, p[0].stop), (at(10, 0), at(10, 22)));
        assert_eq!(p[1].title, "Кино");
        assert_eq!(p[1].desc.as_deref(), Some("Кино про <море> & горы"));
    }

    #[test]
    fn items_mode_attaches_inserts_to_previous_video() {
        let s = ScheduleSet::default();
        let l = lib();
        let look = Lookup { library: &l, schedules: &s };
        let slots = vec![
            slot(9, 58, 2, "Джингл", Origin::Rule, None),
            slot(10, 0, 30, "Film", Origin::Main, None),
            slot(10, 30, 3, "Реклама", Origin::Rule, None),
            slot(10, 33, 10, "Клип", Origin::Main, None),
        ];
        let p = programmes(&slots, EpgMode::Items, &look);
        assert_eq!(p.iter().map(|p| p.title.as_str()).collect::<Vec<_>>(), ["Film", "Клип"]);
        assert_eq!(p[0].stop, at(10, 33));
        assert_eq!(p[0].desc.as_deref(), Some("Кино про <море> & горы"));
    }

    #[test]
    fn merge_clips_planned_items_at_now() {
        let rec = AsRunRecord {
            channel: "c".into(),
            uid: "u".into(),
            media: "a".into(),
            title: "A".into(),
            kind: MediaKind::Program,
            category: None,
            block: Some("b".into()),
            rule: None,
            block_title: Some("Утро".into()),
            block_key: Some("2026-10-21:b".into()),
            origin: Some(Origin::Main),
            planned_start: at(9, 0),
            started: at(9, 0),
            ended: at(9, 30),
            planned_duration_ms: 1_800_000,
            seek_ms: None,
            played_ms: 1_800_000,
            status: AsRunStatus::Completed,
            note: String::new(),
        };
        let s = slot(9, 30, 30, "B", Origin::Main, Some(("b", "Утро")));
        let item = RundownItem {
            uid: "x".into(),
            media: s.media.clone(),
            title: s.title.clone(),
            kind: MediaKind::Program,
            origin: Origin::Main,
            category: None,
            block: s.block.clone(),
            block_title: s.block_title.clone(),
            block_key: s.block_key.clone(),
            playlist: None,
            rule: None,
            start: at(9, 30),
            duration_ms: 1_800_000,
            seek_ms: 0,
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
        let slots = merge(&[rec], &[item], at(9, 45));
        assert_eq!(slots.len(), 2);
        assert_eq!(slots[1].start, at(9, 45));
        let empty = ScheduleSet::default();
        let l = Library::default();
        let p = programmes(&slots, EpgMode::Blocks, &Lookup { library: &l, schedules: &empty });
        assert_eq!(p.len(), 1, "one block across the past/planned boundary");
        assert_eq!((p[0].start, p[0].stop), (at(9, 0), at(10, 0)));
    }

    #[test]
    fn xmltv_escapes_and_formats_times() {
        let p = vec![Programme {
            start: at(10, 0),
            stop: at(10, 30),
            title: "Tom & Jerry".into(),
            sub_title: None,
            desc: Some("<b>".into()),
            category: None,
            block: None,
            media: None,
        }];
        let ch = EpgChannel { id: "tv", name: "ТВ", lang: "ru" };
        let x = to_xmltv(&ch, &p, |_| 3 * 3600);
        assert!(x.contains("start=\"20261021100000 +0300\" stop=\"20261021103000 +0300\" channel=\"tv\""));
        assert!(x.contains("<title lang=\"ru\">Tom &amp; Jerry</title>"));
        assert!(x.contains("<desc lang=\"ru\">&lt;b&gt;</desc>"));
        let j = to_json(&ch, &p, |_| -(5 * 3600 + 1800));
        assert_eq!(j["programmes"][0]["start"], "2026-10-21T10:00:00-05:30");
    }
}
