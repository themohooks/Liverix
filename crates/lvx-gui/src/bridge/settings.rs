//! Settings screen: interface preferences (saved immediately), layout
//! reset, connection and version info.

use std::time::Duration;
pub mod preview;
pub use preview::apply_rate as apply_preview_rate;

pub fn monitor_changed(c: &mut Ctx) {
    preview::monitor_changed(c);
}

use slint::{ComponentHandle, SharedString};

use super::{Ctx, with};
use crate::net::Msg;
use crate::prefs::{MotionMode, ThemeMode, UiPrefs};
use crate::shell::{Air, App, AppWindow, Lib, Pl, Settings};

/// Scale is applied once the slider rests (rescaling under the pointer
/// while dragging is disorienting).
const SCALE_DELAY: Duration = Duration::from_millis(400);

#[derive(Default)]
pub struct SettingsState {
    preview_initialized: bool,
    preview_monitor_hz: f64,
    scale_seq: u64,
    server_version: Option<String>,
    theme_timer: slint::Timer,
}

pub fn connect(ui: &AppWindow) {
    let g = ui.global::<Settings>();
    g.on_switch_server(|| with(|c| super::shell::sign_in_again(c, "switch")));
    g.on_connect_server(|| {
        with(|c| {
            c.ask(
                "Подключиться к серверу?",
                "Эфир, запущенный этим окном, остановится. Следующий запуск с ярлыка снова откроет этот компьютер.",
                "Подключиться",
                |c| {
                    super::listen::stop_listening(c);
                    slint::Timer::single_shot(std::time::Duration::ZERO, || crate::shell::switch_server(None, None));
                },
            )
        })
    });
    g.on_sign_out(|| {
        with(|c| {
            c.ask("Выйти с сервера?", "Сеанс этого компьютера завершится; эфир на сервере продолжится.", "Выйти", super::shell::sign_out)
        })
    });
    g.on_preview_selected(|i| with(move |c| preview::select(c, i)));
    g.on_preview_save(|| with(preview::save));
    g.on_hls_save(|| {
        with(|c| {
            let Some(ui) = c.window() else { return };
            let g = ui.global::<Settings>();
            let Some(mut cfg) = super::sources::config(c) else { return };
            let Ok(port) = g.get_hls_port().trim().parse::<u16>() else {
                c.toast("Укажите порт 1024–65535", true);
                return;
            };
            if port < 1024 {
                c.toast("Укажите порт 1024–65535", true);
                return;
            }
            cfg.local_hls.enabled = g.get_hls_enabled();
            cfg.local_hls.port = port;
            c.save_doc("/config", cfg, "Настройки локального HLS сохранены");
        })
    });
    g.on_epg_save(|| {
        with(|c| {
            let Some(ui) = c.window() else { return };
            let g = ui.global::<Settings>();
            let Some(mut cfg) = super::sources::config(c) else { return };
            let days = g.get_epg_days().trim().parse::<u32>().ok().filter(|d| (1..=14).contains(d));
            let refresh = g.get_epg_refresh().trim().parse::<i64>().ok().filter(|m| (1..=1440).contains(m));
            let (Some(days), Some(refresh)) = (days, refresh) else {
                c.toast("Дней вперёд: 1–14, обновление: 1–1440 мин", true);
                return;
            };
            let path = g.get_epg_path().trim().to_string();
            cfg.epg.enabled = g.get_epg_enabled();
            cfg.epg.path = if path.is_empty() { "epg.xml".into() } else { path };
            cfg.epg.days = days;
            cfg.epg.refresh = lvx_core::Dur::mins(refresh);
            cfg.epg.mode = match g.get_epg_mode() {
                1 => lvx_core::config::EpgMode::Blocks,
                2 => lvx_core::config::EpgMode::Items,
                _ => lvx_core::config::EpgMode::Auto,
            };
            cfg.epg.lang = g.get_epg_lang().trim().to_string();
            c.save_doc("/config", cfg, "Настройки программы передач сохранены");
        })
    });
    g.on_theme_changed(|i| {
        with(move |c| {
            c.prefs.theme = match i {
                1 => ThemeMode::Light,
                2 => ThemeMode::Dark,
                _ => ThemeMode::System,
            };
            saved(c);
        })
    });
    g.on_scale_changed(|p| {
        with(move |c| {
            c.prefs.scale = (p as f32 / 100.0).clamp(0.8, 2.0);
            c.prefs.save();
            c.settings.scale_seq += 1;
            let seq = c.settings.scale_seq;
            slint::Timer::single_shot(SCALE_DELAY, move || {
                with(move |c| {
                    if c.settings.scale_seq == seq {
                        super::shell::apply_scale(c);
                    }
                })
            });
        })
    });
    g.on_compact_changed(|v| {
        with(move |c| {
            c.prefs.compact = v;
            saved(c);
        })
    });
    g.on_motion_changed(|i| {
        with(move |c| {
            c.prefs.motion = match i {
                1 => MotionMode::On,
                2 => MotionMode::Off,
                _ => MotionMode::System,
            };
            saved(c);
        })
    });
    g.on_nav_changed(|v| {
        with(move |c| {
            c.prefs.nav_expanded = v;
            if let Some(ui) = c.window() {
                ui.global::<App>().set_nav_expanded(v);
            }
            c.prefs.save();
        })
    });
    g.on_close_to_tray_changed(|v| {
        with(move |c| {
            c.prefs.close_to_tray = v;
            c.prefs.save();
            super::tray_refresh(c);
        })
    });
    g.on_notify_changed(|i, v| {
        with(move |c| {
            let n = &mut c.prefs.notify;
            match i {
                0 => n.enabled = v,
                1 => n.errors = v,
                2 => n.skipped = v,
                3 => n.outputs = v,
                4 => n.disk = v,
                5 => n.air = v,
                6 => n.programs = v,
                7 => n.only_hidden = v,
                8 => n.quiet.enabled = v,
                9 => n.quiet.allow_critical = v,
                10 => n.sound.enabled = v,
                11 => n.sound.critical_only = v,
                _ => return,
            }
            c.prefs.save();
            show(c);
        })
    });
    g.on_notify_test(|| with(super::notifications::test));
    g.on_notify_values_save(|| with(notify_values_save));
    g.on_sound_volume_changed(|v| {
        with(move |c| {
            c.prefs.notify.sound.volume = (v as f32 / 100.0).clamp(0.0, 1.0);
            c.prefs.save();
        })
    });
    g.on_sound_test(|| with(super::notifications::test_sound));
    g.on_reset_layout(|| {
        with(|c| {
            reset_layout(c);
            c.prefs.save();
            c.toast("Компоновка сброшена", false);
        })
    });
    g.on_reset_all(|| {
        with(|c| {
            c.ask(
                "Сбросить все настройки?",
                "Тема, масштаб, плотность, анимации и компоновка вернутся к исходным.",
                "Сбросить",
                |c| {
                    let section = c.prefs.section.clone();
                    let persist = c.prefs.persist;
                    c.prefs = UiPrefs { section, persist, ..UiPrefs::default() };
                    c.settings.preview_initialized = false;
                    apply_preview_rate(c);
                    reset_layout(c);
                    saved(c);
                    super::shell::apply_scale(c);
                    c.toast("Настройки сброшены", false);
                },
            )
        })
    });
}

/// Disk threshold, repeat interval and quiet hours from the text fields.
fn notify_values_save(c: &mut Ctx) {
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Settings>();
    let disk = g.get_notify_disk_gb().trim().parse::<u32>().ok().filter(|v| (1..=10_000).contains(v));
    let Some(disk) = disk else {
        c.toast("Порог места на диске: от 1 до 10000 ГБ", true);
        return;
    };
    let repeat = g.get_notify_repeat().trim().parse::<u32>().ok().filter(|v| (5..=86_400).contains(v));
    let Some(repeat) = repeat else {
        c.toast("Интервал повтора: от 5 до 86400 секунд", true);
        return;
    };
    let (from, to) = (g.get_quiet_from(), g.get_quiet_to());
    let (Some(f), Some(t)) = (crate::prefs::parse_hhmm(&from), crate::prefs::parse_hhmm(&to)) else {
        c.toast("Тихие часы: время в виде ЧЧ:ММ, например 23:00", true);
        return;
    };
    let n = &mut c.prefs.notify;
    n.low_disk_gb = disk;
    n.repeat_secs = repeat;
    n.quiet.from = f.format("%H:%M").to_string();
    n.quiet.to = t.format("%H:%M").to_string();
    c.prefs.save();
    show(c);
    c.toast("Настройки уведомлений сохранены", false);
}

/// Panel sizes, navigation and library view back to their defaults.
fn reset_layout(c: &mut Ctx) {
    c.prefs.panels.clear();
    c.prefs.nav_expanded = true;
    c.prefs.library_grid = false;
    let Some(ui) = c.window() else { return };
    ui.global::<Air>().set_side_width(420.0);
    ui.global::<Pl>().set_list_width(280.0);
    ui.global::<Lib>().set_grid(false);
    ui.global::<App>().set_nav_expanded(true);
    show(c);
}

/// Save and push theme / density / motion into the UI.
fn saved(c: &mut Ctx) {
    c.prefs.save();
    let Some(ui) = c.window() else { return };
    let t = ui.global::<crate::shell::Theme>();
    let was_dark = t.get_dark();
    let mode = match c.prefs.theme {
        ThemeMode::System => crate::shell::ThemeMode::System,
        ThemeMode::Light => crate::shell::ThemeMode::Light,
        ThemeMode::Dark => crate::shell::ThemeMode::Dark,
    };
    let old_mode = t.get_mode();
    let old = if old_mode != mode && c.prefs.animations() && !ui.get_theme_transition() { ui.window().take_snapshot().ok() } else { None };
    // Capture the resolved palette, not the first frame of each control's
    // local color animation. Otherwise the reveal contains old label/track colors.
    t.set_animations(false);
    t.set_mode(mode);
    crate::notify::set_theme(mode);
    crate::notify::set_animations(c.prefs.animations());
    t.set_compact(c.prefs.compact);
    show(c);
    if was_dark != t.get_dark()
        && let Some(old) = old
        && let Ok(new) = ui.window().take_snapshot()
    {
        crate::theme_transition::start(&ui, old, new, crate::pointer::last_click());
        c.settings.theme_timer.start(slint::TimerMode::SingleShot, crate::theme_transition::DURATION, || {
            with(|c| {
                if let Some(ui) = c.window() {
                    crate::theme_transition::finish(&ui);
                }
            })
        });
    }
    t.set_animations(c.prefs.animations());
}

pub fn opened(c: &mut Ctx) {
    show(c);
    if c.settings.server_version.is_none() {
        c.worker.spawn(|api| {
            let v: Result<serde_json::Value, String> = api.get("/version");
            Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
                c.settings.server_version = Some(match v {
                    Ok(v) => {
                        format!("{} {} (API v{})", v["name"].as_str().unwrap_or("liverix"), v["version"].as_str().unwrap_or("?"), v["api"])
                    }
                    Err(e) => format!("недоступна: {e}"),
                });
                show(c);
            })))
        });
    }
}

/// Preferences and connection facts into the screen.
pub fn show(c: &mut Ctx) {
    preview::show(c);
    super::startup::show(c);
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Settings>();
    g.set_theme(match c.prefs.theme {
        ThemeMode::System => 0,
        ThemeMode::Light => 1,
        ThemeMode::Dark => 2,
    });
    g.set_scale((c.prefs.scale * 100.0).round() as i32);
    if let Some(cfg) = super::sources::config(c) {
        g.set_hls_can_edit(true);
        g.set_hls_enabled(cfg.local_hls.enabled);
        g.set_hls_port(cfg.local_hls.port.to_string().into());
        let base = ui.global::<App>().get_api_url();
        let authority = base.split_once("://").map_or(base.as_str(), |(_, rest)| rest).split('/').next().unwrap_or("127.0.0.1");
        let host = if authority.starts_with('[') { "127.0.0.1" } else { authority.split(':').next().unwrap_or("127.0.0.1") };
        g.set_hls_url(format!("http://{host}:{}/index.m3u8", cfg.local_hls.port).into());
        g.set_epg_url(format!("http://{host}:{}/epg.xml", cfg.local_hls.port).into());
        g.set_epg_enabled(cfg.epg.enabled);
        g.set_epg_path(cfg.epg.path.clone().into());
        g.set_epg_days(cfg.epg.days.to_string().into());
        g.set_epg_refresh((cfg.epg.refresh.ms() / 60_000).max(1).to_string().into());
        g.set_epg_mode(match cfg.epg.mode {
            lvx_core::config::EpgMode::Auto => 0,
            lvx_core::config::EpgMode::Blocks => 1,
            lvx_core::config::EpgMode::Items => 2,
        });
        g.set_epg_lang(cfg.epg.lang.clone().into());
    } else {
        g.set_hls_can_edit(false);
    }
    g.set_compact(c.prefs.compact);
    g.set_motion(match c.prefs.motion {
        MotionMode::System => 0,
        MotionMode::On => 1,
        MotionMode::Off => 2,
    });
    g.set_system_reduce_motion(crate::sysprefs::reduce_motion());
    g.set_nav_expanded(c.prefs.nav_expanded);
    g.set_close_to_tray(c.prefs.close_to_tray);
    let n = &c.prefs.notify;
    g.set_notify(super::vec_model(vec![
        n.enabled,
        n.errors,
        n.skipped,
        n.outputs,
        n.disk,
        n.air,
        n.programs,
        n.only_hidden,
        n.quiet.enabled,
        n.quiet.allow_critical,
        n.sound.enabled,
        n.sound.critical_only,
    ]));
    g.set_notify_disk_gb(n.low_disk_gb.to_string().into());
    g.set_notify_repeat(n.repeat_secs.to_string().into());
    g.set_quiet_from(n.quiet.from.clone().into());
    g.set_quiet_to(n.quiet.to.clone().into());
    g.set_sound_volume((n.sound.volume * 100.0).round() as i32);
    g.set_has_tray(c.has_tray);
    g.set_api_url(ui.global::<App>().get_api_url());
    g.set_online(c.model.online);
    g.set_channels(SharedString::from(if c.model.channels.is_empty() { "—".to_string() } else { c.model.channels.join(", ") }));
    g.set_server_version(c.settings.server_version.clone().unwrap_or_else(|| "…".into()).into());
    g.set_app_version(env!("CARGO_PKG_VERSION").into());
    g.set_prefs_path(UiPrefs::path().map(|p| p.display().to_string()).unwrap_or_else(|| "—".into()).into());
    g.set_remote(c.remote);
    if c.remote {
        g.set_user(crate::connect::user_of(&c.worker.api().base).unwrap_or_default().into());
    }
}
