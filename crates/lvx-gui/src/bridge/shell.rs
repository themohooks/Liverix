//! Window-level wiring: navigation, channel, live status, preview frame,
//! overlays, preferences (theme, scale, density, motion), clock.

use std::cell::RefCell;
use std::time::Duration;

use slint::platform::WindowEvent;
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};

use super::{Ctx, with};
use crate::fmt::hms;
use crate::net::Frame;
use crate::prefs::ThemeMode as PrefTheme;
use crate::shell::{App, AppWindow, StatusInfo, Theme, ThemeMode};

/// Section ids in navigation order (Ctrl+1…0 follow it as well).
pub const SECTIONS: [&str; 12] =
    ["air", "playlists", "videos", "library", "scenes", "schedule", "rules", "graphics", "sources", "stats", "log", "settings"];

thread_local! {
    static CLOCK: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
}

/// Register the shell callbacks.
pub fn connect(ui: &AppWindow) {
    let g = ui.global::<App>();
    g.on_navigate(|id| with(move |c| navigate(c, id.as_str())));
    g.on_nav_expanded_changed(|v| {
        with(move |c| {
            c.prefs.nav_expanded = v;
            c.prefs.save();
        })
    });
    g.on_select_channel(|i| {
        with(move |c| {
            let Some(ch) = c.model.channels.get(i as usize).cloned() else { return };
            c.model.channel = Some(ch.clone());
            c.channel_selected(&ch);
            channels_changed(c);
            c.load_all();
        })
    });
    g.on_validate_new_channel(|id| with(move |c| validate_new_channel(c, id.as_str())));
    g.on_create_channel(|| with(create_channel));
    g.on_install_ffmpeg(|| with(super::ffmpeg::install));
    g.on_retry_encoder(|| {
        with(|c| {
            let Some(ui) = c.window() else { return };
            let g = ui.global::<App>();
            let ch = g.get_encoder_error_channel().to_string();
            g.set_encoder_error_open(false);
            encoder_command(c, ch, "restart_encoder");
        })
    });
    g.on_browse_channel_directory(|| {
        with(|c| {
            if c.remote {
                let start = c.window().map(|ui| ui.global::<App>().get_new_channel_directory().to_string()).unwrap_or_default();
                super::server_files::pick(c, "Папка для нового канала", &start, |c, path| {
                    if let Some(ui) = c.window() {
                        ui.global::<App>().set_new_channel_directory(path.into());
                    }
                });
                return;
            }
            if c.server_is_local()
                && let Some(path) = rfd::FileDialog::new().set_title("Папка для нового канала").pick_folder()
                && let Some(ui) = c.window()
            {
                ui.global::<App>().set_new_channel_directory(path.to_string_lossy().as_ref().into());
            }
        })
    });
    g.on_refresh(|| {
        with(|c| {
            c.load_channels();
            c.toast("Данные обновляются…", false);
        })
    });
    g.on_confirm_result(|ok| with(move |c| c.confirm_result(ok)));
    g.on_toast_action_clicked(|| with(|c| c.toast_action_clicked()));
    g.on_toggle_fullscreen(|| {
        with(|c| {
            let Some(ui) = c.window() else { return };
            let on = !ui.global::<App>().get_monitor_fullscreen();
            ui.global::<App>().set_monitor_fullscreen(on);
            ui.window().set_fullscreen(on);
            ui.global::<crate::shell::WindowChrome>().set_fullscreen(on);
        })
    });
    g.on_panel_resized(|id, size| {
        with(move |c| {
            c.prefs.panels.insert(id.to_string(), size);
            c.prefs.save();
        })
    });
    g.on_shortcut(|name| {
        with(move |c| match c.section().as_str() {
            "playlists" => super::playlists::shortcut(c, name.as_str()),
            "videos" => super::videos::shortcut(c, name.as_str()),
            "library" => super::library::shortcut(c, name.as_str()),
            "schedule" => super::schedule::shortcut(c, name.as_str()),
            "rules" => super::rules::shortcut(c, name.as_str()),
            "graphics" => super::graphics::shortcut(c, name.as_str()),
            "scenes" => super::scenes::shortcut(c, name.as_str()),
            _ => {}
        })
    });

    // Clock + DPI watch: once a second.
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), || {
        with(|c| {
            tick_clock(c);
            watch_scale(c);
        })
    });
    CLOCK.with(|t| *t.borrow_mut() = Some(timer));
}

/// Start/restart failures can arrive either as an HTTP error or a later status.
pub fn encoder_command(c: &Ctx, ch: String, action: &str) {
    let action = action.to_string();
    c.worker.spawn(move |api| {
        let result = api.post(&format!("/channels/{ch}/command"), &serde_json::json!({ "cmd": action }));
        let status = api.get(&format!("/channels/{ch}/status"));
        Ok(crate::net::Msg::Apply(Box::new(move |c| {
            let mut failure = result.err().map(|e| crate::ru::server(&e));
            if let Ok(status) = status {
                let status: crate::model::StatusView = status;
                if !status.output.running {
                    failure = failure.or_else(|| status.last_error.clone().or(status.output.last_error.clone()));
                }
                if c.model.ch() == ch {
                    c.apply(crate::net::Msg::Status(Box::new(status)));
                }
            }
            if let Some(error) = failure {
                encoder_failed(c, &ch, &error);
            }
        })))
    });
}

pub fn encoder_failed(c: &mut Ctx, ch: &str, error: &str) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<App>();
    g.set_encoder_error_channel(ch.into());
    g.set_encoder_error_message(error.into());
    g.set_encoder_error_ffmpeg_missing(!c.remote && super::ffmpeg::is_missing(error));
    g.set_encoder_error_logs("Загрузка последних логов…".into());
    g.set_encoder_error_open(true);
    let ch = ch.to_string();
    let fallback = c.model.log.iter().take(40).map(|l| format!("{} [{}] {}", l.at, l.level, l.text)).collect::<Vec<_>>().join("\n");
    c.worker.spawn(move |api| {
        let logs = api.get_bytes("/logs?lines=80").map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or(fallback);
        Ok(crate::net::Msg::Apply(Box::new(move |c| {
            if let Some(ui) = c.window() {
                let g = ui.global::<App>();
                if g.get_encoder_error_channel() == ch.as_str() {
                    g.set_encoder_error_logs(if logs.trim().is_empty() {
                        "Последние логи отсутствуют".into()
                    } else {
                        logs.into()
                    });
                }
            }
        })))
    });
}

/// Inline validation of the new channel id.
fn validate_new_channel(c: &mut Ctx, id: &str) {
    let Some(ui) = c.window() else { return };
    let id = id.trim();
    let err = if !id.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_') {
        "Допустимы латиница, цифры, «-» и «_»"
    } else if c.model.channels.iter().any(|x| x == id) {
        "Канал с таким идентификатором уже есть"
    } else {
        ""
    };
    ui.global::<App>().set_new_channel_error(err.into());
}

fn create_channel(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<App>();
    let id = g.get_new_channel_id().trim().to_string();
    validate_new_channel(c, &id);
    if id.is_empty() || !g.get_new_channel_error().is_empty() {
        return;
    }
    let body = serde_json::json!({
        "id": id,
        "name": g.get_new_channel_name().trim(),
        "directory": if g.get_new_channel_directory().trim().is_empty() { None } else { Some(g.get_new_channel_directory().trim().to_string()) },
        "copy_from": if g.get_new_channel_copy() { c.model.channel.clone() } else { None },
    });
    g.set_new_channel_open(false);
    c.worker.spawn(move |api| {
        api.post("/channels", &body)?;
        Ok(crate::net::Msg::Apply(Box::new(move |c: &mut Ctx| {
            c.toast(format!("Канал «{id}» создан"), false);
            // switch to it once the channel list arrives
            c.model.channel = Some(id);
            c.load_channels();
        })))
    });
}

pub fn navigate(c: &mut Ctx, id: &str) {
    let Some(ui) = c.window() else { return };
    // the component gallery is for development only
    let dev = cfg!(any(debug_assertions, feature = "dev-ui", feature = "snapshot")) && id == "gallery";
    // sections that were merged into others (saved preferences, links)
    let (id, rules_page) = match id {
        "panel" | "home" => ("air", None),
        "jingles" => ("rules", Some(0)),
        "ads" => ("rules", Some(2)),
        id => (id, None),
    };
    let id = if SECTIONS.contains(&id) || dev { id } else { "air" };
    ui.global::<App>().set_section(id.into());
    // the live picture is on the air screen and in the graphics editor
    c.poller.set_preview(matches!(id, "air" | "graphics"));
    c.prefs.section = id.to_string();
    c.prefs.save();
    // documents may have changed elsewhere (CLI, other operator); own
    // changes reload by themselves, so quick tab switching need not
    if matches!(id, "playlists" | "videos" | "library" | "scenes" | "schedule" | "rules" | "graphics" | "sources")
        && !c.loaded_within(Duration::from_secs(5))
    {
        c.reload_changed();
    }
    if id == "schedule" {
        super::schedule::opened(c);
    }
    if id == "rules" {
        super::rules::open_page(c, rules_page);
    }
    if id == "graphics" {
        super::graphics::opened(c);
    }
    if id == "log" {
        super::log::opened(c);
    }
    if id == "stats" {
        super::stats::opened(c);
        super::system::opened(c);
    }
    if id == "sources" {
        super::sources::refresh(c);
    }
    if matches!(id, "air" | "schedule" | "sources") {
        super::automation::refresh(c);
    }
    if id == "scenes" {
        super::scenes::refresh(c);
        if c.window().is_some_and(|ui| ui.global::<crate::shell::Scenes>().get_tab() > 0) {
            super::rules::opened(c, "scenes");
        }
    }
    if id == "videos" {
        super::videos::opened(c);
    }
    if id == "settings" {
        super::settings::opened(c);
    }
}

/// Push preferences into the UI (startup and after settings change).
pub fn apply_prefs(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let t = ui.global::<Theme>();
    let mode = match c.prefs.theme {
        PrefTheme::System => ThemeMode::System,
        PrefTheme::Light => ThemeMode::Light,
        PrefTheme::Dark => ThemeMode::Dark,
    };
    t.set_mode(mode);
    crate::notify::set_theme(mode);
    crate::notify::set_animations(c.prefs.animations());
    t.set_animations(c.prefs.animations());
    t.set_compact(c.prefs.compact);
    let g = ui.global::<App>();
    g.set_nav_expanded(c.prefs.nav_expanded);
    let section = c.prefs.section.clone();
    navigate(c, &section);
    apply_scale(c);
}

/// UI scale = OS scale × user scale.
pub fn apply_scale(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    use slint::winit_030::WinitWindowAccessor;
    let native = ui.window().with_winit_window(|w| (w.scale_factor() as f32, w.inner_size()));
    let (base, physical) = native
        .unwrap_or((c.system_scale, slint::winit_030::winit::dpi::PhysicalSize::new(ui.window().size().width, ui.window().size().height)));
    c.system_scale = base;
    ui.global::<App>().set_ui_scale(c.prefs.scale);
    let target = base * c.prefs.scale;
    if (ui.window().scale_factor() - target).abs() > 0.001 {
        ui.window().dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: target });
        ui.window().dispatch_event(WindowEvent::Resized {
            size: slint::LogicalSize::new(physical.width as f32 / target, physical.height as f32 / target),
        });
    }
}

/// Native DPI is independent of the application's synthetic scale factor.
fn watch_scale(c: &mut Ctx) {
    apply_scale(c);
}

fn tick_clock(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<App>();
    let mut s = g.get_status();
    let now = c
        .model
        .status
        .now
        .filter(|_| c.model.online)
        .map(|t| t.format("%H:%M:%S").to_string())
        .unwrap_or_else(|| chrono::Local::now().format("%H:%M:%S").to_string());
    if s.clock != now.as_str() {
        s.clock = now.into();
        g.set_status(s);
    }
}

pub fn channels_changed(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<App>();
    // the switcher shows names; the index maps back to `model.channels`
    let list: Vec<slint::SharedString> = c
        .model
        .channels
        .iter()
        .map(|id| c.model.channel_info.iter().find(|e| &e.id == id).map(|e| e.label()).unwrap_or(id).into())
        .collect();
    g.set_channels(slint::ModelRc::new(slint::VecModel::from(list)));
    let idx = c.model.channel.as_ref().and_then(|ch| c.model.channels.iter().position(|x| x == ch)).map(|i| i as i32).unwrap_or(-1);
    g.set_channel_index(idx);
    g.set_channel_initial(
        c.model.channel.as_deref().and_then(|ch| super::channels::entry(c, ch)).map(|e| e.initial()).unwrap_or_default().into(),
    );
    status_changed(c);
    super::avatars::sync(c);
    // screens that load per channel on their own
    if c.section() == "stats" {
        super::stats::opened(c);
    }
}

/// Map the API status to the display struct.
pub fn status_changed(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<App>();
    let s = &c.model.status;
    let state = if c.model.online { s.state.as_str() } else { "offline" };
    let state_text = match state {
        "offline" => "НЕТ СВЯЗИ",
        "on_air" => "В ЭФИРЕ",
        "starting" => "ЗАПУСК",
        "reconnecting" => "ПЕРЕПОДКЛЮЧЕНИЕ",
        "error" => "ОШИБКА",
        _ => "ОСТАНОВЛЕН",
    };
    let o = &s.output;
    let codec = if o.video_codec.is_empty() { "—" } else { o.video_codec.as_str() };
    let encoder_text = if o.running { format!("{codec} · {:.1} fps", o.stats.fps) } else { format!("Энкодер {codec}: стоп") };
    let rate = if o.stats.bitrate_kbps > 0.0 { format!("{:.0} кбит/с · ", o.stats.bitrate_kbps) } else { String::new() };
    let encoder_detail = format!(
        "{rate}{:.2}x · пропуски: {} · повторы: {} · отставание: {:.1} с · перезапуски: {}",
        o.stats.speed,
        o.stats.sync_drop_frames,
        o.stats.sync_dup_frames,
        o.stats.lag_ms as f64 / 1000.0,
        o.restarts
    );
    let stream_text = if !c.model.online {
        "Нет связи".into()
    } else if !o.running {
        "Нет передачи".into()
    } else if o.stats.packet_telemetry {
        format!("{:.0} кбит/с", o.stats.bitrate_kbps)
    } else {
        "Измерение…".into()
    };
    let channel_name = match c.model.channel.as_deref() {
        Some(ch) if !s.name.is_empty() => format!("{ch} — {}", s.name),
        Some(ch) => ch.to_string(),
        None => "канал не выбран".into(),
    };
    let info = StatusInfo {
        state: state.into(),
        state_text: state_text.into(),
        manual: s.manual,
        encoder_ok: o.running && o.last_error.is_none() && o.problems.is_empty(),
        encoder_text: encoder_text.into(),
        encoder_detail: encoder_detail.into(),
        stream_text: stream_text.into(),
        stream_detail: if o.problems.is_empty() {
            "Битрейт видео и звука · обновление каждую секунду".into()
        } else {
            "Ошибка сетевого выхода · кодировщик продолжает работать".into()
        },
        stream_ok: c.model.online && o.running && o.problems.is_empty(),
        plan_warnings: s.plan_warnings as i32,
        last_error: s
            .last_error
            .clone()
            .or_else(|| o.last_error.clone())
            .or_else(|| o.problems.first().cloned())
            .map(|e| crate::ru::server(&e))
            .unwrap_or_default()
            .into(),
        clock: g.get_status().clock,
        to_next_program: s.time_to_next_program_ms.map(|t| hms(t.max(0))).unwrap_or_default().into(),
        outputs: o.targets.join(", ").into(),
        manual_queue: s.manual_queue as i32,
        maintenance: s.maintenance,
        force_schedule: s.force_schedule.clone().unwrap_or_default().into(),
        signal_alarm: if o.running { signal_alarm(&o.alarms) } else { String::new() }.into(),
        loudness: if o.running { loudness(&o.stats.signal) } else { String::new() }.into(),
    };
    g.set_status(info);
    g.set_online(c.model.online);
    g.set_channel_name(channel_name.into());
    super::tray_refresh(c);
}

/// Problems of the broadcast signal for the monitor, `Тишина · Чёрный кадр`.
fn signal_alarm(alarms: &[String]) -> String {
    alarms
        .iter()
        .map(|a| match a.as_str() {
            "silence" => "Тишина",
            "black" => "Чёрный кадр",
            "freeze" => "Стоп-кадр",
            other => other,
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Short-term loudness for the monitor (`−23 LUFS`); empty without analysis.
fn loudness(s: &crate::model::SignalView) -> String {
    match s.short_lufs.or(s.momentary_lufs) {
        Some(v) if s.monitored && v <= -70.0 => "−∞ LUFS".into(),
        Some(v) if s.monitored => format!("{} LUFS", format!("{v:.0}").replace('-', "−")),
        _ => String::new(),
    }
}

pub fn preview_changed(c: &mut Ctx, f: Frame) {
    let Some(ui) = c.window() else { return };
    if f.rgba.len() != (f.width * f.height * 4) as usize {
        return;
    }
    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&f.rgba, f.width, f.height);
    let g = ui.global::<App>();
    g.set_preview(Image::from_rgba8(buf));
    g.set_has_preview(true);
}

thread_local! {
    /// The "sign in again" question is already shown.
    static ASKED_SIGN_IN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The server no longer accepts the session (it expired, the password was
/// changed, an administrator ended it): offer to sign in again.
pub fn session_lost(c: &mut Ctx) {
    if ASKED_SIGN_IN.replace(true) {
        return;
    }
    c.confirm(
        "Сеанс завершён",
        "Сервер больше не принимает вход этого окна: истёк срок сеанса, изменён пароль или администратор завершил сеанс. Войдите снова, чтобы продолжить работу.",
        "Войти снова",
        |c| sign_in_again(c, "expired"),
    );
}

/// Close the window and show the sign-in screen (`reason`: `expired`,
/// `switch`).
pub fn sign_in_again(c: &mut Ctx, reason: &str) {
    let base = c.worker.api().base.clone();
    let message = if reason == "expired" { "Сеанс завершён — войдите снова" } else { "" };
    ASKED_SIGN_IN.set(false);
    super::listen::stop_listening(c);
    // after this handler: the switch replaces the context it runs in
    slint::Timer::single_shot(std::time::Duration::ZERO, move || crate::shell::switch_server(Some(base), Some(message.into())));
}

/// Sign out of the server: the session ends and its token is forgotten.
pub fn sign_out(c: &mut Ctx) {
    let api = c.worker.api().patient(3);
    // the server may be unreachable: the token is forgotten anyway
    let _ = api.post("/auth/logout", &serde_json::json!({}));
    crate::connect::forget_url(&api.base);
    sign_in_again(c, "switch");
}

#[cfg(test)]
mod signal_tests {
    use crate::model::SignalView;

    #[test]
    fn monitor_texts() {
        assert_eq!(super::signal_alarm(&["silence".into(), "black".into()]), "Тишина · Чёрный кадр");
        assert_eq!(super::signal_alarm(&[]), "");
        let s = |v: Option<f64>| SignalView { monitored: true, momentary_lufs: None, short_lufs: v };
        assert_eq!(super::loudness(&s(Some(-23.4))), "−23 LUFS");
        assert_eq!(super::loudness(&s(Some(-99.0))), "−∞ LUFS");
        assert_eq!(super::loudness(&SignalView::default()), "");
    }
}
