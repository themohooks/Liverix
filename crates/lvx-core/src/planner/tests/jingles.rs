//! One jingle per junction: rules take turns.

use super::super::{PlanRequest, plan_req};
use super::*;
use crate::rules::{AdBreak, TimeConflict};

/// Endless 10-minute programmes a, b and 10-second jingles j1, j2, j3.
fn fx() -> Fx {
    let mut fx = Fx::new();
    fx.add(vec![prog("a", 10), prog("b", 10)]).playlist("main", &["a", "b"]);
    fx.add(["j1", "j2", "j3"].map(|j| media(j, MediaKind::Jingle, 10)).to_vec());
    fx.mode = PlanMode::Sequential { playlist: "main".into() };
    fx
}

fn every(id: &str, n: usize, item: &str) -> InsertionRule {
    jingle_rule(id, Trigger::EveryNItems { n: n as _ }, &[item])
}

/// Jingles after each programme, "-" where there is none.
fn order(r: &Rundown) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for i in &r.items {
        match i.origin {
            Origin::Main => out.push(String::new()),
            _ if i.media.starts_with('j') => {
                if out.is_empty() {
                    out.push(String::new());
                }
                out.last_mut().unwrap().push_str(&i.media)
            }
            _ => {}
        }
    }
    out.into_iter().map(|s| if s.is_empty() { "-".into() } else { s }).collect()
}

/// Two follow blocks of one programme each, over and over.
fn follow_blocks() -> Fx {
    let mut fx = fx();
    fx.mode = PlanMode::Grid;
    fx.blocks.push(fixed("start", 6, 0, BlockSource::Media { items: vec!["a".into()] }));
    for i in 0..6 {
        fx.blocks.push(Block::new(&format!("b{i}"), None, BlockSource::Media { items: vec!["b".into()] }));
    }
    fx
}

#[test]
fn equal_rules_alternate() {
    let mut fx = fx();
    fx.rules.rules.extend([every("r1", 1, "j1"), every("r2", 1, "j2")]);
    let r = fx.plan(at(10, 0), at(10, 45));
    assert_eq!(&ids(&r)[..8], ["a", "j1", "b", "j2", "a", "j1", "b", "j2"]);
    assert_contiguous(&r);
}

#[test]
fn a_rare_rule_goes_ahead_when_due() {
    let mut fx = fx();
    fx.rules.rules.extend([every("ess", 1, "j1"), every("tnt", 1, "j2"), every("own", 3, "j3")]);
    assert_eq!(&order(&fx.plan(at(10, 0), at(11, 5)))[..6], ["j1", "j2", "j3", "j1", "j2", "j3"]);
}

#[test]
fn priority_outranks_the_queue() {
    let mut fx = fx();
    let mut hi = every("hi", 2, "j2");
    hi.priority = 5;
    fx.rules.rules.extend([every("lo", 1, "j1"), hi]);
    assert_eq!(&order(&fx.plan(at(10, 0), at(10, 45)))[..4], ["j1", "j2", "j1", "j2"]);
    fx.rules.rules[1].trigger = Trigger::EveryNItems { n: 1 };
    assert_eq!(&order(&fx.plan(at(10, 0), at(10, 45)))[..4], ["j2", "j2", "j2", "j2"]);
}

#[test]
fn equal_priority_group_alternates() {
    let mut fx = fx();
    fx.rules.rules.extend([every("r1", 1, "j1"), every("r2", 1, "j2")]);
    for r in &mut fx.rules.rules {
        r.group = Some("g".into());
    }
    assert_eq!(&order(&fx.plan(at(10, 0), at(10, 45)))[..4], ["j1", "j2", "j1", "j2"]);
}

#[test]
fn turn_passes_when_the_rule_places_nothing() {
    let mut fx = fx();
    let mut never = every("never", 1, "j1");
    never.probability = 0.0;
    never.priority = 9;
    let mut empty = every("empty", 1, "gone");
    empty.priority = 8;
    fx.rules.rules.extend([never, empty, every("r", 1, "j3")]);
    assert_eq!(&order(&fx.plan(at(10, 0), at(10, 35)))[..3], ["j3", "j3", "j3"]);
}

#[test]
fn different_triggers_share_a_junction_and_take_turns() {
    let mut fx = follow_blocks();
    fx.rules.rules.extend([
        jingle_rule("end", Trigger::BlockEnd, &["j1"]),
        jingle_rule("between", Trigger::BetweenBlocks, &["j2"]),
        jingle_rule("start", Trigger::BlockStart, &["j3"]),
    ]);
    let r = fx.plan(at(6, 0), at(7, 5));
    let o = order(&r);
    assert!(o[..6].iter().all(|j| j.len() == 2), "one jingle each: {o:?}");
    assert!(o[..6].windows(2).all(|w| w[0] != w[1]), "{o:?}");
    for j in ["j1", "j2", "j3"] {
        assert!(o[..6].iter().any(|x| x == j), "{j} airs: {o:?}");
    }
    assert_contiguous(&r);
}

#[test]
fn a_higher_priority_of_a_later_trigger_wins() {
    let mut fx = follow_blocks();
    let mut start = jingle_rule("start", Trigger::BlockStart, &["j3"]);
    start.priority = 5;
    fx.rules.rules.extend([jingle_rule("end", Trigger::BlockEnd, &["j1"]), start]);
    let r = fx.plan(at(6, 0), at(6, 40));
    assert_eq!(&ids(&r)[..6], ["j3", "a", "j3", "b", "j3", "b"]);
    assert_contiguous(&r);
}

#[test]
fn a_fixed_start_keeps_its_time() {
    let mut fx = fx();
    fx.mode = PlanMode::Grid;
    fx.blocks.push(fixed("x", 6, 0, BlockSource::Media { items: vec!["a".into()] }));
    fx.blocks.push(fixed("y", 6, 10, BlockSource::Media { items: vec!["b".into()] }));
    let mut end = jingle_rule("end", Trigger::BlockEnd, &["j1"]);
    end.optional = false;
    let mut start = jingle_rule("start", Trigger::BlockStart, &["j3"]);
    start.priority = 5;
    fx.rules.rules.extend([end, start]);
    let r = fx.plan(at(6, 0), at(6, 20));
    assert_contiguous(&r);
    assert!(!order(&r).iter().any(|j| j == "j1j3"), "{:?}", ids(&r));
}

#[test]
fn ads_scenes_and_own_bookends_are_not_touched() {
    let mut fx = fx();
    fx.add(vec![media("ad", MediaKind::Ad, 20)]);
    let brk: AdBreak = serde_json::from_str(r#"{"id":"br","intro":"j3","items":["ad"]}"#).unwrap();
    fx.rules.ad_breaks.push(brk);
    fx.rules.ads.min_interval = None;
    fx.rules.ads.max_per_day = None;
    fx.rules.rules.push(rule("ads", Trigger::EveryNItems { n: 1 }, InsertAction::AdBreak { ad_break: "br".into() }));
    fx.rules.rules.extend([every("r1", 1, "j1"), every("r2", 1, "j2")]);
    // the break's own bumper is not a jingle of the junction
    let r = fx.plan(at(10, 0), at(10, 25));
    assert_eq!(&ids(&r)[..10], ["a", "j3", "ad", "j1", "b", "j3", "ad", "j2", "a", "j3"]);
}

#[test]
fn a_timed_jingle_that_cuts_always_airs() {
    let mut fx = fx();
    let mut news = jingle_rule("news", Trigger::Hourly { minute: 5, second: 0 }, &["j3"]);
    news.time_conflict = TimeConflict::Truncate;
    let mut twin = news.clone();
    twin.id = "twin".into();
    fx.rules.rules.extend([every("r1", 1, "j1"), news, twin]);
    let r = fx.plan(at(10, 0), at(10, 25));
    assert_eq!(&ids(&r)[..4], ["a", "j3", "b", "j1"], "one at that second, nothing after it");
    assert_eq!(r.items[1].start, at(10, 5));
}

#[test]
fn a_replan_during_the_jingle_adds_no_second_one() {
    let mut fx = fx();
    fx.rules.rules.extend([every("r1", 1, "j1"), every("r2", 1, "j2")]);
    let r = fx.plan(at(10, 0), at(10, 25));
    fx.state.commit(&r.items[0]);
    fx.state.commit(&r.items[1]);
    // the queue survives a restart
    fx.state = serde_json::from_str(&serde_json::to_string(&fx.state).unwrap()).unwrap();
    let sched = fx.schedules();
    let input = PlanInput {
        library: &fx.lib,
        playlists: &fx.playlists,
        schedules: &sched,
        rules: &fx.rules,
        history: &fx.history,
        mode: &fx.mode,
        seed: 7,
        force_schedule: None,
    };
    let mut req = PlanRequest::new(r.items[1].end(), at(10, 45));
    req.current_block = Some("sequential:main".into());
    req.block_items_done = 1;
    req.block_opened = true;
    let again = plan_req(&input, &fx.state, &req);
    assert_eq!(&ids(&again)[..4], ["b", "j2", "a", "j1"]);
}

#[test]
fn an_undone_item_gives_the_turn_back() {
    let mut fx = fx();
    fx.mode = PlanMode::Grid;
    fx.add(vec![prog("long", 60).with_category("films"), prog("c", 10)]).playlist("p", &["a", "long"]);
    fx.blocks.push(fixed("x", 6, 0, pl_src("p")));
    fx.blocks.push(fixed("y", 6, 30, BlockSource::Media { items: vec!["c".into()] }));
    let mut before = jingle_rule("before", Trigger::BeforeCategory { category: "films".into() }, &["j2"]);
    before.priority = 5;
    fx.rules.rules.extend([every("r1", 1, "j1"), before]);
    let r = fx.plan(at(6, 0), at(6, 35));
    assert_eq!(&ids(&r)[..2], ["a", "j1"], "'long' does not fit: its jingle does not replace the one before");
    assert_contiguous(&r);
}
