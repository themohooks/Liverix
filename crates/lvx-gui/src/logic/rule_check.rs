//! Static checks of insertion rules: conflicts between rules, broken
//! references, dependencies, human-readable summaries.

use std::collections::HashSet;

use lvx_core::rules::{Conditions, InsertAction, InsertionRule, RuleSet, TimeConflict, Trigger};

pub fn trigger_text(t: &Trigger) -> String {
    match t {
        Trigger::EveryNItems { n } => format!("каждые {n} ролика"),
        Trigger::EveryMinutes { minutes } => format!("каждые {minutes} мин"),
        Trigger::Hourly { minute, second } => format!("каждый час в :{minute:02}:{second:02}"),
        Trigger::BroadcastStart => "в начале эфира".into(),
        Trigger::BroadcastEnd => "в конце эфира".into(),
        Trigger::BlockStart => "в начале блока".into(),
        Trigger::BlockEnd => "в конце блока".into(),
        Trigger::BetweenBlocks => "между блоками".into(),
        Trigger::AfterCategory { category } => format!("после «{category}»"),
        Trigger::BeforeCategory { category } => format!("перед «{category}»"),
        Trigger::AfterMedia { items } if items.len() == 1 => format!("после «{}»", items[0]),
        Trigger::AfterMedia { items } => format!("после одного из {} роликов", items.len()),
        Trigger::AfterPlaylist { playlist } => format!("после плейлиста «{playlist}»"),
        Trigger::AtTimes { times } => {
            let t: Vec<String> = times.iter().map(|t| t.format("%H:%M:%S").to_string()).collect();
            format!("в {}", if t.is_empty() { "—".into() } else { t.join(", ") })
        }
    }
}

pub fn action_text(a: &InsertAction) -> String {
    match a {
        InsertAction::Jingle { category, items } => match (category, items.is_empty()) {
            (Some(c), true) => format!("заставка из «{c}»"),
            (_, false) => format!("заставка: {}", items.join(", ")),
            (None, true) => "заставка (не выбрана)".into(),
        },
        InsertAction::AdBreak { ad_break } => format!("рекламный блок «{ad_break}»"),
        InsertAction::Promos { count, .. } => format!("анонсы × {count}"),
        InsertAction::Media { items } => format!("ролик: {}", items.join(", ")),
        InsertAction::Scene { items, duration, until, .. } => {
            let what = match items.len() {
                0 => "любая сцена".to_string(),
                1 => format!("сцена «{}»", items[0]),
                n => format!("одна из {n} сцен"),
            };
            use lvx_core::rules::SceneEnd;
            match (until, duration) {
                (Some(SceneEnd::AtTimes { times }), _) => {
                    format!("{what} до {}", times.iter().map(|t| t.format("%H:%M:%S").to_string()).collect::<Vec<_>>().join(" / "))
                }
                (Some(SceneEnd::Round { minutes: 60 }), _) => format!("{what} до целого часа"),
                (Some(SceneEnd::Round { minutes: 1 }), _) => format!("{what} до целой минуты"),
                (Some(SceneEnd::Round { minutes }), _) => format!("{what} до кратного {minutes} мин"),
                (Some(SceneEnd::NextFixed), _) => format!("{what} до передачи с точным временем"),
                (None, Some(d)) => format!("{what} на {d}"),
                (None, None) => what,
            }
        }
    }
}

/// Kind id for icons / colors (jingle, ad, promo, program).
pub fn action_kind(a: &InsertAction) -> &'static str {
    match a {
        InsertAction::Jingle { .. } => "jingle",
        InsertAction::AdBreak { .. } => "ad",
        InsertAction::Promos { .. } => "promo",
        InsertAction::Media { .. } => "program",
        InsertAction::Scene { .. } => "scene",
    }
}

/// Which screen a rule belongs to: "ads", "scenes" or "jingles".
pub fn rule_scope(r: &InsertionRule) -> &'static str {
    match r.action {
        InsertAction::AdBreak { .. } | InsertAction::Promos { .. } => "ads",
        InsertAction::Scene { .. } => "scenes",
        _ => "jingles",
    }
}

fn overlap(a: &[String], b: &[String]) -> bool {
    a.is_empty() || b.is_empty() || a.iter().any(|x| b.contains(x))
}

fn conditions_overlap(a: &Conditions, b: &Conditions) -> bool {
    overlap(&a.categories, &b.categories)
        && overlap(&a.blocks, &b.blocks)
        && overlap(&a.playlists, &b.playlists)
        && (a.weekdays.is_empty() || b.weekdays.is_empty() || a.weekdays.iter().any(|d| b.weekdays.contains(d)))
}

fn is_jingle(r: &InsertionRule) -> bool {
    matches!(r.action, InsertAction::Jingle { .. })
}

/// Shares the place between two programmes with the other jingle rules: all
/// but those that always air (at an exact time, around the broadcast).
fn in_queue(r: &InsertionRule) -> bool {
    r.enabled
        && is_jingle(r)
        && match r.trigger {
            Trigger::BroadcastStart | Trigger::BroadcastEnd => false,
            Trigger::AtTimes { .. } | Trigger::Hourly { .. } => r.time_conflict != TimeConflict::Truncate,
            _ => true,
        }
}

fn title(r: &InsertionRule) -> &str {
    if r.name.is_empty() { &r.id } else { &r.name }
}

/// Jingle rules that take turns with rule `i`: one airs at a time.
pub fn alternates(set: &RuleSet, i: usize) -> Vec<&str> {
    let Some(r) = set.rules.get(i).filter(|r| in_queue(r)) else { return vec![] };
    set.rules
        .iter()
        .enumerate()
        .filter(|(j, o)| *j != i && in_queue(o) && o.priority == r.priority && conditions_overlap(&r.conditions, &o.conditions))
        .map(|(_, o)| title(o))
        .collect()
}

/// Jingle rules of a higher priority that fire every time rule `i` does, as
/// far as their conditions let them.
fn outranked_by(set: &RuleSet, i: usize) -> Vec<&InsertionRule> {
    let Some(r) = set.rules.get(i).filter(|r| in_queue(r)) else { return vec![] };
    let fires_too = |o: &InsertionRule| match (&o.trigger, &r.trigger) {
        (Trigger::EveryNItems { n: o }, Trigger::EveryNItems { n: r }) => *o > 0 && r % o == 0,
        (o, r) => o == r,
    };
    set.rules
        .iter()
        .filter(|o| {
            in_queue(o)
                && o.priority > r.priority
                && o.probability > 0.0
                && fires_too(o)
                && conditions_overlap(&r.conditions, &o.conditions)
                && matches!(&o.action, InsertAction::Jingle { category, items } if category.is_some() || !items.is_empty())
        })
        .collect()
}

/// The jingle of rule `i` never airs: whenever it fires, so does one of a
/// higher priority.
pub fn never_airs(set: &RuleSet, i: usize) -> bool {
    let Some(r) = set.rules.get(i) else { return false };
    outranked_by(set, i).iter().any(|o| {
        o.probability >= 1.0
            && (o.conditions == Conditions::default() || o.conditions == r.conditions)
            && (!o.skip_on_manual || r.skip_on_manual)
    })
}

/// Rule `i` gets its turn only when rules of a higher priority stay silent.
pub fn yields(set: &RuleSet, i: usize) -> bool {
    !outranked_by(set, i).is_empty()
}

/// Marker of rule `i` in the list.
pub fn badge(set: &RuleSet, i: usize) -> String {
    match set.rules.get(i) {
        Some(r) if !r.enabled => "выключено".into(),
        Some(_) if yields(set, i) => "уступает".into(),
        Some(_) if !alternates(set, i).is_empty() => "по очереди".into(),
        Some(r) => format!("P{}", r.priority),
        None => String::new(),
    }
}

/// How rule `i` gets along with the other jingle rules (empty — on its own).
pub fn queue_note(set: &RuleSet, i: usize) -> String {
    let quoted = |names: Vec<&str>| names.iter().map(|n| format!("«{n}»")).collect::<Vec<_>>().join(", ");
    let above = outranked_by(set, i);
    if let Some(top) = above.iter().map(|o| o.priority).max() {
        let effect = if never_airs(set, i) {
            "Не выйдет в эфир"
        } else {
            "Выйдет, только если другие правила промолчат"
        };
        let names = quoted(above.iter().map(|o| title(o)).collect());
        return format!("{effect}: приоритет выше у {names}. Чтобы правила чередовались, поставьте приоритет {top}.");
    }
    let others = alternates(set, i);
    if others.is_empty() {
        return String::new();
    }
    format!("Чередуется с: {}. Между передачами выходит одна заставка.", quoted(others))
}

/// Problems of rule `i` (empty = fine). `categories` are known library categories.
pub fn problems(set: &RuleSet, i: usize, categories: &HashSet<String>) -> Vec<String> {
    let Some(r) = set.rules.get(i) else { return vec![] };
    let mut out = Vec::new();
    match &r.trigger {
        Trigger::EveryNItems { n } if *n == 0 => out.push("Триггер: число роликов должно быть больше нуля".into()),
        Trigger::EveryMinutes { minutes } if *minutes <= 0.0 => out.push("Триггер: интервал должен быть больше нуля".into()),
        Trigger::AfterCategory { category } | Trigger::BeforeCategory { category } if category.trim().is_empty() => {
            out.push("Триггер: не указана категория".into())
        }
        Trigger::AfterMedia { items } if items.is_empty() => out.push("Триггер: не выбраны ролики, после которых вставлять".into()),
        Trigger::AfterPlaylist { playlist } if playlist.trim().is_empty() => out.push("Триггер: не выбран плейлист".into()),
        Trigger::AtTimes { times } if times.is_empty() => out.push("Триггер: не указано время".into()),
        _ => {}
    }
    match &r.action {
        InsertAction::AdBreak { ad_break } if ad_break.trim().is_empty() => out.push(if set.ad_breaks.is_empty() {
            "Не выбран рекламный блок: сначала создайте его на вкладке «Рекламные блоки»".into()
        } else {
            "Не выбран рекламный блок".into()
        }),
        InsertAction::AdBreak { ad_break } if !set.ad_breaks.iter().any(|b| &b.id == ad_break) => {
            out.push(format!("Рекламный блок «{ad_break}» не найден"))
        }
        InsertAction::Jingle { category: None, items } if items.is_empty() => {
            out.push("Не выбраны заставки: укажите категорию или ролики".into())
        }
        InsertAction::Jingle { category: Some(c), items } if items.is_empty() && !categories.is_empty() && !categories.contains(c) => {
            out.push(format!("В медиатеке нет категории «{c}»"))
        }
        InsertAction::Media { items } if items.is_empty() => out.push("Не выбраны ролики".into()),
        InsertAction::Scene { duration: Some(d), .. } if d.ms() <= 0 => out.push("Длительность сцены должна быть больше нуля".into()),
        _ => {}
    }
    if let (Some(f), Some(t)) = (r.conditions.from, r.conditions.to)
        && f == t
    {
        out.push("Условие времени: начало и конец совпадают".into());
    }
    if r.enabled {
        for (j, o) in set.rules.iter().enumerate() {
            if j == i || !o.enabled {
                continue;
            }
            // jingles take turns, see `alternates`
            if is_jingle(r) && is_jingle(o) {
                continue;
            }
            let same_group = r.group.is_some() && r.group == o.group;
            if !same_group && o.trigger == r.trigger && o.priority == r.priority && conditions_overlap(&r.conditions, &o.conditions) {
                out.push(format!(
                    "Конфликт с «{}»: одинаковый триггер и приоритет — порядок срабатывания не определён. Задайте разный приоритет или общую группу.",
                    if o.name.is_empty() { &o.id } else { &o.name }
                ));
            }
        }
    }
    out
}

/// Related rules / objects of rule `i`.
pub fn dependencies(set: &RuleSet, i: usize) -> Vec<String> {
    let Some(r) = set.rules.get(i) else { return vec![] };
    let mut out = Vec::new();
    if let Some(g) = &r.group {
        let others: Vec<String> = set
            .rules
            .iter()
            .enumerate()
            .filter(|(j, o)| *j != i && o.group.as_deref() == Some(g))
            .map(|(_, o)| if o.name.is_empty() { o.id.clone() } else { o.name.clone() })
            .collect();
        if others.is_empty() {
            out.push(format!("Группа «{g}»: других правил нет"));
        } else {
            out.push(format!("Группа «{g}» (срабатывает одно из): {}", others.join(", ")));
        }
    }
    if let InsertAction::AdBreak { ad_break } = &r.action {
        let used: Vec<String> = set
            .rules
            .iter()
            .enumerate()
            .filter(|(j, o)| *j != i && matches!(&o.action, InsertAction::AdBreak { ad_break: b } if b == ad_break))
            .map(|(_, o)| if o.name.is_empty() { o.id.clone() } else { o.name.clone() })
            .collect();
        out.push(if used.is_empty() {
            format!("Использует рекламный блок «{ad_break}»")
        } else {
            format!("Рекламный блок «{ad_break}» также используют: {}", used.join(", "))
        });
    }
    out
}

/// Unique id for a new rule.
pub fn new_id(set: &RuleSet, base: &str) -> String {
    let mut n = set.rules.len() + 1;
    loop {
        let id = format!("{base}-{n}");
        if !set.rules.iter().any(|r| r.id == id) {
            return id;
        }
        n += 1;
    }
}

/// Folded "Условия" section: "передачи · только news · Пн, Вт · 18:00–23:00".
pub fn conditions_summary(c: &Conditions) -> String {
    const KIND_NAMES: [&str; 7] = ["передачи", "заставки", "реклама", "анонсы", "заполнение", "изображения", "потоки"];
    const DAYS: [&str; 7] = ["Пн", "Вт", "Ср", "Чт", "Пт", "Сб", "Вс"];
    let mut parts: Vec<String> = Vec::new();
    let kinds: Vec<&str> = crate::fmt::KINDS.iter().zip(KIND_NAMES).filter(|(k, _)| c.kinds.contains(k)).map(|(_, n)| n).collect();
    if !kinds.is_empty() {
        parts.push(kinds.join(", "));
    }
    if !c.categories.is_empty() {
        parts.push(format!("только {}", c.categories.join(", ")));
    }
    if !c.exclude_categories.is_empty() {
        parts.push(format!("кроме {}", c.exclude_categories.join(", ")));
    }
    if !c.weekdays.is_empty() && c.weekdays.len() < 7 {
        let mut d = c.weekdays.clone();
        d.sort();
        parts.push(d.iter().filter_map(|d| DAYS.get((*d as usize).wrapping_sub(1))).copied().collect::<Vec<_>>().join(", "));
    }
    let hm = |t: &chrono::NaiveTime| t.format("%H:%M").to_string();
    match (&c.from, &c.to) {
        (Some(f), Some(t)) => parts.push(format!("{}–{}", hm(f), hm(t))),
        (Some(f), None) => parts.push(format!("с {}", hm(f))),
        (None, Some(t)) => parts.push(format!("до {}", hm(t))),
        _ => {}
    }
    let more =
        [!c.blocks.is_empty(), !c.playlists.is_empty(), !c.exclude_media.is_empty(), !c.media.is_empty()].iter().filter(|x| **x).count();
    if more > 0 {
        parts.push(format!("ещё фильтров: {more}"));
    }
    if parts.is_empty() { "без ограничений".into() } else { parts.join(" · ") }
}

/// Folded "Ограничения" section: "случайно · без повтора · приоритет 5".
pub fn limits_summary(r: &InsertionRule) -> String {
    let mut parts: Vec<String> = vec![if r.select == lvx_core::rules::SelectMode::Random { "случайно" } else { "по очереди" }.into()];
    if r.no_repeat {
        parts.push("без повтора подряд".into());
    }
    if r.probability < 1.0 {
        parts.push(format!("вероятность {}%", (r.probability * 100.0).round()));
    }
    if r.priority != 0 {
        parts.push(format!("приоритет {}", r.priority));
    }
    if let Some(g) = r.group.as_ref().filter(|g| !g.is_empty()) {
        parts.push(format!("группа {g}"));
    }
    if r.optional {
        parts.push("можно пропустить".into());
    }
    if r.skip_on_manual {
        parts.push("не в ручном режиме".into());
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use lvx_core::rules::SelectMode;

    fn rule(id: &str, trigger: Trigger, priority: i32) -> InsertionRule {
        InsertionRule {
            time_conflict: Default::default(),
            id: id.into(),
            name: id.into(),
            enabled: true,
            trigger,
            action: InsertAction::Jingle { category: Some("idents".into()), items: vec![] },
            conditions: Default::default(),
            select: SelectMode::Random,
            probability: 1.0,
            no_repeat: true,
            priority,
            group: None,
            optional: true,
            skip_on_manual: true,
        }
    }

    #[test]
    fn detects_conflicts_and_respects_groups() {
        let mut set = RuleSet::default();
        set.rules.push(rule("a", Trigger::BlockStart, 0));
        set.rules.push(rule("b", Trigger::BlockStart, 0));
        for r in &mut set.rules {
            r.action = InsertAction::Media { items: vec!["m".into()] };
        }
        let cats: HashSet<String> = ["idents".to_string()].into();
        assert_eq!(problems(&set, 0, &cats).len(), 1);
        set.rules[0].group = Some("g".into());
        set.rules[1].group = Some("g".into());
        assert!(problems(&set, 0, &cats).is_empty());
        assert!(dependencies(&set, 0)[0].contains("b"));
    }

    #[test]
    fn equal_jingle_rules_take_turns_instead_of_a_conflict() {
        let mut set = RuleSet::default();
        set.rules.push(rule("a", Trigger::EveryNItems { n: 1 }, 0));
        set.rules.push(rule("b", Trigger::EveryNItems { n: 3 }, 0));
        assert!(problems(&set, 0, &HashSet::new()).is_empty());
        assert_eq!(badge(&set, 0), "по очереди");
        assert_eq!(queue_note(&set, 0), "Чередуется с: «b». Между передачами выходит одна заставка.");
        set.rules[1].enabled = false;
        assert_eq!((badge(&set, 0).as_str(), badge(&set, 1).as_str()), ("P0", "выключено"));
        assert_eq!(queue_note(&set, 0), "");
        // cuts in at its time whatever the others do
        set.rules[1].enabled = true;
        set.rules[1].trigger = Trigger::Hourly { minute: 0, second: 0 };
        set.rules[1].time_conflict = TimeConflict::Truncate;
        assert_eq!(queue_note(&set, 0), "");
    }

    #[test]
    fn warns_when_a_jingle_never_gets_its_turn() {
        let mut set = RuleSet::default();
        set.rules.push(rule("rare", Trigger::EveryNItems { n: 4 }, 0));
        set.rules.push(rule("often", Trigger::EveryNItems { n: 2 }, 5));
        assert!(never_airs(&set, 0) && !never_airs(&set, 1));
        assert!(queue_note(&set, 0).starts_with("Не выйдет в эфир"));
        set.rules[0].trigger = Trigger::EveryNItems { n: 3 };
        assert!(!never_airs(&set, 0), "fires alone after the third");
        set.rules[0].trigger = Trigger::EveryNItems { n: 4 };
        set.rules[1].probability = 0.5;
        assert!(!never_airs(&set, 0));
        assert!(yields(&set, 0));
    }

    #[test]
    fn a_lower_priority_is_explained_even_when_the_others_have_conditions() {
        let mut set = RuleSet::default();
        set.rules.push(rule("emk", Trigger::EveryNItems { n: 2 }, 0));
        set.rules.push(rule("ess", Trigger::EveryNItems { n: 2 }, 1));
        set.rules.push(rule("tnt", Trigger::EveryNItems { n: 1 }, 1));
        for r in &mut set.rules[1..] {
            r.conditions.exclude_categories = vec!["filler".into()];
        }
        assert_eq!([0, 1, 2].map(|i| badge(&set, i)), ["уступает", "по очереди", "по очереди"]);
        assert_eq!(
            queue_note(&set, 0),
            "Выйдет, только если другие правила промолчат: приоритет выше у «ess», «tnt». Чтобы правила чередовались, поставьте приоритет 1."
        );
        set.rules[0].priority = 1;
        assert_eq!([0, 1, 2].map(|i| badge(&set, i)), ["по очереди"; 3]);
        assert!(queue_note(&set, 0).starts_with("Чередуется с: «ess», «tnt»."));
    }

    #[test]
    fn detects_broken_references() {
        let mut set = RuleSet::default();
        let mut r = rule("a", Trigger::EveryNItems { n: 0 }, 0);
        r.action = InsertAction::AdBreak { ad_break: "nope".into() };
        set.rules.push(r);
        let p = problems(&set, 0, &HashSet::new());
        assert_eq!(p.len(), 2);
        assert_eq!(new_id(&set, "rule"), "rule-2");
    }

    #[test]
    fn summaries_of_folded_sections() {
        let mut r = rule("a", Trigger::BlockStart, 0);
        assert_eq!(conditions_summary(&r.conditions), "без ограничений");
        r.conditions.kinds = vec![crate::fmt::KINDS[0]];
        r.conditions.categories = vec!["news".into()];
        r.conditions.weekdays = vec![2, 1];
        r.conditions.blocks = vec!["b".into()];
        assert_eq!(conditions_summary(&r.conditions), "передачи · только news · Пн, Вт · ещё фильтров: 1");
        r.optional = false;
        r.skip_on_manual = false;
        r.priority = 5;
        assert_eq!(limits_summary(&r), "случайно · без повтора подряд · приоритет 5");
    }
}
