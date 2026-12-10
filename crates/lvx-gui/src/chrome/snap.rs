//! Windows 11 snap layouts for the program's own maximize button.
//!
//! The system opens its snap layouts when the mouse rests on a window's
//! maximize button, and it knows where that button is from `WM_NCHITTEST`
//! answering `HTMAXBUTTON`. The window is subclassed to answer so over the
//! button the interface draws; the mouse over it then reaches the window as
//! non-client messages, so hover, press and click are passed back to the
//! interface here.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT, TrackMouseEvent};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    HTMAXBUTTON, WM_MOUSEMOVE, WM_NCDESTROY, WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_NCLBUTTONDOWN, WM_NCLBUTTONUP, WM_NCMOUSELEAVE,
    WM_NCMOUSEMOVE,
};

const SUBCLASS_ID: usize = 0x4c56_5853; // "LVXS"

/// What the subclass needs from the interface: the button's place and how
/// to show its state.
pub struct Snap {
    /// The button in physical pixels of the client area (x, y, w, h).
    rect: Cell<[i32; 4]>,
    hovered: Cell<bool>,
    pressed: Cell<bool>,
    show: Box<dyn Fn(bool, bool)>,
    click: Box<dyn Fn()>,
}

impl Snap {
    pub fn new(show: impl Fn(bool, bool) + 'static, click: impl Fn() + 'static) -> Self {
        Snap { rect: Cell::new([0; 4]), hovered: Cell::new(false), pressed: Cell::new(false), show: Box::new(show), click: Box::new(click) }
    }

    fn contains(&self, p: POINT) -> bool {
        let [x, y, w, h] = self.rect.get();
        w > 0 && p.x >= x && p.x < x + w && p.y >= y && p.y < y + h
    }

    /// The state changes at once; the interface follows on the next turn.
    fn set(self: &Rc<Self>, hovered: bool, pressed: bool) {
        if self.hovered.replace(hovered) != hovered || self.pressed.replace(pressed) != pressed {
            let s = self.clone();
            later(move || (s.show)(s.hovered.get(), s.pressed.get()));
        }
    }

    /// The button moved (logical rectangle × scale factor).
    pub fn place(&self, x: f32, y: f32, w: f32, h: f32, scale: f32) {
        self.rect.set([(x * scale).round() as i32, (y * scale).round() as i32, (w * scale).round() as i32, (h * scale).round() as i32]);
    }
}

/// Subclass `hwnd` (once per window).
pub fn install(hwnd: isize, snap: Rc<Snap>) -> bool {
    let data = Box::into_raw(Box::new(snap));
    // SAFETY: a live window of this thread; `data` stays valid until
    // WM_NCDESTROY, where the subclass is removed and the box dropped.
    let ok = unsafe { SetWindowSubclass(hwnd as HWND, Some(proc), SUBCLASS_ID, data as usize) };
    if ok == 0 {
        // SAFETY: not handed to the system
        drop(unsafe { Box::from_raw(data) });
        return false;
    }
    true
}

/// Interface updates wait for the next turn of the event loop: these
/// messages arrive while the windowing library dispatches its own.
fn later(f: impl FnOnce() + 'static) {
    slint::Timer::single_shot(Duration::ZERO, f);
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _id: usize, data: usize) -> LRESULT {
    // SAFETY: set by `install`, freed only below at WM_NCDESTROY
    let s: &Rc<Snap> = unsafe { &*(data as *const Rc<Snap>) };
    let over = wparam == HTMAXBUTTON as usize;
    match msg {
        WM_NCHITTEST => {
            let mut p = POINT { x: (lparam & 0xffff) as i16 as i32, y: ((lparam >> 16) & 0xffff) as i16 as i32 };
            // SAFETY: plain Win32 call on a live window
            if unsafe { ScreenToClient(hwnd, &mut p) } != 0 && s.contains(p) {
                return HTMAXBUTTON as LRESULT;
            }
        }
        WM_NCMOUSEMOVE => {
            if over {
                if !s.hovered.get() {
                    let mut t = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE | TME_NONCLIENT,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    // SAFETY: a filled-in structure for a live window
                    unsafe { TrackMouseEvent(&mut t) };
                }
                s.set(true, s.pressed.get());
            } else {
                s.set(false, false);
            }
        }
        WM_NCMOUSELEAVE | WM_MOUSEMOVE => {
            if s.hovered.get() || s.pressed.get() {
                s.set(false, false);
            }
        }
        // the button is pressed and released here, not by the system (its
        // own handling would draw the classic caption buttons)
        WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if over => {
            s.set(true, true);
            return 0;
        }
        WM_NCLBUTTONUP if over => {
            let was = s.pressed.get();
            s.set(true, false);
            if was {
                let s = s.clone();
                later(move || (s.click)());
            }
            return 0;
        }
        WM_NCDESTROY => {
            // SAFETY: removing our own subclass; nothing uses `data` afterwards
            unsafe {
                RemoveWindowSubclass(hwnd, Some(proc), SUBCLASS_ID);
                drop(Box::from_raw(data as *mut Rc<Snap>));
            }
        }
        _ => {}
    }
    // SAFETY: the default handling of the subclass chain
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}
