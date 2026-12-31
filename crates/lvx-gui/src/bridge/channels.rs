//! Channel manager: list with state and autostart, switch to a channel,
//! rename / change id, duplicate, delete.

use serde_json::{Value, json};
use slint::ComponentHandle;

use super::{Ctx, vec_model, with};
use crate::model::ChannelEntry;
use crate::net::Msg;
use crate::shell::{AppWindow, Chan, ChannelRow, OtherChannel, PlaceGroup};

pub fn connect(ui: &AppWindow) {
    let g = ui.global::<Chan>();
    g.on_opened(|| {
        with(|c| {
            reload_list(c);
            load_others(c);
        })
    });
    g.on_open_on(|place, id| {
        let place = OTHERS.with(|o| o.borrow().get(place as usize).map(|(p, _)| p.clone()));
        if let Some(place) = place {
            with(|c| {
                if let Some(ui) = c.window() {
                    ui.global::<Chan>().set_open(false);
                }
            });
            crate::shell::open_channel_on(place, id.to_string());
        }
    });
    g.on_select(|id| with(move |c| select(c, id.to_string())));
    g.on_rename(|id| with(move |c| open_form(c, "rename", id.as_str())));
    g.on_duplicate(|id| with(move |c| open_form(c, "duplicate", id.as_str())));
    g.on_validate_id(|id| with(move |c| validate(c, id.as_str())));
    g.on_save_form(|| with(save_form));
    g.on_autostart(|id, on| with(move |c| set_autostart(c, id.to_string(), on)));
    g.on_remove(|id| with(move |c| remove(c, id.to_string())));
    g.on_avatar_pick(|| with(super::avatars::pick));
    g.on_avatar_remove(|| with(super::avatars::remove));
    super::archive::connect(ui);
}

pub(super) fn select(c: &mut Ctx, id: String) {
    if c.model.channel.as_deref() != Some(&id) {
        c.model.channel = Some(id.clone());
        c.channel_selected(&id);
        super::shell::channels_changed(c);
        c.load_all();
    }
    refresh(c);
}

/// Fetch the channel list without reloading the documents of the channel.
pub(super) fn reload_list(c: &mut Ctx) {
    c.worker.spawn(|api| {
        let list: Vec<Value> = api.get("/channels")?;
        let info: Vec<ChannelEntry> = list.iter().filter_map(ChannelEntry::from_json).collect();
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            if info.iter().map(|e| &e.id).eq(c.model.channels.iter()) {
                c.model.channel_info = info;
                super::shell::channels_changed(c);
                refresh(c);
            } else {
                c.load_channels(); // channels added or removed elsewhere
            }
        })))
    });
}

thread_local! {
    /// Other places and what they answered: channels, or why not.
    static OTHERS: std::cell::RefCell<Vec<(crate::shell::OtherPlace, Result<Vec<ChannelEntry>, String>)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// Ask the other places (this computer in the background, servers signed
/// in to before) for their channels, all at once, briefly.
fn load_others(c: &mut Ctx) {
    let places = crate::shell::other_places();
    if places.is_empty() {
        OTHERS.with(|o| o.borrow_mut().clear());
        show_others(c);
        return;
    }
    c.worker.spawn(move |_| {
        let jobs: Vec<_> = places
            .into_iter()
            .map(|p| {
                std::thread::spawn(move || {
                    let api = crate::net::api::Api::new(&p.base, p.token.clone()).patient(4);
                    let r = api.get::<Vec<Value>>("/channels").map(|l| l.iter().filter_map(ChannelEntry::from_json).collect::<Vec<_>>());
                    (p, r)
                })
            })
            .collect();
        let got: Vec<_> = jobs.into_iter().filter_map(|j| j.join().ok()).collect();
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            OTHERS.with(|o| *o.borrow_mut() = got);
            show_others(c);
        })))
    });
}

fn show_others(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let groups: Vec<PlaceGroup> = OTHERS.with(|o| {
        o.borrow()
            .iter()
            .enumerate()
            // a server that is down and has nothing to show stays out of the way
            .filter(|(_, (p, r))| p.local || r.as_ref().is_ok_and(|l| !l.is_empty()))
            .map(|(i, (p, r))| PlaceGroup {
                place: i as i32,
                title: p.label.as_str().into(),
                note: match r {
                    Err(_) => "нет связи".into(),
                    Ok(l) if l.is_empty() => "каналов нет".into(),
                    Ok(_) => "".into(),
                },
                rows: vec_model(
                    r.as_ref()
                        .map(|l| {
                            l.iter()
                                .map(|e| OtherChannel {
                                    id: e.id.as_str().into(),
                                    name: e.label().into(),
                                    initial: e.initial().into(),
                                    state_text: state_label(e).into(),
                                    on_air: e.state != "stopped",
                                    mirror: if p.local { mirror_hint(e) } else { "" }.into(),
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                ),
            })
            .collect()
    });
    let g = ui.global::<Chan>();
    g.set_current_place(crate::shell::current_place().into());
    g.set_others(vec_model(groups));
}

/// A channel handed over to a server is not simply stopped here.
fn state_label(e: &ChannelEntry) -> &'static str {
    match &e.remote {
        Some(r) if r.on_air && e.state == "stopped" => "Вещает с сервера",
        _ => state_text(&e.state),
    }
}

/// Tooltip of the button that opens «Канал на сервере».
fn mirror_hint(e: &ChannelEntry) -> &'static str {
    if e.remote.is_some() {
        "Канал на сервере: синхронизация и эфир"
    } else {
        "Перенести на сервер…"
    }
}

fn state_text(state: &str) -> &'static str {
    match state {
        "on_air" => "В эфире",
        "starting" => "Запуск",
        "reconnecting" => "Переподключение",
        "error" => "Ошибка",
        _ => "Остановлен",
    }
}

/// Push the list to the window.
pub fn refresh(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let rows: Vec<ChannelRow> = c
        .model
        .channel_info
        .iter()
        .map(|e| ChannelRow {
            id: e.id.as_str().into(),
            name: e.label().into(),
            initial: e.initial().into(),
            avatar: super::avatars::get(c, &e.id).map(|a| a.image).unwrap_or_default(),
            has_avatar: super::avatars::get(c, &e.id).is_some(),
            state_text: state_label(e).into(),
            mirror: if c.remote { "" } else { mirror_hint(e) }.into(),
            on_air: e.state != "stopped",
            autostart: e.autostart,
            current: c.model.channel.as_deref() == Some(e.id.as_str()),
        })
        .collect();
    let g = ui.global::<Chan>();
    g.set_rows(vec_model(rows));
    g.set_can_browse(c.server_is_local() || c.remote);
}

pub fn entry(c: &Ctx, id: &str) -> Option<ChannelEntry> {
    c.model.channel_info.iter().find(|e| e.id == id).cloned()
}

pub(super) fn open_form(c: &mut Ctx, form: &str, id: &str) {
    let Some(ui) = c.window() else { return };
    let Some(e) = entry(c, id) else { return };
    let g = ui.global::<Chan>();
    g.set_form_source(e.label().into());
    g.set_form_on_air(e.state != "stopped");
    if form == "duplicate" {
        let mut n = 2;
        while c.model.channels.iter().any(|x| *x == format!("{}-{n}", e.id)) {
            n += 1;
        }
        g.set_e_id(format!("{}-{n}", e.id).into());
        g.set_e_name(format!("{} (копия)", e.label()).into());
    } else {
        g.set_e_id(e.id.as_str().into());
        g.set_e_name(e.name.as_str().into());
    }
    g.set_e_error("".into());
    set_form_source(&e.id);
    g.set_f_initial(e.initial().into());
    g.set_form(form.into());
    super::avatars::show(c);
}

/// Channel the open form acts on.
pub fn form_source() -> String {
    FORM_SOURCE.with(|s| s.borrow().clone())
}

pub fn set_form_source(id: &str) {
    FORM_SOURCE.with(|s| *s.borrow_mut() = id.to_string());
}

thread_local! {
    /// Id of the channel the open form acts on.
    static FORM_SOURCE: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

pub fn validate(c: &mut Ctx, id: &str) {
    let Some(ui) = c.window() else { return };
    let id = id.trim();
    let source = FORM_SOURCE.with(|s| s.borrow().clone());
    let renaming_self = ui.global::<Chan>().get_form() == "rename" && id == source;
    let err = if id.is_empty() {
        "Укажите идентификатор"
    } else if !id.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_') {
        "Допустимы латиница, цифры, «-» и «_»"
    } else if !renaming_self && c.model.channels.iter().any(|x| x == id) {
        "Канал с таким идентификатором уже есть"
    } else {
        ""
    };
    ui.global::<Chan>().set_e_error(err.into());
}

fn save_form(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Chan>();
    let id = g.get_e_id().trim().to_string();
    validate(c, &id);
    if !g.get_e_error().is_empty() {
        return;
    }
    let name = g.get_e_name().trim().to_string();
    let source = FORM_SOURCE.with(|s| s.borrow().clone());
    let dup = g.get_form() == "duplicate";
    g.set_form("".into());
    c.toast(if dup { "Канал копируется…" } else { "Сохранение…" }, false);
    c.worker.spawn(move |api| {
        let target = if dup {
            api.post(&format!("/channels/{source}/duplicate"), &json!({ "id": id, "name": name }))?;
            id.clone()
        } else {
            let new_id = if id == source { String::new() } else { id.clone() };
            api.put(&format!("/channels/{source}"), &json!({ "name": name, "id": new_id }))?;
            id.clone()
        };
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            c.toast(if dup { format!("Копия «{target}» создана") } else { "Канал сохранён".to_string() }, false);
            // follow a renamed current channel to its new id
            if !dup && c.model.channel.as_deref() == Some(source.as_str()) {
                c.model.channel = Some(target);
            }
            c.load_channels();
        })))
    });
}

pub fn set_autostart(c: &mut Ctx, id: String, on: bool) {
    if let Some(e) = c.model.channel_info.iter_mut().find(|e| e.id == id) {
        e.autostart = on;
    }
    c.worker.spawn(move |api| {
        api.put(&format!("/channels/{id}"), &json!({ "autostart": on }))?;
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            c.toast(
                if on {
                    "Канал будет выходить в эфир при запуске программы"
                } else {
                    "Автозапуск выключен"
                },
                false,
            );
        })))
    });
}

fn remove(c: &mut Ctx, id: String) {
    let Some(e) = entry(c, &id) else { return };
    let warn_air = if e.state != "stopped" {
        " Канал сейчас в эфире — вещание будет остановлено."
    } else {
        ""
    };
    let text = format!(
        "Канал исчезнет из программы.{warn_air} Его папка со всеми настройками и собственными файлами будет перенесена в папку «deleted» проекта — оттуда её можно вернуть вручную."
    );
    c.ask_with_option(
        &format!("Удалить канал «{}»?", e.label()),
        &text,
        "Удалить",
        "Стереть файлы безвозвратно",
        move |c, purge| {
            c.worker.spawn(move |api| {
                api.delete(&format!("/channels/{id}?purge={purge}"))?;
                Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
                    c.toast(format!("Канал «{id}» удалён"), false);
                    c.load_channels();
                })))
            });
        },
    );
}

#[cfg(test)]
mod switch_tests {
    use super::*;
    use crate::GuiOptions;
    use crate::shell::OtherPlace;

    #[test]
    fn a_channel_of_another_server_opens_from_the_list() {
        // the whole window is built here: see the test of the bridge
        std::thread::Builder::new().stack_size(64 << 20).spawn(open_on_server).unwrap().join().unwrap();
    }

    fn open_on_server() {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        struct Headless;
        impl slint::platform::Platform for Headless {
            fn create_window_adapter(&self) -> Result<std::rc::Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
                Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
            }
        }
        slint::platform::set_platform(Box::new(Headless)).unwrap();
        let ui = AppWindow::new().unwrap();
        let opts = GuiOptions {
            base_url: "http://127.0.0.1:1".into(),
            token: None,
            channel: None,
            embedded_engine: false,
            project: None,
            remote: false,
            minimized: false,
            hooks: Default::default(),
        };
        crate::bridge::start(&ui, &opts, crate::prefs::UiPrefs { persist: false, ..Default::default() });
        crate::shell::attach(&ui, opts);
        let server = OtherPlace { label: "Сервер".into(), base: "http://127.0.0.1:2".into(), token: None, local: false };
        OTHERS.with(|o| *o.borrow_mut() = vec![(server, Ok(Vec::new()))]);

        // the switch registers this very callback again
        ui.global::<Chan>().invoke_open_on(0, "tv".into());
        slint::platform::update_timers_and_animations();

        assert_eq!(crate::shell::current_place(), "Сервер 127.0.0.1:2");
        with(|c| {
            assert!(c.remote);
            assert_eq!(c.model.channel.as_deref(), Some("tv"));
        });
    }
}
