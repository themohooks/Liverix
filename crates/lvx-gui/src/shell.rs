//! Material 3 interface built with Slint (`ui/app.slint`).

use std::rc::Rc;

use slint::{CloseRequestResponse, ComponentHandle};

use crate::GuiOptions;
use crate::bridge;
use crate::prefs::UiPrefs;
use crate::single;
use crate::tray::{self, TrayAction};

pub use lvx_ui::*;

/// Open the main window; returns when the user quits (tray menu, or the
/// close button when there is no tray or hiding is switched off).
pub fn run(opts: GuiOptions) -> Result<(), String> {
    // already open (maybe hidden in the tray): bring that window back
    if single::activate_running(&opts.base_url) {
        return Ok(());
    }
    crate::notify::select_backend();
    crate::notify::set_on_open(show_window);
    let prefs = UiPrefs::load();
    let window = AppWindow::new().map_err(|e| e.to_string())?;
    crate::keys::install(window.window());
    crate::chrome::wire(&window);
    bridge::start(&window, &opts, prefs);
    let port = single::listen(opts.base_url.clone(), show_window);
    CURRENT.set(Some(opts.clone()));
    WINDOW.set(Some(window.as_weak()));

    let has_tray = tray::start(Rc::new(on_tray));
    HAS_TRAY.set(has_tray);
    bridge::set_tray(has_tray);
    window.window().on_close_requested(|| match bridge::close_action() {
        bridge::CloseAction::Hide => CloseRequestResponse::HideWindow,
        bridge::CloseAction::Quit => {
            let _ = slint::quit_event_loop();
            CloseRequestResponse::HideWindow
        }
        // the air would stop: the window stays until the answer
        bridge::CloseAction::Ask => {
            bridge::with(bridge::startup::ask_quit);
            CloseRequestResponse::KeepWindowShown
        }
    });

    // started with the system: stay in the tray (minimized without one)
    if !(opts.minimized && has_tray) {
        window.show().map_err(|e| e.to_string())?;
        crate::chrome::decorate(window.window());
        if opts.minimized {
            window.window().set_minimized(true);
        }
    }
    // hidden windows do not end the loop: only an explicit quit does
    let result = slint::run_event_loop_until_quit().map_err(|e| e.to_string());
    let _ = window.hide();
    tray::stop();
    single::release(port);
    bridge::stop();
    WINDOW.set(None);
    CURRENT.set(None);
    result
}

thread_local! {
    /// The connection the window works with now.
    static CURRENT: std::cell::RefCell<Option<GuiOptions>> = const { std::cell::RefCell::new(None) };
    static WINDOW: std::cell::RefCell<Option<slint::Weak<AppWindow>>> = const { std::cell::RefCell::new(None) };
    static HAS_TRAY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The engine of this computer, left broadcasting while the window
    /// works with another server; "this computer" comes back to it.
    static BACKGROUND: std::cell::RefCell<Option<GuiOptions>> = const { std::cell::RefCell::new(None) };
}

/// This process runs an engine whose broadcast goes on while the window
/// shows another server: quitting stops it.
pub fn local_in_background() -> bool {
    BACKGROUND.with(|b| b.borrow().is_some())
}

/// The program can start the broadcast on this computer.
pub fn can_local() -> bool {
    CURRENT.with(|c| c.borrow().as_ref().is_some_and(|o| o.hooks.local.is_some() || o.project.is_some()))
}

/// Another server or this computer, inside the running program: the main
/// window steps aside for the connection screen and comes back connected
/// to what the user chose (unchanged when the screen is closed). `url`
/// fills in the address, `message` says why the screen is shown.
pub fn switch_server(url: Option<String>, message: Option<String>) {
    // the window and the broadcast go on while the screen is open
    if crate::connect::raise_open() {
        return;
    }
    let opened = crate::connect::open(url.as_deref(), can_local(), message.as_deref(), |choice| {
        // the choice arrives from a callback of the connection screen
        slint::Timer::single_shot(std::time::Duration::ZERO, move || chosen(choice));
    });
    if let Err(e) = opened {
        show_window();
        bridge::with(move |c| c.toast(format!("Не удалось открыть окно подключения: {e}"), true));
    }
}

fn chosen(choice: crate::connect::Choice) {
    use crate::connect::Choice;
    let Some(current) = CURRENT.with(|c| c.borrow().clone()) else { return };
    let next = match choice {
        Choice::Cancel => None,
        Choice::Server { base, token } => Some(Ok(GuiOptions {
            base_url: base,
            token: Some(token),
            channel: None,
            embedded_engine: false,
            project: None,
            remote: true,
            minimized: false,
            hooks: current.hooks.clone(),
        })),
        // already on this computer
        Choice::Local if current.project.is_some() => None,
        Choice::Local if let Some(bg) = BACKGROUND.with(|b| b.borrow_mut().take()) => Some(Ok(bg)),
        Choice::Local => current.hooks.local.as_ref().map(|start| start()),
    };
    match next {
        None => show_window(),
        Some(Ok(opts)) => reconnect(current, opts),
        Some(Err(e)) => {
            show_window();
            bridge::with(move |c| c.toast(format!("Эфир на этом компьютере не запущен: {e}"), true));
        }
    }
}

/// Point the window at `next`: the interface is connected anew, the
/// engine this process ran for `current` keeps broadcasting
/// (back to it with "this computer").
fn reconnect(current: GuiOptions, next: GuiOptions) {
    let Some(ui) = WINDOW.with(|w| w.borrow().as_ref().and_then(|w| w.upgrade())) else { return };
    bridge::stop();
    // the broadcast of this computer goes on in the background
    if current.embedded_engine && next.project.is_none() {
        BACKGROUND.set(Some(current));
    }
    single::set_url(&next.base_url);
    bridge::start(&ui, &next, crate::prefs::UiPrefs::load());
    bridge::set_tray(HAS_TRAY.get());
    CURRENT.set(Some(next));
    show_window();
}

/// A tray menu entry: actions that ask for confirmation or need input
/// bring the window up first.
fn on_tray(a: TrayAction) {
    let embedded_engine = CURRENT.with(|c| c.borrow().as_ref().is_some_and(|o| o.embedded_engine));
    let state = tray::state();
    match a {
        TrayAction::Show => show_window(),
        TrayAction::Section(id) => {
            show_window();
            bridge::with(move |c| bridge::shell::navigate(c, id));
        }
        TrayAction::Transport(t) => {
            // Windows menus resolve the state-dependent entries here
            let t = match t {
                "start-stop" if state.on_air => "stop",
                "start-stop" => "start",
                "manual-toggle" if state.manual => "manual-off",
                "manual-toggle" => "manual-on",
                t => t,
            };
            if t == "stop" {
                show_window();
            }
            bridge::with(move |c| bridge::air::transport(c, t));
        }
        TrayAction::Dialog(n) => {
            show_window();
            bridge::with(move |c| {
                if let Some(ui) = c.window() {
                    ui.global::<Air>().set_action_dialog(n);
                }
            });
        }
        TrayAction::ToggleCloseToTray => bridge::toggle_close_to_tray(),
        TrayAction::Quit => {
            // a question may follow: it needs the window
            if embedded_engine && state.on_air {
                show_window();
            }
            bridge::with(bridge::startup::quit_requested);
        }
    }
}

/// Show the window (hidden in the tray or minimized), raise it and give it
/// the focus: a question asked from the tray must not wait unseen behind
/// other windows or in the taskbar.
pub(crate) fn show_window() {
    bridge::with(|c| {
        if let Some(w) = c.window() {
            let _ = w.show();
            // a window first shown from the tray (start minimized) needs its frame
            crate::chrome::decorate(w.window());
            w.window().set_minimized(false);
            raise(w.window());
        }
    });
    // once the tray menu has closed and the window is restored: Windows
    // gives the foreground only to a window that is not minimized
    slint::Timer::single_shot(std::time::Duration::from_millis(120), || {
        bridge::with(|c| {
            if let Some(w) = c.window() {
                raise(w.window());
            }
        });
    });
}

fn raise(window: &slint::Window) {
    use slint::winit_030::WinitWindowAccessor;
    window.with_winit_window(|w| {
        if w.is_minimized() == Some(true) {
            w.set_minimized(false);
        }
        w.focus_window();
    });
}

/// Another place with channels the window can switch to: the broadcast of
/// this computer (going on in the background while a server is open) or
/// a server signed in to before.
#[derive(Debug, Clone)]
pub struct OtherPlace {
    /// Shown above its channels ("Этот компьютер", the server address).
    pub label: String,
    pub base: String,
    pub token: Option<String>,
    pub local: bool,
}

/// Name of the place the window works with now.
pub fn current_place() -> String {
    CURRENT.with(|c| match c.borrow().as_ref() {
        Some(o) if o.remote => place_label(&o.base_url),
        _ => "Этот компьютер".to_string(),
    })
}

pub fn place_label(url: &str) -> String {
    let u = url.split("://").nth(1).unwrap_or(url);
    format!("Сервер {}", u.trim_end_matches('/'))
}

/// The API of this computer's engine, on screen or in the background.
pub fn local_api() -> Option<crate::net::api::Api> {
    let current = CURRENT.with(|c| c.borrow().clone()).filter(|o| !o.remote);
    let o = current.or_else(|| BACKGROUND.with(|b| b.borrow().clone()))?;
    Some(crate::net::api::Api::aside(&o.base_url, o.token))
}

/// Places other than the current one whose channels can be listed.
pub fn other_places() -> Vec<OtherPlace> {
    let Some(current) = CURRENT.with(|c| c.borrow().clone()) else { return Vec::new() };
    let mut out = Vec::new();
    if current.remote {
        if let Some(bg) = BACKGROUND.with(|b| b.borrow().clone()) {
            out.push(OtherPlace { label: "Этот компьютер".into(), base: bg.base_url, token: bg.token, local: true });
        }
    }
    for (url, token) in crate::connect::signed_in() {
        if current.remote && url == current.base_url {
            continue;
        }
        out.push(OtherPlace { label: place_label(&url), base: url, token: Some(token), local: false });
    }
    out
}

/// Switch the window to `channel` of `place` (the broadcast of this
/// computer goes on in the background).
pub fn open_channel_on(place: OtherPlace, channel: String) {
    // after the caller: the switch registers every callback anew, and Slint
    // panics when that happens to the one still running
    slint::Timer::single_shot(std::time::Duration::ZERO, move || switch_to(place, channel));
}

fn switch_to(place: OtherPlace, channel: String) {
    let Some(current) = CURRENT.with(|c| c.borrow().clone()) else { return };
    let next = if place.local {
        match BACKGROUND.with(|b| b.borrow_mut().take()) {
            Some(bg) => GuiOptions { channel: Some(channel), ..bg },
            None => return,
        }
    } else {
        GuiOptions {
            base_url: place.base,
            token: place.token,
            channel: Some(channel),
            embedded_engine: false,
            project: None,
            remote: true,
            minimized: false,
            hooks: current.hooks.clone(),
        }
    };
    reconnect(current, next);
}

/// Remember the connection of a window made by a test, as [`run`] does.
#[cfg(test)]
pub(crate) fn attach(ui: &AppWindow, opts: GuiOptions) {
    WINDOW.set(Some(ui.as_weak()));
    CURRENT.set(Some(opts));
}
