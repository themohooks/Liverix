//! Material 3 interface built with Slint (`ui/app.slint`).

use std::rc::Rc;

use slint::{CloseRequestResponse, ComponentHandle};

use crate::GuiOptions;
use crate::bridge;
use crate::prefs::UiPrefs;
use crate::single;
use crate::tray::{self, TrayAction};

slint::include_modules!();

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

    let embedded = opts.embedded_engine;
    let has_tray = tray::start(Rc::new(move |a| on_tray(a, embedded)));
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
    if let Some(args) = RELAUNCH.take() {
        start_again(&args);
    }
    result
}

thread_local! {
    static RELAUNCH: std::cell::Cell<Option<Vec<String>>> = const { std::cell::Cell::new(None) };
}

/// Close the interface and start it again with `args` (sign in again,
/// another server).
pub fn relaunch(args: Vec<String>) {
    RELAUNCH.set(Some(args));
    let _ = slint::quit_event_loop();
}

fn start_again(args: &[String]) {
    let Ok(exe) = std::env::current_exe() else { return };
    // the new process is supervised by itself, not by this one's supervisor
    if let Err(e) = std::process::Command::new(exe).args(args).env_remove("LIVERIX_CRASH_LOG").spawn() {
        eprintln!("liverix: restart failed: {e}");
    }
}

/// A tray menu entry: actions that ask for confirmation or need input
/// bring the window up first.
fn on_tray(a: TrayAction, embedded_engine: bool) {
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
