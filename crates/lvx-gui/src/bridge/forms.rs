use super::{Ctx, vec_model};
use crate::shell::{AppWindow, FormChoices, PickOption};
use lvx_core::schedule::ScheduleSet;
use slint::{ComponentHandle, Model, ModelRc, SharedString};

fn label(value: &str) -> &str {
    match value {
        "news" => "Новости",
        "movies" => "Фильмы",
        "ads" => "Реклама",
        "music" => "Музыка",
        "jingles" => "Заставки",
        "promo" => "Анонсы",
        "idents" => "Заставки",
        "commercials" => "Реклама",
        "promos" => "Анонсы",
        "filler" => "Заполнение",
        "backgrounds" => "Фоны",
        "maintenance" => "Настроечные таблицы",
        "" => "Без категории",
        _ => value,
    }
}

pub fn connect(ui: &AppWindow) {
    ui.global::<crate::shell::ClockInput>().on_parse(|value| {
        use chrono::Timelike;
        let parsed = ["%H:%M", "%H:%M:%S"].iter().find_map(|fmt| chrono::NaiveTime::parse_from_str(value.trim(), fmt).ok());
        crate::shell::ClockTime { hour: parsed.map_or(-1, |t| t.hour() as i32), minute: parsed.map_or(-1, |t| t.minute() as i32) }
    });
    let g = ui.global::<FormChoices>();
    g.on_slug(|s| crate::logic::slug::slug(&s).into());
    let weak = ui.as_weak();
    g.on_category_index(move |s| {
        weak.upgrade().and_then(|ui| ui.global::<FormChoices>().get_category_values().iter().position(|v| v == s)).map_or(-1, |i| i as i32)
    });
    g.on_category_labels(|s| s.split(',').map(str::trim).filter(|v| !v.is_empty()).map(label).collect::<Vec<_>>().join(", ").into());
    g.on_toggle_category(|s, v| {
        let mut selected: Vec<String> = s.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect();
        if v.is_empty() {
            selected.clear();
        } else if selected.iter().any(|s| s == v.as_str()) {
            selected.retain(|s| s != v.as_str());
        } else {
            selected.push(v.to_string());
        }
        selected.join(", ").into()
    });
    g.on_pick_labels(|options, ids| {
        let options: Vec<PickOption> = options.iter().collect();
        let name = |id: &str| options.iter().find(|o| same(&o.id, id)).map_or(id.to_string(), |o| o.title.to_string());
        ids_of(&ids).map(name).collect::<Vec<_>>().join(", ").into()
    });
    g.on_pick_missing(|options, ids| {
        let options: Vec<PickOption> = options.iter().collect();
        missing(&options, &ids).join(", ").into()
    });
    g.on_pick_has(|ids, id| ids_of(&ids).any(|x| same(x, &id)));
    g.on_pick_toggle(|ids, id| toggle(&ids, &id).into());
    g.on_pick_rows(|options, ids, search| vec_model(pick_rows(&options.iter().collect::<Vec<_>>(), &ids, &search)));
}

/// The ids of a "a, b" field.
fn ids_of(ids: &str) -> impl Iterator<Item = &str> {
    ids.split(',').map(str::trim).filter(|s| !s.is_empty())
}

/// Rule conditions compare ids this way.
fn same(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

fn toggle(ids: &str, id: &str) -> String {
    let mut list: Vec<&str> = ids_of(ids).collect();
    let before = list.len();
    list.retain(|x| !same(x, id));
    if list.len() == before {
        list.push(id);
    }
    list.join(", ")
}

/// Ids that are not in the list; none while the list has not arrived.
fn missing<'a>(options: &[PickOption], ids: &'a str) -> Vec<&'a str> {
    if options.is_empty() {
        return vec![];
    }
    ids_of(ids).filter(|id| !options.iter().any(|o| same(&o.id, id))).collect()
}

/// Rows of an open dropdown: missing ids, the ticked entries, the rest; with
/// a search only what matches it by name, id or note.
fn pick_rows(options: &[PickOption], ids: &str, search: &str) -> Vec<PickOption> {
    let lost = ids_of(ids).filter(|id| !options.iter().any(|o| same(&o.id, id))).map(|id| PickOption {
        id: id.into(),
        title: id.into(),
        note: "не найдено".into(),
        missing: true,
    });
    let (ticked, rest): (Vec<_>, Vec<_>) = options.iter().cloned().partition(|o| ids_of(ids).any(|id| same(id, &o.id)));
    let search = search.trim().to_lowercase();
    lost.chain(ticked)
        .chain(rest)
        .filter(|o| search.is_empty() || [&o.title, &o.id, &o.note].iter().any(|v| v.to_lowercase().contains(&search)))
        .collect()
}

/// An entry called by its name, or by its id when it has none.
fn option(id: &str, name: &str, note: String) -> PickOption {
    let title = if name.trim().is_empty() { id } else { name };
    PickOption { id: id.into(), title: title.into(), note: note.into(), missing: false }
}

/// Blocks of every schedule. A block repeated in several day templates is one
/// entry: conditions compare only the id.
fn block_options(set: &ScheduleSet) -> Vec<PickOption> {
    let mut out: Vec<PickOption> = vec![];
    for b in set.schedules.iter().flat_map(|s| &s.templates).flat_map(|t| &t.blocks) {
        if !b.id.is_empty() && !out.iter().any(|o| same(&o.id, &b.id)) {
            let start = b.start.map(|t| format!("{} · ", t.format("%H:%M"))).unwrap_or_default();
            out.push(option(&b.id, &b.title, format!("{start}{}", b.id)));
        }
    }
    out
}

/// Replace the list only when it changed: an open form is not redrawn.
fn set_options(old: ModelRc<PickOption>, new: Vec<PickOption>, set: impl FnOnce(ModelRc<PickOption>)) {
    if !old.iter().eq(new.iter().cloned()) {
        set(vec_model(new));
    }
}

fn refresh_options(c: &Ctx, g: &FormChoices) {
    let playlists = c.model.playlists.iter().map(|p| option(&p.id, &p.name, p.id.clone())).collect();
    set_options(g.get_playlists(), playlists, |m| g.set_playlists(m));
    set_options(g.get_blocks(), block_options(&c.model.schedules), |m| g.set_blocks(m));
    let media = c.model.library.iter().map(|m| option(&m.id, &m.title, m.id.clone())).collect();
    set_options(g.get_media(), media, |m| g.set_media(m));
}

fn collect_categories(value: &serde_json::Value, into: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(object) => {
            for (key, value) in object {
                if key.contains("categor") {
                    if let Some(s) = value.as_str().filter(|s| !s.is_empty()) {
                        into.push(s.to_string());
                    }
                    if let Some(list) = value.as_array() {
                        into.extend(list.iter().filter_map(|v| v.as_str()).map(str::to_string));
                    }
                }
                collect_categories(value, into);
            }
        }
        serde_json::Value::Array(list) => {
            for value in list {
                collect_categories(value, into);
            }
        }
        _ => {}
    }
}

pub fn refresh(c: &Ctx) {
    let Some(ui) = c.window() else { return };
    refresh_options(c, &ui.global::<FormChoices>());
    let mut values: Vec<String> =
        ["news", "idents", "commercials", "promos", "filler", "backgrounds", "maintenance"].map(str::to_string).to_vec();
    values.extend(c.lib.own_categories.iter().map(|cat| cat.name.clone()));
    values.extend(c.model.library.iter().filter_map(|m| m.category.clone()));
    if let Ok(value) = serde_json::to_value((&c.model.rules, &c.model.graphics, &c.model.schedules)) {
        collect_categories(&value, &mut values);
    }
    values.retain(|s| !s.is_empty());
    values.sort();
    values.dedup();
    values.insert(0, String::new());
    let mut labels: Vec<SharedString> = values.iter().map(|v| label(v).into()).collect();
    labels.push("Новая категория…".into());
    values.push(String::new());
    let g = ui.global::<FormChoices>();
    g.set_category_icons(vec_model(values.iter().map(|name| super::categories::icon_of(c, name).into()).collect()));
    if g.get_category_values().iter().map(|s| s.to_string()).collect::<Vec<_>>() == values {
        return;
    }
    g.set_category_values(vec_model(values.into_iter().map(Into::into).collect()));
    g.set_categories(vec_model(labels));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list() -> Vec<PickOption> {
        vec![option("main", "Основной", "main".into()), option("night", "Ночь", "night".into()), option("spare", "", "spare".into())]
    }

    fn ids(rows: &[PickOption]) -> Vec<&str> {
        rows.iter().map(|o| o.id.as_str()).collect()
    }

    #[test]
    fn toggling_adds_and_removes_an_id_whatever_its_case() {
        assert_eq!(toggle("", "main"), "main");
        assert_eq!(toggle("main", "night"), "main, night");
        assert_eq!(toggle("Main, night", "main"), "night");
    }

    #[test]
    fn a_name_typed_by_hand_is_listed_as_missing() {
        // the old text field took anything; conditions compare ids only
        assert_eq!(missing(&list(), "Основной, night"), ["Основной"]);
        let rows = pick_rows(&list(), "Основной, night", "");
        assert_eq!(ids(&rows), ["Основной", "night", "main", "spare"]);
        assert!(rows[0].missing && !rows[1].missing);
    }

    #[test]
    fn nothing_is_missing_until_the_list_arrives() {
        assert!(missing(&[], "main").is_empty());
    }

    #[test]
    fn search_looks_at_names_and_ids() {
        assert_eq!(ids(&pick_rows(&list(), "", "ОСНОВ")), ["main"]);
        assert_eq!(ids(&pick_rows(&list(), "", "nig")), ["night"]);
        assert_eq!(list()[2].title, "spare");
    }

    #[test]
    fn a_block_of_several_templates_is_listed_once() {
        let set: ScheduleSet = serde_json::from_value(serde_json::json!({"schedules": [{"id": "s", "templates": [
            {"id": "mon", "blocks": [{"id": "news", "title": "Новости", "start": "09:00:00", "source": {"type": "playlist", "playlist": "main"}}]},
            {"id": "tue", "blocks": [{"id": "news", "title": "Новости", "source": {"type": "playlist", "playlist": "main"}}]}
        ]}]}))
        .unwrap();
        let blocks = block_options(&set);
        assert_eq!(ids(&blocks), ["news"]);
        assert_eq!((blocks[0].title.as_str(), blocks[0].note.as_str()), ("Новости", "09:00 · news"));
    }
}
