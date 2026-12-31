//! Library folders: the tree beside the media list, selecting a folder
//! (filters the list), new / rename / delete, and the folder list used by
//! selects (import, edit sheet, "move to folder"); folder icons, and browsing:
//! the path to the open folder, and its subfolders and "up" as entries in
//! front of the media list.

use std::collections::BTreeMap;

use serde_json::json;
use slint::{ComponentHandle, SharedString};

use lvx_core::media::Library;
use lvx_core::media::folders::normalize;

use super::{Ctx, vec_model, with};
use crate::net::Msg;
use crate::shell::{AppWindow, Crumb, FolderRow, Lib, MediaRow};

pub fn connect(ui: &AppWindow) {
    let g = ui.global::<Lib>();
    g.on_select_folder(|path| {
        with(move |c| {
            if let Some(ui) = c.window() {
                ui.global::<Lib>().set_folder(path);
            }
            super::library::refresh(c);
        })
    });
    g.on_folder_up(|| {
        with(|c| {
            let Some(ui) = c.window() else { return };
            let g = ui.global::<Lib>();
            let cur = g.get_folder().to_string();
            g.set_folder(cur.rsplit_once('/').map(|(p, _)| p).unwrap_or_default().into());
            super::library::refresh(c);
        })
    });
    g.on_folder_save(|| with(save));
    g.on_folder_delete(|| with(delete));
    g.on_folder_action(|path, action| {
        with(move |c| {
            let Some(ui) = c.window() else { return };
            let g = ui.global::<Lib>();
            let path = path.to_string();
            match action.as_str() {
                "delete" => delete_path(c, path),
                "open" => {
                    g.set_folder(path.into());
                    super::library::refresh(c);
                }
                "new" | "rename" => {
                    let rename = action == "rename";
                    g.set_folder(path.clone().into());
                    g.set_f_name(if rename { path.as_str().into() } else { SharedString::new() });
                    g.set_f_icon(if rename {
                        c.lib.folder_icons.get(&path).map(String::as_str).unwrap_or_default().into()
                    } else {
                        SharedString::new()
                    });
                    g.set_f_error(SharedString::new());
                    g.set_folder_dialog(action);
                    super::library::refresh(c);
                }
                _ => {}
            }
        })
    });
}

/// Fetch the explicit folders (empty ones are only known to the server)
/// and the folder icons.
pub fn load(c: &Ctx) {
    let ch = c.model.ch();
    c.worker.spawn(move |api| {
        let list: Vec<String> = api.get(&format!("/channels/{ch}/media/folders"))?;
        // an older server has no icons: plain folders then
        let icons: BTreeMap<String, String> = api.get(&format!("/channels/{ch}/media/folder-icons")).unwrap_or_default();
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            c.lib.folders = list;
            c.lib.folder_icons = icons;
            super::library::refresh(c);
        })))
    });
}

/// Every folder (explicit and used by items), sorted with parents first.
pub fn all(c: &Ctx) -> Vec<String> {
    let mut lib = Library::new(c.model.library.clone());
    lib.folders = c.lib.folders.clone();
    lib.all_folders()
}

/// Folder path behind an index of `folder-options` (0 = top level).
pub fn option_path(c: &Ctx, index: i32) -> String {
    usize::try_from(index - 1).ok().and_then(|i| all(c).get(i).cloned()).unwrap_or_default()
}

/// Index of `folder` in `folder-options`.
pub fn option_index(c: &Ctx, folder: &str) -> i32 {
    all(c).iter().position(|f| f == folder).map(|i| i as i32 + 1).unwrap_or(0)
}

/// Push the tree and the select options.
pub fn show(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Lib>();
    let folders = all(c);
    let count = |f: &str| {
        c.model.library.iter().filter(|m| m.folder == f || m.folder.strip_prefix(f).is_some_and(|r| r.starts_with('/'))).count() as i32
    };
    let row = |f: &String| FolderRow {
        path: f.as_str().into(),
        name: f.rsplit('/').next().unwrap_or(f).into(),
        depth: f.matches('/').count() as i32,
        count: count(f),
        icon: c.lib.folder_icons.get(f).map(String::as_str).unwrap_or_default().into(),
        folders: folders.iter().filter(|s| parent(s) == f.as_str()).count() as i32,
    };
    let rows: Vec<FolderRow> = folders.iter().map(row).collect();
    g.set_folders(vec_model(rows));
    g.set_items_total(c.model.library.len() as i32);
    let mut options = vec![SharedString::from("Без папки (верхний уровень)")];
    options.extend(folders.iter().map(|f| SharedString::from(f.as_str())));
    g.set_folder_options(vec_model(options));
    // the selected folder may have been renamed or deleted elsewhere
    let cur = g.get_folder().to_string();
    let cur = if !cur.is_empty() && !folders.contains(&cur) {
        g.set_folder(SharedString::new());
        String::new()
    } else {
        cur
    };
    g.set_folder_icon(c.lib.folder_icons.get(&cur).map(String::as_str).unwrap_or_default().into());
    g.set_subfolders(vec_model(folders.iter().filter(|f| parent(f) == cur).map(row).collect()));
    g.set_crumbs(vec_model(crumbs(&cur)));
    // new imports go to the folder being looked at
    if !g.get_import_open() {
        g.set_import_folder(option_index(c, &g.get_folder()));
    }
}

/// Entries in front of the media list while browsing `folder`: "Подняться
/// выше" (not at the top) and, with `subfolders`, its subfolders by name.
pub(super) fn entries(c: &Ctx, folder: &str, subfolders: bool) -> Vec<MediaRow> {
    let folders = all(c);
    // the folder may have been renamed or deleted elsewhere
    let folder = if folders.iter().any(|f| f == folder) { folder } else { "" };
    let mut out = Vec::new();
    if !folder.is_empty() {
        let up = parent(folder);
        out.push(MediaRow {
            row: -1,
            up: true,
            dir: up.into(),
            title: "Подняться выше".into(),
            dir_meta: if up.is_empty() { "Вся медиатека".into() } else { up.into() },
            ..Default::default()
        });
    }
    if !subfolders {
        return out;
    }
    let mut subs: Vec<&String> = folders.iter().filter(|f| parent(f) == folder).collect();
    subs.sort_by_key(|f| f.to_lowercase());
    for f in subs {
        let items = c
            .model
            .library
            .iter()
            .filter(|m| m.folder == *f || m.folder.strip_prefix(f.as_str()).is_some_and(|r| r.starts_with('/')))
            .count();
        let inner = folders.iter().filter(|s| parent(s) == f.as_str()).count();
        let mut meta = Vec::new();
        if inner > 0 {
            meta.push(plural(inner, "папка", "папки", "папок"));
        }
        meta.push(plural(items, "материал", "материала", "материалов"));
        out.push(MediaRow {
            row: -1,
            dir: f.as_str().into(),
            title: f.rsplit('/').next().unwrap_or(f).into(),
            dir_icon: c.lib.folder_icons.get(f).map(String::as_str).unwrap_or_default().into(),
            dir_meta: meta.join(" · ").into(),
            ..Default::default()
        });
    }
    out
}

/// "1 папка", "3 папки", "12 папок".
fn plural(n: usize, one: &str, few: &str, many: &str) -> String {
    let word = match (n % 10, n % 100) {
        (1, r) if r != 11 => one,
        (2..=4, r) if !(12..=14).contains(&r) => few,
        _ => many,
    };
    format!("{n} {word}")
}

/// Parent path of a folder ("" for the top level).
fn parent(path: &str) -> &str {
    path.rsplit_once('/').map(|(p, _)| p).unwrap_or_default()
}

/// The path to `folder` step by step, from the whole library.
fn crumbs(folder: &str) -> Vec<Crumb> {
    let mut out = vec![Crumb { path: SharedString::new(), name: "Вся медиатека".into() }];
    let mut path = String::new();
    for part in folder.split('/').filter(|p| !p.is_empty()) {
        if !path.is_empty() {
            path.push('/');
        }
        path.push_str(part);
        out.push(Crumb { path: path.as_str().into(), name: part.into() });
    }
    out
}

fn save(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Lib>();
    let name = normalize(&g.get_f_name());
    if name.is_empty() {
        g.set_f_error("Введите имя".into());
        return;
    }
    let cur = g.get_folder().to_string();
    let (body, target) = if g.get_folder_dialog() == "new" {
        let path = if cur.is_empty() { name } else { format!("{cur}/{name}") };
        (json!({ "op": "create", "path": path }), path)
    } else {
        (json!({ "op": "rename", "path": cur, "to": name }), name)
    };
    let icon = g.get_f_icon().to_string();
    let old_icon = if g.get_folder_dialog() == "new" { String::new() } else { c.lib.folder_icons.get(&cur).cloned().unwrap_or_default() };
    g.set_f_error(SharedString::new());
    g.set_folder_dialog(SharedString::new());
    let ch = c.model.ch();
    c.worker.spawn(move |api| {
        let url = format!("/channels/{ch}/media/folders");
        let mut list: Vec<String> = serde_json::from_value(api.post(&url, &body)?).unwrap_or_default();
        if icon != old_icon {
            let body = json!({ "op": "icon", "path": target, "icon": icon });
            list = serde_json::from_value(api.post(&url, &body)?).unwrap_or_default();
        }
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            c.lib.folders = list;
            if let Some(ui) = c.window() {
                ui.global::<Lib>().set_folder(target.into());
            }
            c.load_all();
        })))
    });
}

fn delete(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let cur = ui.global::<Lib>().get_folder().to_string();
    delete_path(c, cur);
}

fn delete_path(c: &mut Ctx, cur: String) {
    if cur.is_empty() {
        return;
    }
    c.ask(
        &format!("Удалить папку «{cur}»?"),
        "Ролики и вложенные папки перейдут на уровень выше. Файлы и элементы медиатеки не удаляются.",
        "Удалить папку",
        move |c| {
            let ch = c.model.ch();
            let parent = cur.rsplit_once('/').map(|(a, _)| a.to_string()).unwrap_or_default();
            c.worker.spawn(move |api| {
                let body = json!({ "op": "delete", "path": cur });
                let list: Vec<String> =
                    serde_json::from_value(api.post(&format!("/channels/{ch}/media/folders"), &body)?).unwrap_or_default();
                Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
                    c.lib.folders = list;
                    if let Some(ui) = c.window() {
                        let g = ui.global::<Lib>();
                        let current = g.get_folder();
                        if current == cur || current.strip_prefix(&cur).is_some_and(|tail| tail.starts_with('/')) {
                            g.set_folder(parent.into());
                        }
                    }
                    c.load_all();
                })))
            });
        },
    );
}

#[cfg(test)]
mod tests {
    use super::plural;

    #[test]
    fn counts_agree_with_the_word() {
        let p = |n| plural(n, "папка", "папки", "папок");
        assert_eq!(p(1), "1 папка");
        assert_eq!(p(3), "3 папки");
        assert_eq!(p(5), "5 папок");
        assert_eq!(p(11), "11 папок");
        assert_eq!(p(12), "12 папок");
        assert_eq!(p(21), "21 папка");
        assert_eq!(p(104), "104 папки");
    }
}
