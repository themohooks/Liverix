//! Watched folders of the channel (`watch` in the channel settings): new
//! files there are added to the library by the server.

use slint::{ComponentHandle, SharedString};

use lvx_core::Dur;
use lvx_core::config::WatchFolder;

use super::{Ctx, folders, vec_model, with};
use crate::fmt::KINDS;
use crate::shell::{AppWindow, Lib, WatchRow};

pub fn connect(ui: &AppWindow) {
    let g = ui.global::<Lib>();
    g.on_watch_opened(|| {
        with(|c| {
            if super::sources::config(c).is_none() {
                c.toast("Настройки канала недоступны: нужна роль администратора", true);
                return;
            }
            let Some(ui) = c.window() else { return };
            ui.global::<Lib>().set_watch_open(true);
            show(c);
            form(c, None);
        })
    });
    g.on_watch_select(|i| with(move |c| form(c, usize::try_from(i).ok())));
    g.on_watch_new(|| with(|c| form(c, None)));
    g.on_watch_save(|| with(save));
    g.on_watch_delete(|| {
        with(|c| {
            let Some(i) = current(c) else { return };
            change(c, "Папка больше не отслеживается", move |w| {
                if i < w.len() {
                    w.remove(i);
                }
            });
            form(c, None);
        })
    });
    g.on_watch_toggle(|i, on| {
        with(move |c| {
            let Ok(i) = usize::try_from(i) else { return };
            change(
                c,
                if on { "Папка отслеживается" } else { "Отслеживание приостановлено" },
                move |w| {
                    if let Some(f) = w.get_mut(i) {
                        f.enabled = on;
                    }
                },
            );
        })
    });
    g.on_watch_browse(|| {
        with(|c| {
            let Some(dir) = rfd::FileDialog::new().set_title("Папка для отслеживания").pick_folder() else { return };
            if let Some(ui) = c.window() {
                ui.global::<Lib>().set_watch_path(dir.display().to_string().into());
            }
        })
    });
}

fn folders_of(c: &Ctx) -> Vec<WatchFolder> {
    super::sources::config(c).map(|cfg| cfg.watch).unwrap_or_default()
}

fn current(c: &Ctx) -> Option<usize> {
    usize::try_from(c.window()?.global::<Lib>().get_watch_index()).ok()
}

/// Edit the list and save the channel settings.
fn change(c: &mut Ctx, what: &'static str, f: impl FnOnce(&mut Vec<WatchFolder>)) {
    let Some(mut cfg) = super::sources::config(c) else {
        c.toast("Настройки канала недоступны: нужна роль администратора", true);
        return;
    };
    f(&mut cfg.watch);
    // show the result now; the reload after saving confirms it
    if let Some(v) = c.channel_config.as_mut() {
        v["watch"] = serde_json::to_value(&cfg.watch).unwrap_or_default();
    }
    show(c);
    c.save_doc("/config", cfg, what);
}

fn playlist_names(c: &Ctx) -> Vec<SharedString> {
    let mut out = vec![SharedString::from("Не добавлять")];
    out.extend(
        c.model.playlists.iter().filter(|p| p.smart.is_none()).map(|p| SharedString::from(if p.name.is_empty() { &p.id } else { &p.name })),
    );
    out
}

fn playlist_ids(c: &Ctx) -> Vec<String> {
    c.model.playlists.iter().filter(|p| p.smart.is_none()).map(|p| p.id.clone()).collect()
}

fn describe(c: &Ctx, w: &WatchFolder) -> String {
    let mut parts = vec![if w.recursive { "с вложенными" } else { "без вложенных" }.to_string()];
    if !w.folder.is_empty() {
        parts.push(format!("в «{}»", w.folder));
    }
    if let Some(cat) = w.category.as_deref().filter(|s| !s.is_empty()) {
        parts.push(format!("категория «{cat}»"));
    }
    if let Some(p) = &w.playlist {
        let name = c.model.playlists.iter().find(|x| &x.id == p).map_or(p.as_str(), |x| if x.name.is_empty() { &x.id } else { &x.name });
        parts.push(format!("в конец «{name}»"));
    }
    if !w.enabled {
        parts.push("приостановлена".into());
    }
    parts.join(" · ")
}

/// Push the list (after a config reload too).
pub fn show(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Lib>();
    if !g.get_watch_open() {
        return;
    }
    let rows: Vec<WatchRow> =
        folders_of(c).iter().map(|w| WatchRow { path: w.path.as_str().into(), meta: describe(c, w).into(), enabled: w.enabled }).collect();
    g.set_watch_rows(vec_model(rows));
    g.set_watch_playlists(vec_model(playlist_names(c)));
    g.set_watch_can_browse(c.server_is_local());
}

/// Fill the form with folder `i`, or defaults for a new one.
fn form(c: &mut Ctx, i: Option<usize>) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Lib>();
    let list = folders_of(c);
    let (idx, w) = match i.and_then(|i| list.get(i).map(|w| (i as i32, w.clone()))) {
        Some(x) => x,
        None => (-1, WatchFolder::new("")),
    };
    g.set_watch_index(idx);
    g.set_watch_path(w.path.as_str().into());
    g.set_watch_enabled(w.enabled);
    g.set_watch_recursive(w.recursive);
    g.set_watch_kind(w.kind.and_then(|k| KINDS.iter().position(|x| *x == k)).map_or(0, |p| p as i32 + 1));
    g.set_watch_category(w.category.unwrap_or_default().into());
    g.set_watch_folder(folders::option_index(c, &w.folder));
    let pl = w.playlist.as_ref().and_then(|p| playlist_ids(c).iter().position(|x| x == p)).map_or(0, |p| p as i32 + 1);
    g.set_watch_playlist(pl);
    g.set_watch_settle((w.settle.ms() / 1000).to_string().into());
}

fn save(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Lib>();
    let path = g.get_watch_path().trim().to_string();
    if path.is_empty() {
        return;
    }
    let Some(settle) = g.get_watch_settle().trim().parse::<i64>().ok().filter(|s| (0..=3600).contains(s)) else {
        c.toast("Ожидание: 0–3600 секунд", true);
        return;
    };
    let idx = current(c);
    if folders_of(c).iter().enumerate().any(|(i, w)| Some(i) != idx && same_path(&w.path, &path)) {
        c.toast("Эта папка уже отслеживается", true);
        return;
    }
    let cat = g.get_watch_category().trim().to_string();
    let w = WatchFolder {
        path,
        enabled: g.get_watch_enabled(),
        recursive: g.get_watch_recursive(),
        kind: usize::try_from(g.get_watch_kind() - 1).ok().and_then(|i| KINDS.get(i).copied()),
        category: (!cat.is_empty()).then_some(cat),
        folder: folders::option_path(c, g.get_watch_folder()),
        playlist: usize::try_from(g.get_watch_playlist() - 1).ok().and_then(|i| playlist_ids(c).get(i).cloned()),
        settle: Dur::secs(settle),
    };
    let new = idx.is_none();
    change(c, if new { "Папка добавлена" } else { "Папка изменена" }, move |list| match idx {
        Some(i) if i < list.len() => list[i] = w,
        _ => list.push(w),
    });
    if new {
        form(c, None);
    }
}

fn same_path(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.trim().replace('\\', "/").trim_end_matches('/').to_lowercase();
    norm(a) == norm(b)
}
