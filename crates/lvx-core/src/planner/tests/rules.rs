use super::*;

fn with_jingles() -> Fx {
    let mut fx = Fx::new();
    fx.add(vec![prog("a", 10), prog("b", 10), media("j1", MediaKind::Jingle, 10), media("j2", MediaKind::Jingle, 10)])
        .playlist("main", &["a", "b"]);
    fx.mode = PlanMode::Sequential { playlist: "main".into() };
    fx
}

#[test]
fn every_n_items_with_sequential_rotation() {
    let mut fx = with_jingles();
    fx.rules.rules.push(jingle_rule("j", Trigger::EveryNItems { n: 2 }, &["j1", "j2"]));
    let r = fx.plan(at(10, 0), at(10, 41));
    assert_eq!(ids(&r), ["a", "b", "j1", "a", "b", "j2", "a"]);
    assert_contiguous(&r);
}

#[test]
fn random_selection_never_repeats() {
    let mut fx = with_jingles();
    let mut r0 = jingle_rule("j", Trigger::EveryNItems { n: 1 }, &["j1", "j2"]);
    r0.select = SelectMode::Random;
    fx.rules.rules.push(r0);
    let r = fx.plan(at(10, 0), at(14, 0));
    let js: Vec<_> = ids(&r).into_iter().filter(|i| i.starts_with('j')).collect();
    assert!(js.len() > 10);
    assert!(js.windows(2).all(|w| w[0] != w[1]), "{js:?}");
}

#[test]
fn probability_zero_never_fires() {
    let mut fx = with_jingles();
    let mut r0 = jingle_rule("j", Trigger::EveryNItems { n: 1 }, &["j1"]);
    r0.probability = 0.0;
    fx.rules.rules.push(r0);
    assert!(!ids(&fx.plan(at(10, 0), at(12, 0))).contains(&"j1"));
}

#[test]
fn category_triggers_and_conditions() {
    let mut fx = Fx::new();
    fx.add(vec![
        prog("n1", 10).with_category("news"),
        prog("f1", 10).with_category("films"),
        media("before", MediaKind::Jingle, 5),
        media("after", MediaKind::Jingle, 5),
    ])
    .playlist("main", &["n1", "f1"]);
    fx.mode = PlanMode::Sequential { playlist: "main".into() };
    fx.rules.rules.push(jingle_rule("b", Trigger::BeforeCategory { category: "films".into() }, &["before"]));
    fx.rules.rules.push(jingle_rule("a", Trigger::AfterCategory { category: "news".into() }, &["after"]));
    let r = fx.plan(at(10, 0), at(10, 35));
    // one jingle at the junction, the rules take turns
    assert_eq!(&ids(&r)[..6], ["n1", "after", "f1", "n1", "before", "f1"]);
}

#[test]
fn group_keeps_only_highest_priority() {
    let mut fx = with_jingles();
    let mut lo = jingle_rule("lo", Trigger::EveryNItems { n: 1 }, &["j1"]);
    lo.group = Some("g".into());
    let mut hi = jingle_rule("hi", Trigger::EveryNItems { n: 1 }, &["j2"]);
    hi.group = Some("g".into());
    hi.priority = 10;
    fx.rules.rules.extend([lo, hi]);
    let r = fx.plan(at(10, 0), at(10, 30));
    assert!(!ids(&r).contains(&"j1"));
    assert!(ids(&r).contains(&"j2"));
}

#[test]
fn hour_window_condition() {
    let mut fx = with_jingles();
    let mut r0 = jingle_rule("j", Trigger::EveryNItems { n: 1 }, &["j1"]);
    r0.conditions.from = Some(tm(11, 0));
    fx.rules.rules.push(r0);
    let r = fx.plan(at(10, 0), at(11, 30));
    let first_j = r.items.iter().find(|i| i.media == "j1").unwrap();
    assert!(first_j.start >= at(11, 0));
}

#[test]
fn every_minutes_trigger() {
    let mut fx = with_jingles();
    fx.rules.rules.push(jingle_rule("j", Trigger::EveryMinutes { minutes: 30.0 }, &["j1"]));
    let r = fx.plan(at(10, 0), at(11, 0));
    let js: Vec<_> = r.items.iter().filter(|i| i.media == "j1").collect();
    assert_eq!(js.len(), 2, "{:?}", ids(&r));
    assert!(js[0].start >= at(10, 30));
    assert!((js[1].start - js[0].start).num_minutes() >= 30);
}

#[test]
fn block_bookends_and_start_rule() {
    let mut fx = Fx::new();
    fx.add(vec![
        prog("a", 10),
        media("intro", MediaKind::Jingle, 5),
        media("outro", MediaKind::Jingle, 5),
        media("id", MediaKind::Jingle, 3),
    ])
    .playlist("m", &["a"]);
    let mut b = fixed("m", 6, 0, pl_src("m"));
    b.intro = Some("intro".into());
    b.outro = Some("outro".into());
    b.max_items = Some(1);
    fx.blocks.push(b);
    fx.rules.rules.push(jingle_rule("ident", Trigger::BlockStart, &["id"]));
    let r = fx.plan(at(6, 0), at(6, 10));
    // the intro is the jingle of this junction
    assert_eq!(&ids(&r)[..3], ["intro", "a", "outro"]);
}

#[test]
fn not_due_interval_rule_does_not_block_its_group() {
    let mut fx = with_jingles();
    let mut every = jingle_rule("every", Trigger::EveryMinutes { minutes: 60.0 }, &["j2"]);
    every.group = Some("g".into());
    every.priority = 10;
    let mut nth = jingle_rule("nth", Trigger::EveryNItems { n: 1 }, &["j1"]);
    nth.group = Some("g".into());
    fx.rules.rules.extend([every, nth]);
    let r = fx.plan(at(10, 0), at(10, 30));
    assert!(ids(&r).contains(&"j1"), "{:?}", ids(&r));
}

// ------------------------------------------------------------ scenes

fn scene(id: &str, secs: i64) -> MediaItem {
    MediaItem::scene(id, MediaKind::Filler, crate::Dur::secs(secs), crate::media::Scene::default())
}

fn scene_rule(id: &str, trigger: Trigger, items: &[&str], secs: Option<i64>) -> InsertionRule {
    rule(
        id,
        trigger,
        InsertAction::Scene {
            items: items.iter().map(|s| s.to_string()).collect(),
            duration: secs.map(crate::Dur::secs),
            until: None,
            max: None,
        },
    )
}

#[test]
fn scene_after_media_with_own_length() {
    let mut fx = with_jingles();
    fx.add(vec![scene("clock", 30)]);
    fx.rules.rules.push(scene_rule("s", Trigger::AfterMedia { items: vec!["b".into()] }, &["clock"], Some(90)));
    let r = fx.plan(at(10, 0), at(10, 45));
    assert_eq!(&ids(&r)[..5], ["a", "b", "clock", "a", "b"]);
    let s = r.items.iter().find(|i| i.media == "clock").unwrap();
    assert_eq!(s.duration_ms, 90_000, "rule length wins over the scene's");
    assert_eq!(s.rule.as_deref(), Some("s"));
    assert_contiguous(&r);
}

#[test]
fn scene_rule_without_items_takes_any_scene_and_skips_files() {
    let mut fx = with_jingles();
    fx.add(vec![scene("only", 20)]);
    fx.rules.rules.push(scene_rule("s", Trigger::EveryNItems { n: 1 }, &[], None));
    let r = fx.plan(at(10, 0), at(10, 25));
    assert_eq!(&ids(&r)[..4], ["a", "only", "b", "only"]);
    assert_eq!(r.items[1].duration_ms, 20_000);
}

#[test]
fn scene_after_playlist_pass() {
    let mut fx = with_jingles();
    fx.add(vec![scene("break", 60)]);
    fx.rules.rules.push(scene_rule("s", Trigger::AfterPlaylist { playlist: "main".into() }, &["break"], None));
    let r = fx.plan(at(10, 0), at(10, 50));
    assert_eq!(&ids(&r)[..6], ["a", "b", "break", "a", "b", "break"]);
}

#[test]
fn scene_at_daily_times() {
    let mut fx = with_jingles();
    fx.add(vec![scene("hour", 60)]);
    fx.rules.rules.push(scene_rule("s", Trigger::AtTimes { times: vec![tm(10, 15), tm(10, 45)] }, &["hour"], None));
    let r = fx.plan(at(10, 0), at(11, 10));
    let starts: Vec<_> = r.items.iter().filter(|i| i.media == "hour").map(|i| i.start).collect();
    // after the first item ending at or after each time
    assert_eq!(starts, [at(10, 20), at(10, 51)], "{:?}", ids(&r));
}

#[test]
fn hourly_scene_interrupts_at_exact_second_and_continues_playlist() {
    let mut fx = with_jingles();
    fx.add(vec![scene("hour", 10)]);
    let mut rule = scene_rule("hourly", Trigger::Hourly { minute: 59, second: 0 }, &["hour"], None);
    rule.time_conflict = crate::rules::TimeConflict::Truncate;
    fx.rules.rules.push(rule);
    let r = fx.plan(at(10, 50), at(12, 5));
    let insertion = r.items.iter().position(|i| i.media == "hour").unwrap();
    assert_eq!(r.items[insertion].start, at(10, 59));
    assert_eq!(r.items[insertion - 1].duration_ms, 9 * 60_000);
    assert!(r.items[insertion - 1].truncated);
    assert_eq!(r.items[insertion + 1].media, "b");
    assert!(r.items.iter().any(|i| i.media == "hour" && i.start == at(11, 59)));
    assert_contiguous(&r);
}

#[test]
fn hourly_scene_can_wait_for_the_clip_to_finish() {
    let mut fx = with_jingles();
    fx.add(vec![scene("hour", 10)]);
    fx.rules.rules.push(scene_rule("hourly", Trigger::Hourly { minute: 59, second: 0 }, &["hour"], None));
    let r = fx.plan(at(10, 50), at(11, 5));
    let insertion = r.items.iter().position(|i| i.media == "hour").unwrap();
    assert_eq!(r.items[insertion].start, at(11, 0));
    assert!(!r.items[insertion - 1].truncated);
    assert_contiguous(&r);
}

#[test]
fn hourly_cut_makes_a_long_clip_fit_before_the_next_fixed_block() {
    let mut fx = Fx::new();
    fx.add(vec![prog("long", 20), prog("news", 10), scene("hour", 60)]).playlist("long", &["long"]).playlist("news", &["news"]);
    fx.blocks.push(fixed("long", 10, 50, pl_src("long")));
    fx.blocks.push(fixed("news", 11, 0, pl_src("news")));
    let mut rule = scene_rule("hourly", Trigger::Hourly { minute: 59, second: 0 }, &["hour"], None);
    rule.time_conflict = crate::rules::TimeConflict::Truncate;
    fx.rules.rules.push(rule);
    let r = fx.plan(at(10, 50), at(11, 10));
    assert_eq!(r.items[0].media, "long");
    assert_eq!(r.items[0].duration_ms, 9 * 60_000);
    assert_eq!(r.items[1].media, "hour");
    assert_eq!(r.items[1].start, at(10, 59));
    assert_eq!(first_of_block(&r, "news").start, at(11, 0));
    assert_contiguous(&r);
}

#[test]
fn empty_or_improbable_timed_insert_never_cuts_content() {
    let mut fx = with_jingles();
    let mut rule = scene_rule("hourly", Trigger::Hourly { minute: 59, second: 0 }, &["missing"], None);
    rule.time_conflict = crate::rules::TimeConflict::Truncate;
    fx.rules.rules.push(rule);
    let r = fx.plan(at(10, 50), at(11, 5));
    assert!(!r.items[0].truncated);
    fx.add(vec![scene("hour", 10)]);
    fx.rules.rules[0].action = InsertAction::Scene { items: vec!["hour".into()], duration: None, until: None, max: None };
    fx.rules.rules[0].probability = 0.0;
    let r = fx.plan(at(10, 50), at(11, 5));
    assert!(!r.items[0].truncated);
    assert!(!ids(&r).contains(&"hour"));
}

#[test]
fn broadcast_bookends_are_not_part_of_rolling_plans() {
    let mut fx = with_jingles();
    fx.rules.rules.push(jingle_rule("open", Trigger::BroadcastStart, &["j1"]));
    fx.rules.rules.push(jingle_rule("close", Trigger::BroadcastEnd, &["j2"]));
    let r = fx.plan(at(10, 0), at(11, 0));
    assert!(r.items.iter().all(|i| i.rule.is_none()));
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
    let opening = super::super::broadcast_bookend(&input, &fx.state, at(10, 0), true);
    let closing = super::super::broadcast_bookend(&input, &fx.state, at(11, 0), false);
    assert_eq!(opening.len(), 1);
    assert_eq!(opening[0].rule.as_deref(), Some("open"));
    assert_eq!(closing.len(), 1);
    assert_eq!(closing[0].rule.as_deref(), Some("close"));
}

#[test]
fn gap_is_covered_by_a_scene() {
    let mut fx = Fx::new();
    fx.add(vec![prog("p", 25), prog("news", 10), media("f", MediaKind::Filler, 120), scene("wait", 30)])
        .playlist("m", &["p"])
        .playlist("n", &["news"]);
    fx.blocks.push(fixed("m", 6, 0, pl_src("m")));
    fx.blocks.push(fixed("n", 6, 30, pl_src("n")));
    fx.rules.filler.scenes = vec!["wait".into()];
    let r = fx.plan(at(6, 0), at(6, 40));
    // 5 minutes: the filler (2 min), then the scene for the rest, no slate
    assert!(!r.items.iter().any(|i| i.is_slate()), "{:?}", ids(&r));
    let w = r.items.iter().find(|i| i.media == "wait").unwrap();
    assert_eq!(w.duration_ms, 3 * 60_000);
    assert_eq!(first_of_block(&r, "n").start, at(6, 30));
    assert_contiguous(&r);

    fx.rules.filler.scenes_first = true;
    let r = fx.plan(at(6, 0), at(6, 40));
    assert!(!ids(&r).contains(&"f"), "the scene takes the whole gap");
    assert_eq!(r.items.iter().find(|i| i.media == "wait").unwrap().duration_ms, 5 * 60_000);
}

#[test]
fn scene_at_the_time_a_block_starts() {
    let mut fx = Fx::new();
    fx.add(vec![prog("a", 25), prog("n", 10), scene("hour", 60)]).playlist("a", &["a"]).playlist("n", &["n"]);
    fx.blocks.push(fixed("a", 6, 0, pl_src("a")));
    fx.blocks.push(fixed("n", 7, 0, pl_src("n")));
    fx.rules.rules.push(scene_rule("s", Trigger::AtTimes { times: vec![tm(7, 0)] }, &["hour"], None));
    let r = fx.plan(at(6, 0), at(7, 20));
    let s = r.items.iter().find(|i| i.media == "hour" && i.rule.is_some()).expect("fires in the 07:00 block");
    assert_eq!(s.start, at(7, 10));
}

#[test]
fn scene_dropped_before_a_fixed_block_fires_in_it() {
    let mut fx = Fx::new();
    // the last item before 07:00 ends right at it: the rule fires there,
    // is dropped to keep 07:00, and must fire again in the 07:00 block
    fx.add(vec![prog("a", 30), prog("n", 10), scene("hour", 60)]).playlist("a", &["a"]).playlist("n", &["n"]);
    fx.blocks.push(fixed("a", 6, 0, pl_src("a")));
    fx.blocks.push(fixed("n", 7, 0, pl_src("n")));
    fx.rules.rules.push(scene_rule("s", Trigger::AtTimes { times: vec![tm(7, 0)] }, &["hour"], None));
    let r = fx.plan(at(6, 0), at(7, 20));
    let s = r.items.iter().find(|i| i.media == "hour" && i.rule.is_some()).expect("fires in the 07:00 block");
    assert_eq!(s.start, at(7, 10));
    assert_eq!(first_of_block(&r, "n").start, at(7, 0));
}

#[test]
fn scene_at_the_start_of_a_one_item_block_before_a_follow_block() {
    let mut fx = Fx::new();
    fx.add(vec![prog("a", 20), prog("n", 10), prog("s", 15), scene("hour", 60)]).playlist("a", &["a"]).playlist("s", &["s"]);
    fx.blocks.push(fixed("a", 6, 0, pl_src("a")));
    fx.blocks.push(fixed("n", 7, 0, BlockSource::Media { items: vec!["n".into()] }));
    fx.blocks.push(Block::new("s", None, pl_src("s")));
    fx.rules.rules.push(scene_rule("s", Trigger::AtTimes { times: vec![tm(7, 0)] }, &["hour"], None));
    // an intro moves the first item of the 07:00 block past 07:00
    let mut intro = jingle_rule("intro", Trigger::BlockStart, &["j"]);
    intro.conditions.blocks = vec!["n".into()];
    fx.add(vec![media("j", MediaKind::Jingle, 10)]);
    fx.rules.rules.push(intro);
    let r = fx.plan(at(6, 0), at(7, 40));
    let s = r.items.iter().find(|i| i.media == "hour" && i.rule.is_some()).unwrap_or_else(|| panic!("fires: {:?}", ids(&r)));
    assert_eq!(s.start, at(7, 10) + chrono::Duration::seconds(10));
}

#[test]
fn scene_stretched_to_the_next_full_hour() {
    use crate::rules::SceneEnd;
    let mut fx = with_jingles();
    fx.add(vec![scene("clock", 10)]);
    let mut rule = scene_rule("s", Trigger::Hourly { minute: 59, second: 0 }, &["clock"], None);
    rule.time_conflict = crate::rules::TimeConflict::Truncate;
    if let InsertAction::Scene { until, .. } = &mut rule.action {
        *until = Some(SceneEnd::Round { minutes: 60 });
    }
    fx.rules.rules.push(rule);
    let r = fx.plan(at(10, 50), at(11, 30));
    let s = r.items.iter().find(|i| i.media == "clock").unwrap();
    assert_eq!(s.start, at(10, 59));
    assert_eq!(s.end(), at(11, 0), "ends at the full hour");
    assert_eq!(s.end_at, Some(at(11, 0)));
    assert_contiguous(&r);
}

#[test]
fn scene_end_moments() {
    use crate::rules::SceneEnd;
    let t = |h, m, s| day().and_hms_opt(h, m, s).unwrap();
    let midnight = SceneEnd::AtTimes { times: vec![NaiveTime::from_hms_opt(0, 0, 0).unwrap()] };
    let next_day = day().succ_opt().unwrap().and_hms_opt(0, 0, 0).unwrap();
    assert_eq!(midnight.end_for(t(23, 59, 46), None), Some(next_day));
    assert_eq!(SceneEnd::Round { minutes: 30 }.end_for(t(10, 29, 59), None), Some(t(10, 30, 0)));
    assert_eq!(SceneEnd::Round { minutes: 30 }.end_for(t(10, 30, 0), None), Some(t(11, 0, 0)));
    assert_eq!(SceneEnd::NextFixed.end_for(t(10, 0, 0), Some(t(10, 5, 0))), Some(t(10, 5, 0)));
    assert_eq!(SceneEnd::NextFixed.end_for(t(10, 0, 0), None), None);
}

#[test]
fn scene_until_the_next_fixed_block_and_too_long_is_skipped() {
    use crate::rules::SceneEnd;
    let mut fx = Fx::new();
    fx.add(vec![prog("a", 20), prog("n", 10), MediaItem::scene("sc", MediaKind::Program, Dur::secs(10), crate::media::Scene::default())])
        .playlist("main", &["a"])
        .playlist("news", &["n"]);
    fx.blocks = vec![fixed("day", 10, 0, pl_src("main")), fixed("news", 10, 50, pl_src("news"))];
    let mut rule = scene_rule("s", Trigger::BlockEnd, &["sc"], None);
    if let InsertAction::Scene { until, max, .. } = &mut rule.action {
        *until = Some(SceneEnd::NextFixed);
        *max = Some(crate::Dur::mins(15));
    }
    fx.rules.rules.push(rule);
    let r = fx.plan(at(10, 0), at(11, 0));
    let s = r.items.iter().find(|i| i.media == "sc").expect("scene");
    assert_eq!(s.end(), at(10, 50), "{:?}", ids(&r));
    // limit of 5 minutes: 10 minutes left — no scene
    if let InsertAction::Scene { max, .. } = &mut fx.rules.rules[0].action {
        *max = Some(crate::Dur::mins(5));
    }
    let r = fx.plan(at(10, 0), at(11, 0));
    assert!(r.items.iter().all(|i| i.media != "sc"), "{:?}", ids(&r));
}
