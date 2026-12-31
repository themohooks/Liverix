//! Library categories panel: the user's categories with their icons and
//! those typed on items, with counts; a click filters the list, the dialog
//! creates, renames (items follow), changes the icon or deletes.

use serde_json::json;
use slint::{ComponentHandle, SharedString};

use lvx_core::media::{Category, Library};

use super::{Ctx, vec_model, with};
use crate::net::Msg;
use crate::shell::{AppWindow, CategoryRow, Lib};

pub fn connect(ui: &AppWindow) {
    let g = ui.global::<Lib>();
    g.on_select_category(|name| {
        with(move |c| {
            let Some(ui) = c.window() else { return };
            let g = ui.global::<Lib>();
            // index 0 is "all categories"; clicking the chosen one clears it
            let i = c.lib.categories.iter().position(|n| *n == name.as_str()).map(|i| i as i32 + 1).unwrap_or(0);
            g.set_category_index(if g.get_category_index() == i { 0 } else { i });
            super::library::refresh(c);
        })
    });
    g.on_cat_new(|| {
        with(|c| {
            let Some(ui) = c.window() else { return };
            let g = ui.global::<Lib>();
            g.set_cat_name(SharedString::new());
            g.set_cat_icon(SharedString::new());
            g.set_cat_error(SharedString::new());
            g.set_cat_editing(SharedString::new());
            g.set_cat_count(0);
            g.set_cat_dialog("new".into());
        })
    });
    g.on_cat_edit(|name| {
        with(move |c| {
            let Some(ui) = c.window() else { return };
            let g = ui.global::<Lib>();
            g.set_cat_name(name.clone());
            g.set_cat_icon(icon_of(c, &name).into());
            g.set_cat_error(SharedString::new());
            g.set_cat_count(count(c, &name) as i32);
            g.set_cat_editing(name);
            g.set_cat_dialog("edit".into());
        })
    });
    g.on_cat_save(|| with(save));
    g.on_cat_delete(|| with(delete));
}

/// Fetch the categories with their icons.
pub fn load(c: &Ctx) {
    let ch = c.model.ch();
    c.worker.spawn(move |api| {
        // an older server has no categories of its own: those of items only
        let list: Vec<Category> = api.get(&format!("/channels/{ch}/media/categories")).unwrap_or_default();
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            c.lib.own_categories = list;
            super::library::refresh(c);
        })))
    });
}

fn all(c: &Ctx) -> Vec<Category> {
    let mut lib = Library::new(c.model.library.clone());
    lib.categories = c.lib.own_categories.clone();
    lib.all_categories()
}

/// Every category name, as the filter lists them.
pub fn names(c: &Ctx) -> Vec<String> {
    all(c).into_iter().map(|k| k.name).collect()
}

pub(super) fn icon_of(c: &Ctx, name: &str) -> String {
    c.lib.own_categories.iter().find(|k| k.name == name).map(|k| k.icon.clone()).unwrap_or_default()
}

fn count(c: &Ctx, name: &str) -> usize {
    c.model.library.iter().filter(|m| m.category.as_deref().map(str::trim) == Some(name)).count()
}

/// Push the panel rows.
pub fn show(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let rows: Vec<CategoryRow> =
        all(c).into_iter().map(|k| CategoryRow { count: count(c, &k.name) as i32, name: k.name.into(), icon: k.icon.into() }).collect();
    ui.global::<Lib>().set_cat_rows(vec_model(rows));
}

fn post(c: &mut Ctx, bodies: Vec<serde_json::Value>, select: Option<String>) {
    let ch = c.model.ch();
    c.worker.spawn(move |api| {
        let url = format!("/channels/{ch}/media/categories");
        let mut list = Vec::new();
        for b in &bodies {
            list = serde_json::from_value(api.post(&url, b)?).unwrap_or_default();
        }
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            c.lib.own_categories = list;
            // renamed or deleted: the items changed too
            c.load_all();
            if let (Some(name), Some(ui)) = (select, c.window()) {
                let i = names(c).iter().position(|n| *n == name).map(|i| i as i32 + 1).unwrap_or(0);
                ui.global::<Lib>().set_category_index(i);
            }
        })))
    });
}

fn save(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Lib>();
    let name = g.get_cat_name().split_whitespace().collect::<Vec<_>>().join(" ");
    let icon = g.get_cat_icon().to_string();
    let old = g.get_cat_editing().to_string();
    if name.is_empty() {
        g.set_cat_error("Введите название".into());
        return;
    }
    let exists = names(c).iter().any(|n| n.to_lowercase() == name.to_lowercase());
    let renamed = !old.is_empty() && old != name;
    if (old.is_empty() || renamed) && exists && old.to_lowercase() != name.to_lowercase() {
        if old.is_empty() {
            g.set_cat_error("Такая категория уже есть".into());
            return;
        }
        // renaming onto an existing category merges them: ask first
        let n = count(c, &old);
        let (old2, name2, icon2) = (old.clone(), name.clone(), icon.clone());
        c.ask(
            &format!("Объединить с «{name}»?"),
            &format!("Категория «{name}» уже есть. Ролики из «{old}» ({n}) перейдут в неё."),
            "Объединить",
            move |c| {
                if let Some(ui) = c.window() {
                    ui.global::<Lib>().set_cat_dialog(SharedString::new());
                }
                let bodies =
                    vec![json!({ "op": "rename", "name": old2, "to": name2 }), json!({ "op": "icon", "name": name2, "icon": icon2 })];
                post(c, bodies, Some(name2));
            },
        );
        return;
    }
    g.set_cat_error(SharedString::new());
    g.set_cat_dialog(SharedString::new());
    let bodies = if old.is_empty() {
        vec![json!({ "op": "create", "name": name, "icon": icon })]
    } else if renamed {
        vec![json!({ "op": "rename", "name": old, "to": name }), json!({ "op": "icon", "name": name, "icon": icon })]
    } else {
        vec![json!({ "op": "icon", "name": name, "icon": icon })]
    };
    post(c, bodies, None);
}

fn delete(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let name = ui.global::<Lib>().get_cat_editing().to_string();
    if name.is_empty() {
        return;
    }
    let n = count(c, &name);
    let text = if n > 0 {
        format!("У роликов категории ({n}) категория будет снята. Сами ролики не удаляются.")
    } else {
        "В категории нет роликов.".to_string()
    };
    c.ask(&format!("Удалить категорию «{name}»?"), &text, "Удалить", move |c| {
        if let Some(ui) = c.window() {
            let g = ui.global::<Lib>();
            g.set_cat_dialog(SharedString::new());
            g.set_category_index(0);
        }
        post(c, vec![json!({ "op": "delete", "name": name })], None);
    });
}
