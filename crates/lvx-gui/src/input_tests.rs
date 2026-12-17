//! Exercise actual Slint input and layout on a software window.
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::{
    ComponentHandle,
    platform::{Key, WindowEvent},
};
use std::rc::Rc;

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

struct Headless(Rc<MinimalSoftwareWindow>);

impl slint::platform::Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn software_window() -> Rc<MinimalSoftwareWindow> {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Headless(window.clone()))).unwrap();
    window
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
