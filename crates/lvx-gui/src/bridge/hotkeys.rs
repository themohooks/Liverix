//! Keyboard shortcuts: key presses in the window (`App.key-pressed`),
//! rebinding on the settings screen, and system-wide shortcuts for the
//! air actions (work while the window is hidden or another program is in
//! front).

use std::cell::RefCell;

use serde_json::json;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use super::Ctx;
use crate::keymap::{self, ACTIONS, Chord, Keymap};
use crate::shell::{App, KeyBind, Settings};

thread_local! {
    /// Keys in effect; read on every key press without the context.
    static MAP: RefCell<Keymap> = RefCell::new(Keymap::default());
}

pub fn connect(ui: &crate::shell::AppWindow) {
    ui.global::<App>().on_key_pressed(|text, ctrl, shift, alt| {
        let Some(chord) = Chord::from_event(&text, ctrl, shift, alt) else { return false };
        let Some(id) = MAP.with(|m| m.borrow().lookup(&chord)) else { return false };
        super::with(move |c| run(c, id));
        true
    });
    let g = ui.global::<Settings>();
    g.on_key_captured(|id, text, ctrl, shift, alt| {
        let Some(chord) = Chord::from_event(&text, ctrl, shift, alt) else { return };
        super::with(move |c| bind(c, id.to_string(), chord));
    });
    g.on_key_clear(|id| super::with(move |c| store(c, &id, None)));
    g.on_key_reset(|id| {
        super::with(move |c| {
            let Some(a) = keymap::action(&id) else { return };
            match Chord::parse(a.default) {
                // the default key may have been given to another action
                Some(d) => bind(c, id.to_string(), d),
                None => store(c, &id, None),
            }
        })
    });
    g.on_keys_reset_all(|| {
        super::with(|c| {
            c.ask(
                "Вернуть стандартные клавиши?",
                "Все назначенные вами сочетания будут заменены стандартными.",
                "Вернуть",
                |c| {
                    c.prefs.keys.clear();
                    c.prefs.save();
                    apply(c);
                    c.toast("Стандартные клавиши восстановлены", false);
                },
            )
        })
    });
    g.on_global_keys_changed(|on| {
        super::with(move |c| {
            c.prefs.global_keys = on;
            c.prefs.save();
            apply(c);
        })
    });
}

/// Give `chord` to action `id`, asking first when another action has it.
fn bind(c: &mut Ctx, id: String, chord: Chord) {
    if let Err(e) = chord.check() {
        c.toast(e, true);
        return;
    }
    let map = Keymap::new(&c.prefs.keys);
    match map.conflict(&id, &chord) {
        None => store(c, &id, Some(&chord)),
        Some(other) => {
            let label = keymap::action(other).map_or(other, |a| a.label);
            c.ask(
                "Сочетание уже занято",
                &format!("{chord} сейчас выполняет «{label}». Назначить его новому действию? У «{label}» клавиши не будет."),
                "Переназначить",
                move |c| {
                    keymap::set(&mut c.prefs.keys, other, None);
                    store(c, &id, Some(&chord));
                },
            );
        }
    }
}

fn store(c: &mut Ctx, id: &str, chord: Option<&Chord>) {
    keymap::set(&mut c.prefs.keys, id, chord);
    c.prefs.save();
    apply(c);
}

/// Keys from the preferences into effect (window, system, settings list).
pub fn apply(c: &mut Ctx) {
    let map = Keymap::new(&c.prefs.keys);
    let failed = global::register(if c.prefs.global_keys { map.air().map(|(a, k)| (a, k.clone())).collect() } else { vec![] });
    if !failed.is_empty() {
        c.toast(format!("Не удалось занять системные сочетания: {} — их уже использует другая программа", failed.join(", ")), true);
    }
    MAP.with(|m| *m.borrow_mut() = map);
    show(c);
}

/// The list of actions and keys into the settings screen.
pub fn show(c: &Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Settings>();
    let rows: Vec<KeyBind> = MAP.with(|m| {
        let m = m.borrow();
        let mut last = None;
        ACTIONS
            .iter()
            .map(|a| {
                let key = m.get(a.id).map(|k| k.to_string()).unwrap_or_default();
                let group = if last != Some(a.group) { a.group.title() } else { "" };
                last = Some(a.group);
                KeyBind {
                    id: a.id.into(),
                    label: a.label.into(),
                    group: group.into(),
                    keys: key.clone().into(),
                    changed: key != Chord::parse(a.default).map(|k| k.to_string()).unwrap_or_default(),
                    air: a.group == keymap::Group::Air,
                }
            })
            .collect()
    });
    g.set_key_binds(ModelRc::new(VecModel::from(rows)));
    g.set_global_keys(c.prefs.global_keys);
    g.set_global_keys_supported(global::SUPPORTED);
}

/// Perform an action.
pub fn run(c: &mut Ctx, id: &str) {
    let Some(ui) = c.window() else { return };
    let app = ui.global::<App>();
    if let Some(section) = id.strip_prefix("nav:") {
        if !app.get_no_channels() {
            app.invoke_navigate(SharedString::from(section));
        }
        return;
    }
    match id {
        "save" | "undo" | "redo" | "search" | "delete" => app.invoke_shortcut(id.into()),
        "redo-alt" => app.invoke_shortcut("redo".into()),
        "refresh" => app.invoke_refresh(),
        "fullscreen" => app.invoke_toggle_fullscreen(),
        _ if c.model.channel.is_none() => {}
        "air:start" => super::air::transport(c, "start"),
        "air:stop" => {
            // the question needs the window
            crate::shell::show_window();
            super::air::transport(c, "stop");
        }
        "air:skip" => super::air::transport(c, "skip"),
        "air:restart" => super::air::transport(c, "restart"),
        "air:standby" => {
            c.command(json!({ "cmd": "standby" }));
            c.toast("Заставка ожидания; расписание на паузе", false);
        }
        "air:manual" if c.model.status.manual => super::air::transport(c, "manual-off"),
        "air:manual" => super::air::transport(c, "manual-on"),
        _ => {}
    }
}

/// System-wide shortcuts (`global-hotkey`): Windows, macOS and X11.
mod global {
    use std::cell::RefCell;
    use std::time::Duration;

    use global_hotkey::hotkey::{Code, HotKey, Modifiers};
    use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};

    use crate::keymap::Chord;

    pub const SUPPORTED: bool = cfg!(any(target_os = "windows", target_os = "macos", target_os = "linux"));

    struct Registered {
        manager: GlobalHotKeyManager,
        keys: Vec<(HotKey, &'static str)>,
        _poll: slint::Timer,
    }

    thread_local! {
        static STATE: RefCell<Option<Registered>> = const { RefCell::new(None) };
    }

    /// Replace the registered shortcuts; returns the keys that could not
    /// be taken.
    pub fn register(want: Vec<(&'static str, Chord)>) -> Vec<String> {
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            if let Some(r) = s.as_ref() {
                let old: Vec<HotKey> = r.keys.iter().map(|(k, _)| *k).collect();
                let _ = r.manager.unregister_all(&old);
            }
            if want.is_empty() {
                *s = None;
                return vec![];
            }
            let manager = match s.take() {
                Some(r) => r.manager,
                None => match GlobalHotKeyManager::new() {
                    Ok(m) => m,
                    Err(e) => return vec![format!("недоступны ({e})")],
                },
            };
            let mut keys = vec![];
            let mut failed = vec![];
            for (id, chord) in want {
                match hotkey(&chord) {
                    Some(k) if manager.register(k).is_ok() => keys.push((k, id)),
                    _ => failed.push(chord.to_string()),
                }
            }
            let poll = slint::Timer::default();
            poll.start(slint::TimerMode::Repeated, Duration::from_millis(50), poll_events);
            *s = Some(Registered { manager, keys, _poll: poll });
            failed
        })
    }

    fn poll_events() {
        while let Ok(e) = GlobalHotKeyEvent::receiver().try_recv() {
            if e.state != HotKeyState::Pressed {
                continue;
            }
            let id = STATE.with(|s| s.borrow().as_ref().and_then(|r| r.keys.iter().find(|(k, _)| k.id() == e.id).map(|(_, a)| *a)));
            if let Some(id) = id {
                super::super::with(move |c| super::run(c, id));
            }
        }
    }

    fn hotkey(c: &Chord) -> Option<HotKey> {
        let mut m = Modifiers::empty();
        m.set(Modifiers::CONTROL, c.ctrl);
        m.set(Modifiers::SHIFT, c.shift);
        m.set(Modifiers::ALT, c.alt);
        Some(HotKey::new((!m.is_empty()).then_some(m), code(&c.key)?))
    }

    #[rustfmt::skip]
    fn code(key: &str) -> Option<Code> {
        use Code::*;
        Some(match key {
            "a" => KeyA, "b" => KeyB, "c" => KeyC, "d" => KeyD, "e" => KeyE, "f" => KeyF, "g" => KeyG,
            "h" => KeyH, "i" => KeyI, "j" => KeyJ, "k" => KeyK, "l" => KeyL, "m" => KeyM, "n" => KeyN,
            "o" => KeyO, "p" => KeyP, "q" => KeyQ, "r" => KeyR, "s" => KeyS, "t" => KeyT, "u" => KeyU,
            "v" => KeyV, "w" => KeyW, "x" => KeyX, "y" => KeyY, "z" => KeyZ,
            "0" => Digit0, "1" => Digit1, "2" => Digit2, "3" => Digit3, "4" => Digit4,
            "5" => Digit5, "6" => Digit6, "7" => Digit7, "8" => Digit8, "9" => Digit9,
            "F1" => F1, "F2" => F2, "F3" => F3, "F4" => F4, "F5" => F5, "F6" => F6,
            "F7" => F7, "F8" => F8, "F9" => F9, "F10" => F10, "F11" => F11, "F12" => F12,
            "Delete" => Delete, "Insert" => Insert, "Home" => Home, "End" => End,
            "PageUp" => PageUp, "PageDown" => PageDown, "Up" => ArrowUp, "Down" => ArrowDown,
            "Left" => ArrowLeft, "Right" => ArrowRight, "Pause" => Pause, "Space" => Space,
            _ => return None,
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn every_bindable_key_has_a_system_code() {
            for (name, _) in crate::keymap::NAMED {
                let c = Chord { ctrl: true, shift: false, alt: false, key: name.to_string() };
                if c.check().is_ok() {
                    assert!(hotkey(&c).is_some(), "{name}");
                }
            }
            for ch in ('a'..='z').chain('0'..='9') {
                assert!(code(&ch.to_string()).is_some(), "{ch}");
            }
        }
    }
}
