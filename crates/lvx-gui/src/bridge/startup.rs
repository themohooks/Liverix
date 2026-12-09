//! Start and exit: starting with the operating system (optionally hidden
//! in the tray), starting the air of the current channel when the program
//! starts (`ChannelConfig.autostart`), and asking before the air stops —
//! from the close button, the tray menu or the stop button.

use slint::ComponentHandle;

use super::{CloseAction, Ctx};
use crate::shell::Settings;

/// Decide what the close button does. `broadcasting`: this process runs
/// the engine and a channel is on air.
pub fn close_action(hide_to_tray: bool, broadcasting: bool, confirm: bool) -> CloseAction {
    if hide_to_tray {
        CloseAction::Hide
    } else if broadcasting && confirm {
        CloseAction::Ask
    } else {
        CloseAction::Quit
    }
}

/// Quit from the tray menu or the close button: ask first when the air
/// would stop (and the operator wants to be asked).
pub fn quit_requested(c: &mut Ctx) {
    if ((c.embedded_engine && c.broadcasting()) || crate::shell::local_in_background()) && c.prefs.confirm_exit {
        ask_quit(c);
    } else {
        let _ = slint::quit_event_loop();
    }
}

/// "Quit and stop the air?" — the window must be visible.
pub fn ask_quit(c: &mut Ctx) {
    let hint = if c.has_tray {
        "Чтобы эфир продолжался, закройте окно со включённым «Сворачивать в трей» — программа останется в трее."
    } else {
        "Чтобы эфир продолжался, оставьте программу открытой."
    };
    c.ask(
        "Выйти и остановить эфир?",
        &format!("Вещание идёт из этой программы: после выхода трансляция прервётся. {hint}"),
        "Выйти",
        |_| {
            let _ = slint::quit_event_loop();
        },
    );
}

/// Arguments of the start-with-the-system entry: the same project or
/// server, then `gui`, hidden in the tray if wanted.
pub fn autostart_args(c: &Ctx) -> Vec<String> {
    let mut args = match &c.project {
        Some(p) => vec!["-p".into(), p.display().to_string(), "gui".into()],
        None => vec!["gui".into(), "--connect".into(), c.worker.api().base.clone()],
    };
    if c.prefs.start_minimized {
        args.push("--minimized".into());
    }
    args
}

/// At start: keep an existing entry pointing at this executable.
pub fn refresh(c: &Ctx) {
    crate::autostart::refresh(&autostart_args(c));
}

pub fn connect(ui: &crate::shell::AppWindow) {
    let g = ui.global::<Settings>();
    g.on_autostart_changed(|on| {
        super::with(move |c| {
            let r = if on { crate::autostart::enable(&autostart_args(c)) } else { crate::autostart::disable() };
            match r {
                Ok(()) if on => c.toast("Liverix будет запускаться при входе в систему", false),
                Ok(()) => c.toast("Автозапуск выключен", false),
                Err(e) => c.toast(format!("Не удалось изменить автозапуск: {e}"), true),
            }
            show(c);
        })
    });
    g.on_start_minimized_changed(|on| {
        super::with(move |c| {
            c.prefs.start_minimized = on;
            c.prefs.save();
            if crate::autostart::is_enabled() {
                let _ = crate::autostart::enable(&autostart_args(c));
            }
            show(c);
        })
    });
    g.on_confirm_exit_changed(|on| {
        super::with(move |c| {
            c.prefs.confirm_exit = on;
            c.prefs.save();
            show(c);
        })
    });
    g.on_channel_autostart_changed(|on| {
        super::with(move |c| {
            let Some(id) = c.model.channel.clone() else { return };
            super::channels::set_autostart(c, id, on);
            show(c);
        })
    });
}

/// Start / exit preferences into the settings screen.
pub fn show(c: &Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Settings>();
    g.set_autostart(crate::autostart::is_enabled());
    g.set_start_minimized(c.prefs.start_minimized);
    g.set_confirm_exit(c.prefs.confirm_exit);
    g.set_embedded_engine(c.embedded_engine);
    let cur = c.model.channel.as_deref().and_then(|id| super::channels::entry(c, id));
    g.set_channel_autostart(cur.as_ref().is_some_and(|e| e.autostart));
    g.set_channel_label(cur.map(|e| e.label().to_string()).unwrap_or_default().into());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_button_hides_quits_or_asks() {
        assert_eq!(close_action(true, true, true), CloseAction::Hide);
        assert_eq!(close_action(false, true, true), CloseAction::Ask);
        assert_eq!(close_action(false, true, false), CloseAction::Quit);
        assert_eq!(close_action(false, false, true), CloseAction::Quit);
    }
}
