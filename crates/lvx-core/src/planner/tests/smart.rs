use super::*;
use crate::smart::{SmartOrder, SmartQuery};

fn smart(id: &str, q: SmartQuery) -> Playlist {
    let mut p = Playlist::new(id);
    p.smart = Some(q);
    p
}

#[test]
fn smart_playlist_takes_matching_media_in_order() {
    let mut fx = Fx::new();
    let mut a = prog("a", 10);
    a.category = Some("news".into());
    a.added_at = Some(at(8, 0));
    let mut b = prog("b", 10);
    b.category = Some("news".into());
    b.added_at = Some(at(9, 0));
    let mut c = prog("c", 10);
    c.category = Some("films".into());
    fx.add(vec![a, b, c]);
    fx.playlists.push(smart("news", SmartQuery { categories: vec!["news".into()], order: SmartOrder::Newest, ..Default::default() }));
    fx.mode = PlanMode::Sequential { playlist: "news".into() };
    let r = fx.plan(at(10, 0), at(10, 40));
    assert_eq!(ids(&r), ["b", "a", "b", "a"]);
    assert_contiguous(&r);
}

#[test]
fn new_media_joins_without_editing_the_playlist() {
    let mut fx = Fx::new();
    fx.add(vec![prog("a", 10)]);
    fx.playlists.push(smart("all", SmartQuery { order: SmartOrder::Title, ..Default::default() }));
    fx.blocks.push(fixed("x", 10, 0, pl_src("all")));
    assert_eq!(ids(&fx.plan(at(10, 0), at(10, 20)))[..2], ["a", "a"]);
    fx.add(vec![prog("b", 10)]);
    assert_eq!(ids(&fx.plan(at(10, 0), at(10, 20)))[..2], ["a", "b"]);
}

#[test]
fn recently_aired_media_waits() {
    let mut fx = Fx::new();
    fx.add(vec![prog("a", 10), prog("b", 10), prog("c", 10)]);
    fx.history.record("a", at(9, 30));
    fx.playlists.push(smart(
        "fresh",
        SmartQuery { exclude_recent: Some(Dur::secs(3 * 3600)), order: SmartOrder::LeastPlayed, ..Default::default() },
    ));
    fx.mode = PlanMode::Sequential { playlist: "fresh".into() };
    let r = fx.plan(at(10, 0), at(10, 20));
    assert_eq!(ids(&r), ["b", "c"]);
}
