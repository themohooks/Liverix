//! Cross-reference checks between library, playlists, schedules, rules and
//! graphics.

use std::collections::HashSet;

use super::Report;
use crate::graphics::ElementKind;
use crate::media::MediaKind;
use crate::project::ChannelData;
use crate::rules::{InsertAction, Trigger};
use crate::schedule::BlockSource;

pub(super) fn check(ch: &ChannelData, r: &mut Report) {
    library(ch, r);
    playlists(ch, r);
    schedules(ch, r);
    rules(ch, r);
    graphics(ch, r);
    automation(ch, r);
    videos(ch, r);
}

fn videos(ch: &ChannelData, r: &mut Report) {
    for v in &ch.videos {
        let loc = format!("videos/{}", v.id);
        if ch.playlist(&v.playlist).is_none() {
            r.warn(&loc, format!("unknown playlist '{}'", v.playlist));
        }
        if let Some(b) = v.block.as_deref().filter(|b| ch.schedules.find_block(b).is_none()) {
            r.warn(&loc, format!("unknown block '{b}'"));
        }
        if let Err(e) = v.check() {
            r.error(&loc, e.to_string());
        }
        if ch.videos.iter().filter(|o| o.id == v.id).count() > 1 {
            r.error(&loc, "duplicate video id");
        }
        graphics_doc(&v.graphics, &format!("{loc}/graphics"), r);
    }
}

/// Unknown media, elements, ad breaks or macros make an action fail when it
/// runs: warnings (the action is skipped, the chain goes on).
fn automation(ch: &ChannelData, r: &mut Report) {
    use crate::automation::Action;
    let a = &ch.automation;
    let element = |id: &str| ch.graphics.elements.iter().any(|e| e.id == id);
    let mut check = |loc: &str, act: &Action| {
        let problem = match act {
            Action::PlayNow { media } | Action::Queue { media } if !ch.library.contains(media) => Some(format!("unknown media '{media}'")),
            Action::AdBreak { ad_break, .. } if ch.rules.ad_break(ad_break).is_none() => Some(format!("unknown ad break '{ad_break}'")),
            Action::ShowGraphic { element: e }
            | Action::HideGraphic { element: e }
            | Action::AutoGraphic { element: e }
            | Action::SetImage { element: e, .. }
                if !element(e) =>
            {
                Some(format!("unknown graphics element '{e}'"))
            }
            Action::SwitchSchedule { schedule: Some(s) } if ch.schedules.get(s).is_none() => Some(format!("unknown schedule '{s}'")),
            Action::RunMacro { id } if a.macro_(id).is_none() => Some(format!("unknown macro '{id}'")),
            _ => None,
        };
        if let Some(p) = problem {
            r.warn(format!("automation/{loc}"), p);
        }
    };
    for (loc, act) in a.references() {
        check(&loc, act);
    }
    for m in &ch.library.items {
        for c in &m.cues {
            for act in &c.actions {
                check(&format!("cues/{}", m.id), act);
            }
            if let Some(b) = &c.ad_break {
                check(&format!("cues/{}", m.id), &Action::AdBreak { ad_break: b.clone(), now: true });
            }
        }
    }
    let mut ids = HashSet::new();
    for m in &a.macros {
        if !ids.insert(m.id.as_str()) {
            r.error("automation", format!("duplicate macro id '{}'", m.id));
        }
    }
    for p in &a.premieres {
        if !p.media.is_empty() && !ch.library.contains(&p.media) {
            r.warn(format!("automation/premiere/{}", p.id), format!("unknown media '{}'", p.media));
        }
        if !p.countdown_element.is_empty() && !element(&p.countdown_element) {
            r.warn(format!("automation/premiere/{}", p.id), format!("unknown graphics element '{}'", p.countdown_element));
        }
    }
}

fn library(ch: &ChannelData, r: &mut Report) {
    let mut seen = HashSet::new();
    for m in &ch.library.items {
        if !seen.insert(m.id.as_str()) {
            r.error("library", format!("duplicate media id '{}'", m.id));
        }
        if m.duration.ms() <= 0 && !matches!(m.kind, MediaKind::Image | MediaKind::Stream) {
            r.warn("library", format!("media '{}' has no duration (not probed?)", m.id));
        }
        if m.play_duration() <= 0 && m.duration.ms() > 0 {
            r.error("library", format!("media '{}' in/out points leave nothing to play", m.id));
        }
    }
}

fn playlists(ch: &ChannelData, r: &mut Report) {
    for p in &ch.playlists {
        let loc = format!("playlists/{}", p.id);
        if p.entries.is_empty() {
            r.warn(&loc, "playlist is empty");
        }
        for e in &p.entries {
            if !ch.library.contains(&e.media) {
                r.error(&loc, format!("unknown media '{}'", e.media));
            }
        }
    }
}

fn schedules(ch: &ChannelData, r: &mut Report) {
    let mut ids = HashSet::new();
    for s in &ch.schedules.schedules {
        if !ids.insert(s.id.as_str()) {
            r.error("schedule", format!("duplicate schedule id '{}'", s.id));
        }
        let wk = &s.week;
        for t in [&wk.mon, &wk.tue, &wk.wed, &wk.thu, &wk.fri, &wk.sat, &wk.sun, &wk.default].into_iter().flatten() {
            if s.template(t).is_none() {
                r.error(format!("schedule/{}", s.id), format!("week map references unknown template '{t}'"));
            }
        }
        for ex in &s.exceptions {
            if let Some(t) = &ex.template
                && s.template(t).is_none()
            {
                r.error(format!("schedule/{}", s.id), format!("exception {} references unknown template '{t}'", ex.date));
            }
        }
        for t in &s.templates {
            let loc = format!("schedule/{}/{}", s.id, t.id);
            let mut last = None;
            for b in &t.blocks {
                if let Some(st) = b.start {
                    if last.is_some_and(|l| st <= l) {
                        r.error(&loc, format!("block '{}' at {st} overlaps / is out of order", b.id));
                    }
                    last = Some(st);
                }
                block_source(ch, &loc, &b.id, &b.source, r);
                for bm in [&b.intro, &b.outro].into_iter().flatten() {
                    if !ch.library.contains(bm) {
                        r.error(&loc, format!("block '{}' intro/outro '{bm}' not in library", b.id));
                    }
                }
            }
            if t.blocks.first().is_some_and(|b| b.start.is_none()) {
                r.warn(&loc, "first block has no fixed start; it follows the previous day");
            }
        }
    }
    if ch.schedules.schedules.is_empty() && matches!(ch.config.planning.mode, crate::planner::PlanMode::Grid) {
        r.warn("schedule", "grid mode without schedules — only the slate will air");
    }
}

fn block_source(ch: &ChannelData, loc: &str, block: &str, src: &BlockSource, r: &mut Report) {
    match src {
        BlockSource::Playlist { playlist, .. } if ch.playlist(playlist).is_none() => {
            r.error(loc, format!("block '{block}' uses unknown playlist '{playlist}'"))
        }
        BlockSource::Media { items } => {
            for i in items.iter().filter(|i| !ch.library.contains(i)) {
                r.error(loc, format!("block '{block}' uses unknown media '{i}'"));
            }
        }
        BlockSource::Category { category, kind } => {
            if ch.library.by_kind_category(Some(kind.unwrap_or(MediaKind::Program)), Some(category)).next().is_none() {
                r.warn(loc, format!("block '{block}': no media in category '{category}'"));
            }
        }
        BlockSource::Scene { scene, .. } if ch.library.get(scene).is_none_or(|m| !m.is_scene()) => {
            r.error(loc, format!("block '{block}' uses unknown scene '{scene}'"))
        }
        BlockSource::AdBreak { ad_break } if ch.rules.ad_break(ad_break).is_none() => {
            r.error(loc, format!("block '{block}' uses unknown ad break '{ad_break}'"))
        }
        _ => {}
    }
}

fn rules(ch: &ChannelData, r: &mut Report) {
    for rule in &ch.rules.rules {
        let loc = format!("rules/{}", rule.id);
        if !(0.0..=1.0).contains(&rule.probability) {
            r.error(&loc, "probability must be between 0 and 1");
        }
        match &rule.action {
            InsertAction::AdBreak { ad_break } if ch.rules.ad_break(ad_break).is_none() => {
                r.error(&loc, format!("unknown ad break '{ad_break}'"))
            }
            InsertAction::Jingle { items, .. } | InsertAction::Media { items } => {
                for i in items.iter().filter(|i| !ch.library.contains(i)) {
                    r.error(&loc, format!("unknown media '{i}'"));
                }
            }
            InsertAction::Scene { items, duration, until, .. } => {
                if let Some(crate::rules::SceneEnd::AtTimes { times }) = until
                    && times.is_empty()
                {
                    r.error(&loc, "scene end: no times given");
                }
                for i in items {
                    match ch.library.get(i) {
                        None => r.error(&loc, format!("unknown media '{i}'")),
                        Some(m) if !m.is_scene() => r.error(&loc, format!("'{i}' is not a scene")),
                        _ => {}
                    }
                }
                if duration.is_some_and(|d| d.ms() <= 0) {
                    r.error(&loc, "scene duration must be positive");
                }
            }
            _ => {}
        }
        match &rule.trigger {
            Trigger::AfterMedia { items } => {
                for i in items.iter().filter(|i| !ch.library.contains(i)) {
                    r.warn(&loc, format!("trigger: unknown media '{i}'"));
                }
            }
            Trigger::AfterPlaylist { playlist } if !ch.playlists.iter().any(|p| &p.id == playlist) => {
                r.warn(&loc, format!("trigger: unknown playlist '{playlist}'"))
            }
            Trigger::AtTimes { times } if times.is_empty() => r.warn(&loc, "trigger: no times"),
            Trigger::Hourly { minute, second } if *minute > 59 || *second > 59 => {
                r.error(&loc, "hourly trigger: minute and second must be 0..59")
            }
            _ => {}
        }
    }
    for i in &ch.rules.filler.scenes {
        match ch.library.get(i) {
            None => r.error("rules/filler", format!("unknown media '{i}'")),
            Some(m) if !m.is_scene() => r.error("rules/filler", format!("'{i}' is not a scene")),
            _ => {}
        }
    }
    for b in &ch.rules.ad_breaks {
        for i in b.items.iter().filter(|i| !ch.library.contains(i)) {
            r.error(format!("ad_breaks/{}", b.id), format!("unknown media '{i}'"));
        }
    }
}

fn graphics(ch: &ChannelData, r: &mut Report) {
    graphics_doc(&ch.graphics, "graphics", r);
    for m in ch.library.items.iter() {
        if let Some(s) = &m.scene {
            graphics_doc(&s.graphics, &format!("library/{}/graphics", m.id), r);
        }
    }
}

/// References inside one graphics document (the channel's, a scene's or a
/// video's).
fn graphics_doc(g: &crate::graphics::GraphicsConfig, loc: &str, r: &mut Report) {
    for rule in &g.rules {
        if g.element(&rule.element).is_none() {
            r.error(format!("{loc}/rules/{}", rule.id), format!("unknown element '{}'", rule.element));
        }
    }
    for e in &g.elements {
        if let ElementKind::Clock { format, .. } = &e.kind
            && !valid_time_format(format)
        {
            r.warn(format!("{loc}/{}", e.id), format!("invalid clock format '{format}'"));
        }
        if let ElementKind::Clock { tz: Some(tz), .. } = &e.kind
            && !crate::graphics::valid_zone(tz)
        {
            r.warn(format!("{loc}/{}", e.id), format!("unknown time zone '{tz}', local time is shown"));
        }
        if let ElementKind::Group { children } = &e.kind {
            for c in children.iter().filter(|c| g.element(c).is_none()) {
                r.error(format!("{loc}/{}", e.id), format!("unknown child element '{c}'"));
            }
        }
    }
}

/// `strftime` pattern chrono can format (`%Q` or a trailing `%` cannot).
fn valid_time_format(f: &str) -> bool {
    use chrono::format::{Item, StrftimeItems};
    !StrftimeItems::new(f).any(|i| matches!(i, Item::Error))
}
