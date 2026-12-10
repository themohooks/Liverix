//! «Слушать эфир» on the Air screen: starts and stops [`Listening`] for the
//! selected channel, keeps the volume in the preferences and shows the
//! level.

use std::cell::RefCell;
use std::time::Duration;

use slint::ComponentHandle;

use super::{Ctx, with};
use crate::listen::Listening;
use crate::shell::{Air, AppWindow};

thread_local! {
    static ON: RefCell<Option<(Listening, slint::Timer)>> = const { RefCell::new(None) };
}

pub fn connect(ui: &AppWindow) {
    let a = ui.global::<Air>();
    a.on_listen_toggle(|| with(toggle));
    a.on_listen_volume_changed(|v| {
        with(move |c| {
            ON.with(|on| on.borrow().as_ref().map(|(l, _)| l.set_volume(v)));
            c.prefs.listen_volume = v.clamp(0.0, 1.0);
            c.prefs.save();
        })
    });
}

/// Show the saved volume.
pub fn apply_prefs(c: &mut Ctx) {
    if let Some(ui) = c.window() {
        ui.global::<Air>().set_listen_volume(c.prefs.listen_volume);
    }
}

fn toggle(c: &mut Ctx) {
    if ON.with(|on| on.borrow().is_some()) {
        stop(c);
    } else {
        start(c);
    }
}

fn start(c: &mut Ctx) {
    let Some(channel) = c.poller.channel() else {
        c.toast("Нет канала для прослушивания", true);
        return;
    };
    let l = Listening::start(c.worker.api().clone(), &channel, c.prefs.listen_volume);
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(50), || with(tick));
    ON.with(|on| *on.borrow_mut() = Some((l, timer)));
    show(c, true, 0.0, true);
}

/// Stop listening (the window connects elsewhere).
pub fn stop_listening(c: &mut Ctx) {
    if ON.with(|on| on.borrow().is_some()) {
        stop(c);
    }
}

fn stop(c: &mut Ctx) {
    ON.with(|on| on.borrow_mut().take());
    show(c, false, 0.0, false);
}

fn show(c: &Ctx, on: bool, level: f32, waiting: bool) {
    if let Some(ui) = c.window() {
        let a = ui.global::<Air>();
        a.set_listening(on);
        a.set_listen_level(level);
        a.set_listen_waiting(waiting);
    }
}

fn tick(c: &mut Ctx) {
    enum Next {
        Show(f32, bool),
        Failed(String),
        Switch,
    }
    let channel = c.poller.channel();
    let next = ON.with(|on| {
        let on = on.borrow();
        let (l, _) = on.as_ref()?;
        Some(if let Some(e) = l.failed() {
            Next::Failed(e)
        } else if channel.as_deref() != Some(l.channel.as_str()) {
            Next::Switch
        } else {
            Next::Show(l.level(), !l.playing())
        })
    });
    match next {
        None => {}
        Some(Next::Show(level, waiting)) => show(c, true, level, waiting),
        Some(Next::Failed(e)) => {
            stop(c);
            c.toast(format!("Прослушивание остановлено: {e}"), true);
        }
        // another channel was selected: listen to that one
        Some(Next::Switch) => {
            stop(c);
            if channel.is_some() {
                start(c);
            }
        }
    }
}
