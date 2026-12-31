use super::*;
use crate::media::MediaKind;
use crate::rules::Conditions;
use crate::rundown::Origin;
use crate::rundown::RundownItem;
use crate::{Dur, WallTime};
use chrono::NaiveTime;
use std::collections::HashMap;

fn item(kind: MediaKind, cat: &str) -> RundownItem {
    RundownItem {
        uid: "u".into(),
        media: "m".into(),
        title: "T".into(),
        kind,
        origin: Origin::Main,
        category: Some(cat.into()),
        block: None,
        block_title: None,
        block_key: None,
        playlist: None,
        rule: None,
        start: now(),
        duration_ms: 600_000,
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
    }
}

fn now() -> WallTime {
    chrono::NaiveDate::from_ymd_opt(2026, 10, 21).unwrap().and_hms_opt(12, 0, 0).unwrap()
}

fn el(id: &str, layer: i32) -> Element {
    Element {
        id: id.into(),
        name: id.into(),
        kind: ElementKind::Image { path: "x.png".into() },
        placement: Placement::default(),
        opacity: 1.0,
        layer,
        animation: Animation::default(),
        profiles: vec![],
    }
}

fn rule(id: &str, el: &str, prio: i32) -> GraphicRule {
    GraphicRule {
        id: id.into(),
        name: id.into(),
        enabled: true,
        element: el.into(),
        priority: prio,
        layer: None,
        timing: GfxTiming::default(),
        conditions: Conditions::default(),
        profiles: vec![],
        texts: vec![],
        hide_if_empty: false,
    }
}

#[test]
fn logo_hidden_on_ads() {
    let mut r = rule("logo", "logo", 0);
    r.conditions.kinds = vec![MediaKind::Program];
    let cfg = GraphicsConfig { layers: vec![], elements: vec![el("logo", 0)], rules: vec![r], vars: Default::default(), formats: vec![] };
    let manual = HashMap::new();
    let prog = item(MediaKind::Program, "news");
    let ad = item(MediaKind::Ad, "ads");
    let ctx =
        |i| GfxContext { now: now(), item: Some(i), elapsed_ms: 1000, remaining_ms: 1000, profile: None, manual: &manual, vars: None };
    assert_eq!(evaluate(&cfg, &ctx(&prog)).len(), 1);
    assert_eq!(evaluate(&cfg, &ctx(&ad)).len(), 0);
}

#[test]
fn timing_after_start_and_before_end() {
    let mut r = rule("lt", "lt", 0);
    r.timing.after_start = Some(Dur::secs(10));
    r.timing.before_end = Some(Dur::secs(30));
    let cfg = GraphicsConfig { layers: vec![], elements: vec![el("lt", 1)], rules: vec![r], vars: Default::default(), formats: vec![] };
    let manual = HashMap::new();
    let it = item(MediaKind::Program, "x");
    let at = |e, rem| {
        evaluate(
            &cfg,
            &GfxContext { now: now(), item: Some(&it), elapsed_ms: e, remaining_ms: rem, profile: None, manual: &manual, vars: None },
        )
    };
    assert!(at(5_000, 500_000).is_empty());
    let a = at(12_000, 500_000);
    assert_eq!(a.len(), 1);
    assert_eq!(a[0].shown_ms, 2_000);
    assert!(at(500_000, 20_000).is_empty());
}

#[test]
fn exclusive_layer_and_manual() {
    let cfg = GraphicsConfig {
        layers: vec![Layer { exclusive: true, ..Layer::new(5, "lower") }],
        elements: vec![el("a", 5), el("b", 5), el("c", 2)],
        rules: vec![rule("ra", "a", 1), rule("rb", "b", 9)],
        vars: Default::default(),
        formats: vec![],
    };
    let mut manual = HashMap::new();
    let it = item(MediaKind::Program, "x");
    let r = evaluate(
        &cfg,
        &GfxContext { now: now(), item: Some(&it), elapsed_ms: 0, remaining_ms: 1, profile: None, manual: &manual, vars: None },
    );
    assert_eq!(r.iter().map(|a| a.element.as_str()).collect::<Vec<_>>(), ["b"]);
    manual.insert("b".to_string(), Manual::Hide);
    manual.insert("c".to_string(), Manual::Show);
    let r = evaluate(
        &cfg,
        &GfxContext { now: now(), item: Some(&it), elapsed_ms: 0, remaining_ms: 1, profile: None, manual: &manual, vars: None },
    );
    assert_eq!(r.iter().map(|a| a.element.as_str()).collect::<Vec<_>>(), ["c", "a"]);
}

#[test]
fn absolute_time_rule() {
    let mut r = rule("t", "a", 0);
    r.timing.at = vec![NaiveTime::from_hms_opt(11, 59, 0).unwrap()];
    r.timing.duration = Some(Dur::mins(2));
    let cfg = GraphicsConfig { layers: vec![], elements: vec![el("a", 0)], rules: vec![r], vars: Default::default(), formats: vec![] };
    let manual = HashMap::new();
    let r =
        evaluate(&cfg, &GfxContext { now: now(), item: None, elapsed_ms: 0, remaining_ms: 0, profile: None, manual: &manual, vars: None });
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].shown_ms, 60_000);
}

#[test]
fn templates() {
    let mut v = HashMap::new();
    v.insert("title".to_string(), "News".to_string());
    assert_eq!(render_template("Now: {title} {unknown}!", &v), "Now: News !");
    assert_eq!(render_template("{oops", &v), "{oops");
}

#[test]
fn one_layer_keeps_the_order_of_the_element_list() {
    // "logo" sorts before "clock" by name and has the higher priority:
    // the list order still decides, as on the editor's canvas
    let cfg = GraphicsConfig {
        layers: vec![],
        elements: vec![el("logo", 1), el("clock", 1), el("bug", 0)],
        rules: vec![rule("r1", "clock", 0), rule("r2", "logo", 5), rule("r3", "bug", 0)],
        vars: Default::default(),
        formats: vec![],
    };
    let manual = HashMap::new();
    let it = item(MediaKind::Program, "x");
    let ctx = GfxContext { now: now(), item: Some(&it), elapsed_ms: 0, remaining_ms: 60_000, profile: None, manual: &manual, vars: None };
    let order: Vec<String> = evaluate(&cfg, &ctx).into_iter().map(|a| a.element).collect();
    assert_eq!(order, ["bug", "logo", "clock"]);
}

#[test]
fn variables_in_a_variable_are_expanded() {
    let mut v = HashMap::new();
    v.insert("title".to_string(), "News".to_string());
    v.insert("anons".to_string(), "Скоро: концерт".to_string());
    v.insert("ticker".to_string(), "Срочно: {anons} · сейчас {title}".to_string());
    assert_eq!(render_template("{ticker}", &v), "Срочно: Скоро: концерт · сейчас News");
    // braces in a value that are no variable stay as they are
    v.insert("name".to_string(), "Шоу {Live}".to_string());
    assert_eq!(render_template("{name}", &v), "Шоу {Live}");
    // a loop of variables ends
    v.insert("a".to_string(), "<{a}>".to_string());
    assert_eq!(render_template("{a}", &v), "<<<<{a}>>>>");
}

#[test]
fn last_window_for_next_up_plate() {
    let mut r = rule("next", "n", 0);
    r.timing.last = Some(Dur::secs(30));
    r.timing.before_end = Some(Dur::secs(2));
    let cfg = GraphicsConfig { layers: vec![], elements: vec![el("n", 0)], rules: vec![r], vars: Default::default(), formats: vec![] };
    let manual = HashMap::new();
    let it = item(MediaKind::Program, "x");
    let at = |rem| {
        evaluate(
            &cfg,
            &GfxContext { now: now(), item: Some(&it), elapsed_ms: 0, remaining_ms: rem, profile: None, manual: &manual, vars: None },
        )
    };
    assert!(at(40_000).is_empty());
    let a = at(20_000);
    assert_eq!(a.len(), 1);
    assert_eq!(a[0].shown_ms, 10_000);
    assert_eq!(a[0].hide_in_ms, Some(18_000));
    assert!(at(1_000).is_empty());
}

fn plate(id: &str) -> Element {
    Element {
        kind: ElementKind::Plate {
            fields: vec![PlateField::new("Имя", "{presenter}", 32.0, "#FFFFFF"), PlateField::new("Подпись", "ведущий", 20.0, "#FFFFFF")],
            color: "#000000".into(),
            radius: 0.0,
            shape: Default::default(),
            width: None,
            min_width: 0.0,
            padding_x: 10.0,
            padding_y: 10.0,
            spacing: 4.0,
            align: Default::default(),
            layout: Default::default(),
            valign: Default::default(),
            fit: false,
            icon: None,
            video: None,
            auto_hide_s: None,
            cascade: None,
        },
        ..el(id, 0)
    }
}

#[test]
fn rule_texts_replace_plate_lines() {
    let mut r = rule("r", "p", 0);
    r.texts = vec!["Погода".into(), String::new()];
    let el = r.apply_texts(&plate("p")).unwrap();
    assert_eq!(element_texts(&el).unwrap(), vec!["Погода", "ведущий"]);
    r.texts = vec![" ".into()];
    assert!(r.apply_texts(&plate("p")).is_none(), "blank entries keep the design's text");
}

#[test]
fn empty_text_hides_the_plate() {
    let mut r = rule("r", "p", 0);
    r.hide_if_empty = true;
    r.texts = vec!["{presenter}".into(), "{role}".into()];
    let cfg = GraphicsConfig { layers: vec![], elements: vec![plate("p")], rules: vec![r], vars: Default::default(), formats: vec![] };
    let manual = HashMap::new();
    let it = item(MediaKind::Program, "news");
    let shown = |vars: &HashMap<String, String>| {
        let ctx = GfxContext {
            now: now(),
            item: Some(&it),
            elapsed_ms: 1000,
            remaining_ms: 1000,
            profile: None,
            manual: &manual,
            vars: Some(vars),
        };
        evaluate(&cfg, &ctx).len()
    };
    assert_eq!(shown(&HashMap::new()), 0);
    assert_eq!(shown(&HashMap::from([("presenter".to_string(), "Лаура".to_string())])), 1);
}

#[test]
fn switched_off_layer_shows_nothing_by_rules() {
    let off = Layer { enabled: false, ..Layer::new(7, "Сцены") };
    let cfg = GraphicsConfig {
        layers: vec![off],
        elements: vec![el("a", 7), el("b", 1)],
        rules: vec![rule("ra", "a", 1), rule("rb", "b", 1)],
        vars: Default::default(),
        formats: vec![],
    };
    let mut manual = HashMap::new();
    let it = item(MediaKind::Program, "x");
    let ctx = |m: &HashMap<String, Manual>| {
        evaluate(&cfg, &GfxContext { now: now(), item: Some(&it), elapsed_ms: 0, remaining_ms: 1, profile: None, manual: m, vars: None })
    };
    assert_eq!(ctx(&manual).iter().map(|a| a.element.as_str()).collect::<Vec<_>>(), ["b"]);
    manual.insert("a".to_string(), Manual::Show);
    assert_eq!(ctx(&manual).len(), 2, "a manual show still works");
    assert_eq!(cfg.layer_ids(), [7, 1]);
    assert_eq!(cfg.layer_name(1), "Слой 1");
}

#[test]
fn scene_graphics_merge_apart() {
    let channel: GraphicsConfig = serde_json::from_value(serde_json::json!({
        "elements": [{ "id": "logo", "type": "text", "text": "TV" }],
        "rules": [
            { "id": "logo", "element": "logo" },
            { "id": "old", "element": "logo", "conditions": { "media": ["sc"] } }
        ]
    }))
    .unwrap();
    let own: GraphicsConfig = serde_json::from_value(serde_json::json!({
        "elements": [
            { "id": "logo", "type": "clock", "format": "%H:%M" },
            { "id": "g", "type": "group", "children": ["logo"] }
        ],
        "rules": [{ "id": "r", "element": "g" }]
    }))
    .unwrap();
    let m = channel.with_scene("sc", &own, true);
    assert_eq!(m.elements.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["logo", "sc/logo", "sc/g"]);
    assert!(matches!(&m.element("sc/g").unwrap().kind, ElementKind::Group { children } if children == &["sc/logo"]));
    assert_eq!(m.rules.len(), 3);
    assert_eq!(m.rules[2].element, "sc/g");
    // without the channel graphics only rules limited to the scene stay
    let m = channel.with_scene("sc", &own, false);
    assert_eq!(m.rules.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["old", "sc/r"]);
}

/// Own graphics cannot be shown by hand: an element nobody wrote a rule for
/// would never be seen.
#[test]
fn own_elements_without_rules_show_throughout() {
    let own: GraphicsConfig = serde_json::from_value(serde_json::json!({
        "elements": [
            { "id": "clock", "type": "clock", "format": "%H:%M" },
            { "id": "off", "type": "text", "text": "switched off" },
            { "id": "part", "type": "text", "text": "of the group" },
            { "id": "g", "type": "group", "children": ["part"] }
        ],
        "rules": [{ "id": "off", "element": "off", "enabled": false }]
    }))
    .unwrap();
    let channel: GraphicsConfig =
        serde_json::from_value(serde_json::json!({ "elements": [{ "id": "logo", "type": "text", "text": "TV" }] })).unwrap();
    let shown = |cfg: &GraphicsConfig| {
        let manual = HashMap::new();
        let ctx = GfxContext {
            now: chrono::NaiveDate::from_ymd_opt(2026, 1, 1).unwrap().and_hms_opt(12, 0, 0).unwrap(),
            item: None,
            elapsed_ms: 0,
            remaining_ms: 60_000,
            profile: None,
            manual: &manual,
            vars: None,
        };
        evaluate(cfg, &ctx).into_iter().map(|a| a.element).collect::<Vec<_>>()
    };
    assert_eq!(shown(&channel.with_scene("sc", &own, true)), ["sc/clock", "sc/g"]);
    assert_eq!(shown(&channel.with_scene("sc", &own, false)), ["sc/clock", "sc/g"]);
    assert_eq!(shown(&channel.with_video("v", &own, true, &[])), ["video:v/clock", "video:v/g"]);
}

#[test]
fn frame_formats_place_hide_and_fold_back() {
    let el = |id: &str, x: f32| Element {
        id: id.into(),
        name: String::new(),
        kind: ElementKind::Rect { color: "#fff".into(), width: 10.0, height: 10.0, radius: 0.0, shape: Default::default() },
        placement: Placement { x, ..Default::default() },
        opacity: 1.0,
        layer: 0,
        animation: Default::default(),
        profiles: vec![],
    };
    let mut cfg = GraphicsConfig { elements: vec![el("logo", 30.0), el("ticker", 0.0)], ..Default::default() };
    cfg.formats.push(FrameFormat {
        id: "vertical".into(),
        name: "9:16".into(),
        width: 1080,
        height: 1920,
        placements: [("logo".to_string(), Placement { x: 60.0, safe: Some(SafeZone::Title), ..Default::default() })].into(),
        hidden: vec!["ticker".into()],
    });
    // the main frame draws the main layout
    assert!(matches!(cfg.for_frame(1920, 1080), std::borrow::Cow::Borrowed(_)));
    // a vertical output (any size with 9:16 proportions)
    let v = cfg.for_frame(720, 1280);
    assert_eq!(v.elements.len(), 1);
    assert_eq!(v.elements[0].placement.x, 60.0);
    // editing in the format and folding back
    let mut edited = cfg.with_format_placements("vertical");
    edited.elements[1].placement.x = 99.0;
    if let ElementKind::Rect { color, .. } = &mut edited.elements[0].kind {
        *color = "#000".into();
    }
    let folded = cfg.fold_format(&edited, "vertical");
    assert_eq!(folded.elements[0].placement.x, 30.0, "the main placement stays");
    assert_eq!(folded.elements[1].placement.x, 0.0);
    let f = folded.format("vertical").unwrap();
    assert_eq!(f.placements["ticker"].x, 99.0);
    assert_eq!(f.placements["logo"].x, 60.0);
    assert!(matches!(&folded.elements[0].kind, ElementKind::Rect { color, .. } if color == "#000"));
    assert_eq!(SafeZone::Title.area(1920.0, 1080.0), (96.0, 54.0, 1728.0, 972.0));
}

#[test]
fn plate_leaves_by_itself() {
    let mut p = plate("p");
    if let ElementKind::Plate { auto_hide_s, .. } = &mut p.kind {
        *auto_hide_s = Some(8.0);
    }
    let mut r = rule("r", "p", 0);
    r.timing.duration = Some(Dur::secs(20));
    let cfg = GraphicsConfig { layers: vec![], elements: vec![p], rules: vec![r], vars: Default::default(), formats: vec![] };
    let manual = HashMap::new();
    let it = item(MediaKind::Program, "x");
    let at = |e| {
        evaluate(
            &cfg,
            &GfxContext { now: now(), item: Some(&it), elapsed_ms: e, remaining_ms: 500_000, profile: None, manual: &manual, vars: None },
        )
    };
    assert_eq!(at(3_000)[0].hide_in_ms, Some(5_000), "the window ends 8 s after it appears");
    assert!(at(8_000).is_empty());
}

#[test]
fn plate_layers_stack_above_the_plates() {
    let mut cfg = GraphicsConfig::default();
    assert_eq!(cfg.new_plate_layer("Гости", false), 21);
    assert_eq!(cfg.new_plate_layer(" Срочно ", true), 22);
    assert!(cfg.layer_exclusive(22));
    assert_eq!(cfg.layer_name(22), "Срочно");
    cfg.layers.retain(|l| l.id != 21);
    assert_eq!(cfg.new_plate_layer("Анонсы", false), 23, "above the last one made");
    for id in 24..=29 {
        cfg.layers.push(Layer::new(id, ""));
    }
    assert_eq!(cfg.new_plate_layer("Ещё", false), 21, "a free id in the range");
    assert_eq!(cfg.new_plate_layer("И ещё", false), 19, "then below the plates");
}

#[test]
fn scoped_template_reads_the_rule_values() {
    let mut vars = HashMap::new();
    vars.insert("next_title".to_string(), "Заставка".to_string());
    vars.insert("films/next_title".to_string(), "Фильм".to_string());
    vars.insert("title".to_string(), "Сейчас".to_string());
    let t = scope_template("{title} → {next_title} {gone}", &vars, "films");
    assert_eq!(t, "{title} → {films/next_title} {gone}");
    assert_eq!(render_template(&t, &vars), "Сейчас → Фильм ");
    assert_eq!(render_template(&scope_template("{next_title}", &vars, "other"), &vars), "Заставка");
}

#[test]
fn entrance_and_exit_files_play_around_the_main_one() {
    use super::{PlateVideo, VideoMode};
    let mut v = PlateVideo::new("loop.webm");
    v.intro = "in.webm".into();
    v.outro = "out.webm".into();
    // in 1 s, main 2 s, out 0.5 s: the main file round and round
    let j = v.joined(1000, 2000);
    let total = 3500;
    assert_eq!(j.frame_at(500, None, total), 500);
    assert_eq!(j.frame_at(1500, None, total), 1500);
    assert_eq!(j.frame_at(3500, None, total), 1500);
    assert_eq!(j.frame_at(10_000, Some(200), total), 3200);
    assert_eq!(j.outro_ms(total), 500);
    // held: the main file once, then its last frame
    v.mode = VideoMode::Once;
    let h = v.joined(1000, 2000);
    assert_eq!(h.frame_at(9000, None, total), 2999);
    // no entrance: the loop from the start
    v.intro.clear();
    v.mode = VideoMode::Loop;
    let n = v.joined(0, 2000);
    assert_eq!(n.frame_at(2500, None, 2500), 500);
    assert_eq!(n.outro_ms(2500), 500);
}
