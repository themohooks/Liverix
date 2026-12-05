//! Folders on a remote server: a small browser over `/fs/list` used instead
//! of the system folder dialog (whose paths would be this computer's).

use serde_json::{Value, json};
use slint::ComponentHandle;

use super::{Ctx, vec_model, with};
use crate::net::Msg;
use crate::net::api::enc;
use crate::shell::{AppWindow, ServerEntry, ServerFiles};

type OnPick = Box<dyn FnOnce(&mut Ctx, String)>;

#[derive(Default)]
pub struct ServerFilesState {
    on_pick: Option<OnPick>,
    path: String,
    parent: Option<String>,
    /// Full paths of the shown entries (folders only can be entered).
    paths: Vec<(String, bool)>,
}

pub fn connect(ui: &AppWindow) {
    let g = ui.global::<ServerFiles>();
    g.on_enter(|i| {
        with(move |c| {
            if let Some((p, true)) = c.sfb.paths.get(i as usize).cloned() {
                load(c, p);
            }
        })
    });
    g.on_up(|| {
        with(|c| {
            let to = c.sfb.parent.clone().unwrap_or_default();
            load(c, to);
        })
    });
    g.on_choose(|| {
        with(|c| {
            let path = c.sfb.path.clone();
            if path.is_empty() {
                return;
            }
            if let Some(ui) = c.window() {
                ui.global::<ServerFiles>().set_open(false);
            }
            if let Some(f) = c.sfb.on_pick.take() {
                f(c, path);
            }
        })
    });
    g.on_create_folder(|| {
        with(|c| {
            let Some(ui) = c.window() else { return };
            let name = ui.global::<ServerFiles>().get_new_folder().trim().to_string();
            if name.is_empty() || c.sfb.path.is_empty() {
                return;
            }
            ui.global::<ServerFiles>().set_new_folder("".into());
            let parent = c.sfb.path.clone();
            c.worker.spawn(move |api| {
                let r = api.post("/fs/mkdir", &json!({ "parent": parent, "name": name }));
                Ok(Msg::Apply(Box::new(move |c| match r {
                    Ok(v) => load(c, v["path"].as_str().unwrap_or_default().to_string()),
                    Err(e) => error(c, &e),
                })))
            });
        })
    });
}

/// Ask for a folder on the server; `start` is shown first (if it can be
/// browsed), then `on_pick` gets the chosen folder.
pub fn pick(c: &mut Ctx, title: &str, start: &str, on_pick: impl FnOnce(&mut Ctx, String) + 'static) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<ServerFiles>();
    g.set_title(title.into());
    g.set_error("".into());
    g.set_new_folder("".into());
    g.set_entries(vec_model(Vec::new()));
    g.set_open(true);
    c.sfb.on_pick = Some(Box::new(on_pick));
    load(c, start.to_string());
}

fn error(c: &mut Ctx, e: &str) {
    if let Some(ui) = c.window() {
        let g = ui.global::<ServerFiles>();
        g.set_loading(false);
        g.set_error(e.into());
    }
}

fn load(c: &mut Ctx, path: String) {
    if let Some(ui) = c.window() {
        ui.global::<ServerFiles>().set_loading(true);
    }
    c.worker.spawn(move |api| {
        let first = api.get::<Value>(&format!("/fs/list?path={}", enc(&path)));
        // a start folder outside the roots (or gone): show the roots
        let r = match first {
            Err(_) if !path.is_empty() => api.get::<Value>("/fs/list?path="),
            r => r,
        };
        Ok(Msg::Apply(Box::new(move |c| match r {
            Ok(v) => show(c, &v),
            Err(e) => error(c, &e),
        })))
    });
}

fn show(c: &mut Ctx, v: &Value) {
    let Some(ui) = c.window() else { return };
    c.sfb.path = v["path"].as_str().unwrap_or_default().to_string();
    c.sfb.parent = v["parent"].as_str().map(str::to_string);
    let list = v["entries"].as_array().cloned().unwrap_or_default();
    c.sfb.paths = list.iter().map(|e| (e["path"].as_str().unwrap_or_default().to_string(), e["dir"].as_bool().unwrap_or(false))).collect();
    let rows: Vec<ServerEntry> = list
        .iter()
        .map(|e| {
            let dir = e["dir"].as_bool().unwrap_or(false);
            ServerEntry {
                name: e["name"].as_str().unwrap_or_default().into(),
                dir,
                info: if dir { "".into() } else { crate::fmt::bytes(e["size"].as_u64().unwrap_or(0)).into() },
            }
        })
        .collect();
    let g = ui.global::<ServerFiles>();
    g.set_path(c.sfb.path.clone().into());
    g.set_can_up(!c.sfb.path.is_empty());
    g.set_entries(vec_model(rows));
    g.set_error("".into());
    g.set_loading(false);
}
