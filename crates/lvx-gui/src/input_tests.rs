//! Exercise actual Slint input and layout on a software window.
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::{
    ComponentHandle,
    platform::{Key, WindowEvent},
};
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

slint::slint! {
    import { ScrollingInput } from "../ui/components/scrolling-input.slint";
    export component InputProbe inherits Window {
        width: 160px;
        height: 40px;
        out property <length> text-x: editor.x;
        Rectangle {
            clip: true;
            editor := ScrollingInput {
                viewport-width: parent.width;
                text: "0123456789 abcdefghijklmnopqrstuvwxyz 0123456789 abcdefghijklmnopqrstuvwxyz";
                font-size: 16px;
            }
        }
        public function focus-editor() { editor.focus(); }
    }
}

struct Headless {
    window: Rc<MinimalSoftwareWindow>,
    elapsed: Rc<Cell<Duration>>,
}

impl slint::platform::Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.elapsed.get()
    }
}

fn software_window() -> Rc<MinimalSoftwareWindow> {
    timed_software_window().0
}

fn timed_software_window() -> (Rc<MinimalSoftwareWindow>, Rc<Cell<Duration>>) {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    let elapsed = Rc::new(Cell::new(Duration::ZERO));
    slint::platform::set_platform(Box::new(Headless { window: window.clone(), elapsed: elapsed.clone() })).unwrap();
    (window, elapsed)
}

#[test]
fn caret_reveals_both_ends_of_a_long_single_line() {
    let window = software_window();
    let ui = InputProbe::new().unwrap();
    window.set_size(slint::PhysicalSize::new(160, 40));
    ui.show().unwrap();
    let draw = || {
        window.request_redraw();
        window.draw_if_needed(|r| {
            r.render(&mut vec![slint::Rgb8Pixel::default(); 160 * 40], 160);
        });
    };
    draw();
    ui.invoke_focus_editor();
    // Slint maps Control to Command on Apple platforms. Home/End there
    // scroll the document rather than moving the text caret.
    let navigate = |to_end: bool| {
        let key = if cfg!(target_vendor = "apple") {
            if to_end { Key::RightArrow } else { Key::LeftArrow }
        } else if to_end {
            Key::End
        } else {
            Key::Home
        };
        if cfg!(target_vendor = "apple") {
            window.dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
        }
        window.dispatch_event(WindowEvent::KeyPressed { text: key.into() });
        window.dispatch_event(WindowEvent::KeyReleased { text: key.into() });
        if cfg!(target_vendor = "apple") {
            window.dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
        }
    };
    navigate(true);
    draw();
    assert!(ui.get_text_x() < -100.0, "Moving the caret to the end must reveal the hidden end of the line");
    navigate(false);
    draw();
    assert!(ui.get_text_x().abs() < 0.01, "Moving the caret to the start must reveal the start again");
}

#[test]
fn sidebar_width_follows_the_toggle_across_window_resizes() {
    std::thread::Builder::new().stack_size(64 << 20).spawn(check_sidebar_width).unwrap().join().unwrap();
}

fn check_sidebar_width() {
    use crate::shell::{App, AppWindow, Theme, ThemeMode};
    use slint::platform::PointerEventButton;

    let window = software_window();
    let ui = AppWindow::new().unwrap();
    let app = ui.global::<App>();
    let theme = ui.global::<Theme>();
    theme.set_animations(false);
    theme.set_mode(ThemeMode::Dark);
    // Keep the content area blank so the rail and page surfaces can be sampled.
    ui.set_section("sidebar-test".into());
    ui.show().unwrap();

    let render = |width: usize| {
        let height = 720;
        window.set_size(slint::PhysicalSize::new(width as u32, height as u32));
        window.request_redraw();
        let mut pixels = vec![slint::Rgb8Pixel::default(); width * height];
        assert!(window.draw_if_needed(|r| {
            r.render(&mut pixels, width);
        }));
        pixels[68 * width + 110]
    };
    let rgb = |c: slint::Color| slint::Rgb8Pixel { r: c.red(), g: c.green(), b: c.blue() };
    let colors = theme.get_color();
    let rail = rgb(colors.surface_container_low);
    let page = rgb(colors.surface);
    let toggle = || {
        let position = slint::LogicalPosition::new(35.0, 87.0);
        let button = PointerEventButton::Left;
        window.dispatch_event(WindowEvent::PointerMoved { position });
        window.dispatch_event(WindowEvent::PointerPressed { position, button });
        window.dispatch_event(WindowEvent::PointerReleased { position, button });
    };

    assert_eq!(render(1400), rail);
    assert_eq!(render(960), rail);
    toggle();
    assert!(!app.get_nav_expanded());
    assert_eq!(render(960), page);
    assert_eq!(render(1400), page);
    toggle();
    assert!(app.get_nav_expanded());
    assert_eq!(render(1400), rail);
}

#[test]
fn sidebar_labels_fade_with_the_panel_width() {
    std::thread::Builder::new().stack_size(64 << 20).spawn(check_sidebar_label_fade).unwrap().join().unwrap();
}

fn check_sidebar_label_fade() {
    use crate::shell::{App, AppWindow, Theme, ThemeMode};

    let (window, elapsed) = timed_software_window();
    let ui = AppWindow::new().unwrap();
    ui.set_section("sidebar-test".into());
    ui.global::<Theme>().set_mode(ThemeMode::Dark);
    ui.global::<Theme>().set_animations(true);
    let (width, height) = (1000, 720);
    window.set_size(slint::PhysicalSize::new(width, height));
    ui.show().unwrap();

    let render = |millis| {
        elapsed.set(Duration::from_millis(millis));
        slint::platform::update_timers_and_animations();
        window.request_redraw();
        let mut pixels = vec![slint::Rgb8Pixel::default(); (width * height) as usize];
        window.draw_if_needed(|r| {
            r.render(&mut pixels, width as usize);
        });
        pixels
    };
    let label_ink = |pixels: &[slint::Rgb8Pixel]| -> u32 {
        // The first item title, away from the icon and the moving right edge.
        pixels
            .chunks_exact(width as usize)
            .skip(125)
            .take(24)
            .map(|row| row[60..100].iter().map(|p| u32::from(p.r.saturating_sub(19))).sum::<u32>())
            .sum()
    };

    let open = render(0);
    ui.global::<App>().set_nav_expanded(false);
    let start = render(0);
    let halfway = render(100);
    let closed = render(220);
    assert_eq!(label_ink(&start), label_ink(&open));
    assert!(label_ink(&halfway) > label_ink(&closed));
    assert!(label_ink(&halfway) < label_ink(&open));
    assert_eq!(halfway[68 * width as usize + 110], open[68 * width as usize + 110]);
    assert_eq!(halfway[68 * width as usize + 190], closed[68 * width as usize + 190]);
}
