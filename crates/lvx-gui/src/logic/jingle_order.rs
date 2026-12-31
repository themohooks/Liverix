//! "Порядок в эфире": which jingle rule airs after each of a few programmes
//! in a row, worked out by the planner itself.

use chrono::NaiveDate;
use lvx_core::Dur;
use lvx_core::history::MemHistory;
use lvx_core::media::{Library, MediaItem, MediaKind};
use lvx_core::planner::{self, PlanInput, PlanMode, PlanState};
use lvx_core::playlist::Playlist;
use lvx_core::rules::{InsertAction, RuleSet, Trigger};
use lvx_core::rundown::Origin;
use lvx_core::schedule::ScheduleSet;

pub const PROGRAMMES: usize = 6;
const ID: &str = "\u{0}example";

/// Index of the rule whose jingle airs after each programme (`None` — no
/// jingle). Empty when no rule fires between programmes at all.
///
/// The programmes are half an hour long, from noon on a Monday, without a
/// category; rules tied to the clock would cut them and are left out.
pub fn order(set: &RuleSet, media: &[MediaItem]) -> Vec<Option<usize>> {
    let mut rules = RuleSet::default();
    let mut index = Vec::new();
    for (i, r) in set.rules.iter().enumerate() {
        let timed = matches!(r.trigger, Trigger::AtTimes { .. } | Trigger::Hourly { .. });
        if r.enabled && !timed && matches!(r.action, InsertAction::Jingle { .. }) {
            let mut r = r.clone();
            // ids of a draft may repeat
            r.id = format!("{i}");
            rules.rules.push(r);
            index.push(i);
        }
    }
    if index.is_empty() {
        return vec![];
    }
    let used = |m: &&MediaItem| {
        m.kind == MediaKind::Jingle
            || rules.rules.iter().any(|r| matches!(&r.action, InsertAction::Jingle { items, .. } if items.contains(&m.id)))
    };
    let mut items: Vec<MediaItem> = media.iter().filter(used).cloned().collect();
    items.push(MediaItem::new(ID, "example.mp4", MediaKind::Program, Dur::mins(30)));
    let library = Library::new(items);
    let playlists = [Playlist::new(ID).with_media(&[ID])];
    let input = PlanInput {
        library: &library,
        playlists: &playlists,
        schedules: &ScheduleSet::default(),
        rules: &rules,
        history: &MemHistory::new(),
        mode: &PlanMode::Sequential { playlist: ID.into() },
        seed: 1,
        force_schedule: None,
    };
    let Some(from) = NaiveDate::from_ymd_opt(2026, 1, 5).and_then(|d| d.and_hms_opt(12, 0, 0)) else { return vec![] };
    let until = from + chrono::Duration::hours(PROGRAMMES as i64);
    let plan = planner::plan(&input, &PlanState::default(), from, until);
    let mut out: Vec<Option<usize>> = Vec::new();
    for it in &plan.items {
        if it.origin == Origin::Main {
            if out.len() == PROGRAMMES {
                break;
            }
            out.push(None);
        } else if let (Some(last), Some(r)) = (out.last_mut(), it.rule.as_ref().and_then(|r| r.parse::<usize>().ok())) {
            *last = Some(r);
        }
    }
    if out.iter().all(Option::is_none) { vec![] } else { out }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rules with a jingle of their own: `(id, trigger as JSON fields)`.
    fn set(rules: &[(&str, &str)]) -> RuleSet {
        let rules: Vec<String> = rules
            .iter()
            .map(|(id, trigger)| format!(r#"{{"id":"{id}","trigger":{{{trigger}}},"action":{{"type":"jingle","items":["{id}"]}}}}"#))
            .collect();
        serde_json::from_str(&format!(r#"{{"rules":[{}]}}"#, rules.join(","))).unwrap()
    }

    fn media(ids: &[&str]) -> Vec<MediaItem> {
        ids.iter().map(|id| MediaItem::new(*id, format!("{id}.mp4"), MediaKind::Jingle, Dur::secs(5))).collect()
    }

    const EACH: &str = r#""type":"every_n_items","n":1"#;

    #[test]
    fn shows_the_turns_of_the_rules() {
        let mut s = set(&[("ess", EACH), ("tnt", EACH), ("own", r#""type":"every_n_items","n":3"#)]);
        let m = media(&["ess", "tnt", "own"]);
        assert_eq!(order(&s, &m), [0, 1, 2, 0, 1, 2].map(Some));
        s.rules[1].enabled = false;
        assert_eq!(order(&s, &m), [0, 0, 2, 0, 0, 2].map(Some));
    }

    /// Every second programme, every second, every one.
    #[test]
    fn a_rule_joins_the_queue_with_the_same_priority() {
        let two = r#""type":"every_n_items","n":2"#;
        let mut s = set(&[("emk", two), ("ess", two), ("tnt", EACH)]);
        let m = media(&["emk", "ess", "tnt"]);
        assert_eq!(order(&s, &m), [2, 0, 2, 1, 2, 0].map(Some));
        (s.rules[1].priority, s.rules[2].priority) = (1, 1);
        assert_eq!(order(&s, &m), [2, 1, 2, 1, 2, 1].map(Some));
    }

    #[test]
    fn leaves_places_without_a_jingle_empty() {
        let s = set(&[("a", r#""type":"every_n_items","n":2"#)]);
        assert_eq!(order(&s, &media(&["a"])), [None, Some(0), None, Some(0), None, Some(0)]);
    }

    #[test]
    fn nothing_to_show_without_jingles_between_programmes() {
        let m = media(&["a"]);
        assert!(order(&RuleSet::default(), &m).is_empty());
        assert!(order(&set(&[("a", r#""type":"block_end""#)]), &m).is_empty());
        assert!(order(&set(&[("a", r#""type":"hourly","minute":0"#)]), &m).is_empty());
        assert!(order(&set(&[("gone", EACH)]), &m).is_empty());
    }
}
