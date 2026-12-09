//! The program's own window frame (`ui/components/window-chrome.slint`):
//! the top bar moves the window, its buttons minimize, maximize and close
//! it, the invisible edges resize it. macOS keeps the system's frame.

use std::cell::Cell;
use std::time::{Duration, Instant};

use slint::platform::{PointerEventButton, WindowEvent};
use slint::winit_030::WinitWindowAccessor;
use slint::winit_030::winit::window::ResizeDirection;
use slint::{ComponentHandle, Global, LogicalPosition};

use crate::shell::WindowChrome;

#[cfg(windows)]
mod snap;

/// Two presses on the title bar closer than this maximize the window.
const DOUBLE_CLICK: Duration = Duration::from_millis(450);

thread_local! {
    static LAST_PRESS: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// The program draws the frame itself on this system.
pub fn custom() -> bool {
    !cfg!(target_os = "macos")
}

/// Connect a window's frame to the system window.
pub fn wire<C>(c: &C)
where
    C: ComponentHandle + 'static,
    for<'a> WindowChrome<'a>: Global<'a, C>,
{
    let g = c.global::<WindowChrome>();
    g.set_custom(custom());
    let weak = c.as_weak();
    g.on_drag(move || {
        let Some(c) = weak.upgrade() else { return };
        drag(c.window());
        release(weak.clone());
    });
    let weak = c.as_weak();
    g.on_resize(move |side| {
        let Some(c) = weak.upgrade() else { return };
        resize(c.window(), &side);
        release(weak.clone());
    });
    let weak = c.as_weak();
    g.on_minimize(move || {
        if let Some(c) = weak.upgrade() {
            c.window().set_minimized(true);
        }
    });
    let weak = c.as_weak();
    g.on_toggle_maximize(move || {
        if let Some(c) = weak.upgrade() {
            toggle_maximize(c.window());
        }
    });
    // the close button does what the system's one does (the main window
    // may hide to the tray)
    let weak = c.as_weak();
    g.on_close(move || {
        if let Some(c) = weak.upgrade() {
            c.window().dispatch_event(WindowEvent::CloseRequested);
        }
    });
    #[cfg(windows)]
    {
        // snap layouts over the maximize button (Windows 11); the window
        // is subclassed once it is shown and the button laid out
        let weak = c.as_weak();
        let installed: std::rc::Rc<std::cell::RefCell<Option<std::rc::Rc<snap::Snap>>>> = Default::default();
        g.on_max_rect(move |x, y, w, h| {
            let Some(c) = weak.upgrade() else { return };
            let scale = c.window().scale_factor();
            let mut slot = installed.borrow_mut();
            if slot.is_none() {
                let Some(hwnd) = hwnd(c.window()) else { return };
                let (w1, w2) = (weak.clone(), weak.clone());
                let s = std::rc::Rc::new(snap::Snap::new(
                    move |hovered, pressed| {
                        if let Some(c) = w1.upgrade() {
                            let g = c.global::<WindowChrome>();
                            g.set_max_hovered(hovered);
                            g.set_max_pressed(pressed);
                        }
                    },
                    move || {
                        if let Some(c) = w2.upgrade() {
                            toggle_maximize(c.window());
                        }
                    },
                ));
                if !snap::install(hwnd, s.clone()) {
                    return;
                }
                *slot = Some(s);
            }
            if let Some(s) = slot.as_ref() {
                s.place(x, y, w, h, scale);
            }
        });
    }
    let weak = c.as_weak();
    // After maximize/restore the first frame can be drawn before the
    // surface has its new size: the old picture stays in a corner of the
    // grown window, the rest black, until something else redraws. Draw
    // again once the size has settled.
    let settle = slint::Timer::default();
    g.on_resized(move || {
        if let Some(c) = weak.upgrade() {
            let maximized = c.window().is_maximized();
            let g = c.global::<WindowChrome>();
            if g.get_maximized() != maximized {
                g.set_maximized(maximized);
            }
            c.window().request_redraw();
            let weak = weak.clone();
            settle.start(slint::TimerMode::SingleShot, std::time::Duration::from_millis(120), move || {
                if let Some(c) = weak.upgrade() {
                    c.window().request_redraw();
                }
            });
        }
    });
}

/// Once the window is shown: on Windows 11, rounded corners, which a window
/// without a frame does not get by itself. (winit's "undecorated shadow"
/// is not used: it keeps the system's invisible caption over the top bar,
/// which then takes the mouse from the bar's buttons.)
pub fn decorate(window: &slint::Window) {
    if !custom() {
        return;
    }
    window.with_winit_window(|w| {
        #[cfg(windows)]
        round_corners(w);
        #[cfg(not(windows))]
        let _ = w;
    });
}

/// The window's handle, once it has one (shown).
#[cfg(windows)]
fn hwnd(window: &slint::Window) -> Option<isize> {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    window
        .with_winit_window(|w| match w.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
            _ => None,
        })
        .flatten()
}

#[cfg(windows)]
fn round_corners(w: &slint::winit_030::winit::window::Window) {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute};
    let Ok(handle) = w.window_handle() else { return };
    let RawWindowHandle::Win32(h) = handle.as_raw() else { return };
    let pref = DWMWCP_ROUND;
    // SAFETY: a live window handle and a 4-byte value, as the attribute
    // expects; older Windows versions just refuse it.
    unsafe {
        DwmSetWindowAttribute(
            h.hwnd.get() as _,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            (&pref as *const i32).cast(),
            std::mem::size_of::<i32>() as u32,
        );
    }
}

fn toggle_maximize(w: &slint::Window) {
    w.set_maximized(!w.is_maximized());
}

fn drag(w: &slint::Window) {
    let now = Instant::now();
    if LAST_PRESS.replace(Some(now)).is_some_and(|t| now - t < DOUBLE_CLICK) {
        LAST_PRESS.set(None);
        toggle_maximize(w);
        return;
    }
    w.with_winit_window(|w| w.drag_window());
}

fn resize(w: &slint::Window, side: &str) {
    let dir = match side {
        "n" => ResizeDirection::North,
        "s" => ResizeDirection::South,
        "w" => ResizeDirection::West,
        "e" => ResizeDirection::East,
        "nw" => ResizeDirection::NorthWest,
        "ne" => ResizeDirection::NorthEast,
        "sw" => ResizeDirection::SouthWest,
        "se" => ResizeDirection::SouthEast,
        _ => return,
    };
    w.with_winit_window(|w| w.drag_resize_window(dir));
}

/// The system takes the mouse over for the move or resize and the button's
/// release never reaches the interface: without one, the bar would keep
/// the mouse and the next click anywhere would start another move.
fn release<C: ComponentHandle + 'static>(weak: slint::Weak<C>) {
    slint::Timer::single_shot(Duration::ZERO, move || {
        let Some(c) = weak.upgrade() else { return };
        let w = c.window();
        let scale = w.scale_factor();
        let position = crate::pointer::cursor().map(|(x, y)| LogicalPosition::new(x / scale, y / scale)).unwrap_or_default();
        w.dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
    });
}
