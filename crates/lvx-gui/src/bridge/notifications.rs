//! Notifications from channel events and status: encoder down /
//! restored, items skipped, broadcast points unreachable, low disk space,
//! air started / stopped, new programmes, lost connection. Which ones are
//! shown is set in the preferences ([`NotifyPrefs`]), as are the disk
//! threshold, how soon the same notice may repeat, quiet hours and the
//! chime.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use serde_json::Value;
use slint::ComponentHandle;

use super::Ctx;
use crate::notify::{Notice, Urgency, show};
use crate::prefs::NotifyPrefs;

#[derive(Default)]
pub struct NotifyState {
    sent: HashMap<String, Instant>,
    encoder_down: bool,
    problems: HashSet<String>,
    disk_low: bool,
    /// `None` until the first connection result (no notice at start-up).
    online: Option<bool>,
}

#[derive(Clone, Copy)]
enum Topic {
    Errors,
    Skipped,
    Outputs,
    Disk,
    Air,
    Programs,
}

fn wanted(p: &NotifyPrefs, t: Topic) -> bool {
    p.enabled
        && match t {
            Topic::Errors => p.errors,
            Topic::Skipped => p.skipped,
            Topic::Outputs => p.outputs,
            Topic::Disk => p.disk,
            Topic::Air => p.air,
            Topic::Programs => p.programs,
        }
}

/// Quiet hours hold back this notice right now.
fn silenced(p: &NotifyPrefs, urgency: Urgency, now: chrono::NaiveTime) -> bool {
    p.quiet.active_at(now) && !(urgency == Urgency::Critical && p.quiet.allow_critical)
}

/// The chime plays with this notice.
fn audible(p: &NotifyPrefs, urgency: Urgency) -> bool {
    p.sound.enabled && (!p.sound.critical_only || urgency == Urgency::Critical)
}

/// Free space below the threshold of the preferences.
fn disk_low(p: &NotifyPrefs, free: Option<u64>) -> bool {
    free.is_some_and(|f| f < u64::from(p.low_disk_gb) * 1024 * 1024 * 1024)
}

/// Send unless filtered out, repeated too soon, inside quiet hours, or the
/// window is in use while only hidden-window notices are wanted.
/// `channel`: the channel the notice is about (its avatar is shown).
fn send(c: &mut Ctx, channel: Option<&str>, topic: Topic, key: &str, title: &str, body: &str, urgency: Urgency) {
    let p = &c.prefs.notify;
    if !wanted(p, topic) || silenced(p, urgency, chrono::Local::now().time()) {
        return;
    }
    if p.only_hidden
        && let Some(ui) = c.window()
        && ui.window().is_visible()
        && !ui.window().is_minimized()
    {
        return;
    }
    let repeat = Duration::from_secs(u64::from(p.repeat_secs));
    if c.notify.sent.get(key).is_some_and(|t| t.elapsed() < repeat) {
        return;
    }
    if audible(p, urgency) {
        crate::audio::chime(p.sound.volume);
    }
    c.notify.sent.insert(key.to_string(), Instant::now());
    popup(c, channel, title, body, urgency);
}

fn popup(c: &Ctx, channel: Option<&str>, title: &str, body: &str, urgency: Urgency) {
    let avatar = channel.and_then(|id| super::avatars::get(c, id)).map(|a| a.image);
    let initial = channel.and_then(|id| super::channels::entry(c, id)).map(|e| e.initial()).unwrap_or_else(|| "L".into());
    show(Notice { title: title.into(), body: body.into(), urgency, avatar, initial });
}

fn channel_name(c: &Ctx, id: &str) -> String {
    super::channels::entry(c, id).map(|ch| ch.label().to_string()).unwrap_or_else(|| id.to_string())
}

/// A channel event from the server.
pub fn event(c: &mut Ctx, v: &Value) {
    let ch = v["channel"].as_str().unwrap_or_default().to_string();
    let name = channel_name(c, &ch);
    match v["type"].as_str().unwrap_or_default() {
        "encoder_stopped" => {
            c.notify.encoder_down = true;
            let err = v["error"].as_str().map(crate::ru::server).unwrap_or_else(|| "без описания".into());
            send(
                c,
                Some(&ch),
                Topic::Errors,
                &format!("enc-{ch}"),
                &format!("{name}: кодировщик остановлен"),
                &format!("{err}\nЭфир прерван, идёт перезапуск."),
                Urgency::Critical,
            );
        }
        // clips or playlists changed, here or by another operator
        "channel_reloaded" if ch == c.model.ch() => c.content_changed(),
        "media_watched" => {
            let n = v["media"].as_array().map_or(0, Vec::len);
            if ch == c.model.ch() {
                // the library and the playlist changed on the server
                c.load_all();
            }
            let pl = v["playlist"].as_str().map(|p| format!(" и в конец плейлиста «{p}»")).unwrap_or_default();
            send(
                c,
                Some(&ch),
                Topic::Programs,
                &format!("watch-{ch}"),
                &format!("{name}: новые ролики"),
                &format!("Из папки {} добавлено в медиатеку{pl}: {n}.", v["folder"].as_str().unwrap_or("")),
                Urgency::Info,
            );
        }
        "encoder_started" if c.notify.encoder_down => {
            c.notify.encoder_down = false;
            send(
                c,
                Some(&ch),
                Topic::Errors,
                &format!("enc-ok-{ch}"),
                &format!("{name}: эфир восстановлен"),
                "Кодировщик снова работает.",
                Urgency::Info,
            );
        }
        "item_ended" => {
            let r = &v["record"];
            let title = r["title"].as_str().unwrap_or_default();
            let note = r["note"].as_str().unwrap_or_default();
            if r["status"].as_str() == Some("skipped") {
                let body = if note.is_empty() {
                    format!("«{title}» не вышел в эфир.")
                } else {
                    format!("«{title}»: {}", crate::ru::server(note))
                };
                send(
                    c,
                    Some(&ch),
                    Topic::Skipped,
                    &format!("skip-{ch}-{title}"),
                    &format!("{name}: ролик пропущен"),
                    &body,
                    Urgency::Warning,
                );
            }
        }
        "item_started" => {
            let it = &v["item"];
            if it["kind"].as_str() == Some("program") {
                let title = it["title"].as_str().unwrap_or_default();
                send(c, Some(&ch), Topic::Programs, &format!("prog-{ch}-{title}"), &format!("{name}: в эфире"), title, Urgency::Info);
            }
        }
        "started" => send(c, Some(&ch), Topic::Air, &format!("air-{ch}"), &format!("{name}: эфир запущен"), "Канал вещает.", Urgency::Info),
        "stopped" => {
            send(c, Some(&ch), Topic::Air, &format!("air-{ch}"), &format!("{name}: эфир остановлен"), "Канал не вещает.", Urgency::Warning)
        }
        "mode_changed" => {
            let manual = v["manual"].as_bool().unwrap_or(false);
            let body = if manual {
                "Расписание на паузе, эфиром управляет оператор."
            } else {
                "Эфир снова идёт по расписанию."
            };
            send(
                c,
                Some(&ch),
                Topic::Air,
                &format!("mode-{ch}"),
                &format!("{name}: {}", if manual { "ручной режим" } else { "автоматический режим" }),
                body,
                Urgency::Info,
            );
        }
        "signal_problem" => {
            let problem = v["problem"].as_str().unwrap_or_default();
            let (title, body) = match problem {
                "silence" => ("тишина в эфире", "Звука нет уже несколько секунд."),
                "black" => ("чёрный кадр", "В эфире чёрный экран."),
                _ => ("стоп-кадр", "Изображение в эфире не меняется."),
            };
            send(c, Some(&ch), Topic::Errors, &format!("signal-{ch}-{problem}"), &format!("{name}: {title}"), body, Urgency::Warning);
        }
        "message" if v["level"].as_str() == Some("critical") => {
            let text = v["text"].as_str().unwrap_or_default();
            send(c, Some(&ch), Topic::Errors, &format!("msg-{ch}-{text}"), &name, &crate::ru::server(text), Urgency::Critical);
        }
        _ => {}
    }
}

/// New status of the current channel: unreachable outputs, disk space.
pub fn status(c: &mut Ctx) {
    let name = c.model.status.name.clone();
    let cur = c.model.channel.clone();
    let now: HashSet<String> = c.model.status.output.problems.iter().cloned().collect();
    let fresh: Vec<String> = now.difference(&c.notify.problems).cloned().collect();
    c.notify.problems = now;
    for p in fresh {
        send(
            c,
            cur.as_deref(),
            Topic::Outputs,
            &format!("out-{p}"),
            &format!("{name}: точка вещания недоступна"),
            &crate::ru::server(&p),
            Urgency::Warning,
        );
    }
    let free = c.model.status.output.recording.as_ref().and_then(|r| r.free_bytes);
    let low = disk_low(&c.prefs.notify, free);
    if low && !c.notify.disk_low {
        let body = format!(
            "Свободно {} — запись скоро остановится. Освободите место или ограничьте хранение записей.",
            crate::fmt::bytes(free.unwrap_or(0))
        );
        send(c, cur.as_deref(), Topic::Disk, "disk", &format!("{name}: мало места на диске"), &body, Urgency::Warning);
    }
    c.notify.disk_low = low;
}

/// Connection to the server changed.
pub fn connection(c: &mut Ctx, ok: bool) {
    let was = c.notify.online.replace(ok);
    match (was, ok) {
        (Some(true), false) => send(
            c,
            None,
            Topic::Errors,
            "conn",
            "Liverix: нет связи с сервером",
            "Интерфейс переподключается. Эфир на сервере продолжается, если сервер работает.",
            Urgency::Warning,
        ),
        (Some(false), true) => {
            send(c, None, Topic::Errors, "conn-ok", "Liverix: связь восстановлена", "Интерфейс снова подключён к серверу.", Urgency::Info)
        }
        _ => {}
    }
}

/// A test notice from the settings screen (bypasses filters).
pub fn test(c: &mut Ctx) {
    let ch = c.model.channel.clone();
    let name = ch.as_deref().map(|id| channel_name(c, id)).unwrap_or_else(|| "Liverix".into());
    popup(c, ch.as_deref(), &format!("{name}: проверка уведомлений"), "Так будут выглядеть уведомления об эфире.", Urgency::Info);
    if c.prefs.notify.sound.enabled {
        crate::audio::chime(c.prefs.notify.sound.volume);
    }
}

/// The chime alone at the current volume (settings screen).
pub fn test_sound(c: &mut Ctx) {
    crate::audio::chime(c.prefs.notify.sound.volume);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prefs::QuietHours;

    fn at(h: u32) -> chrono::NaiveTime {
        chrono::NaiveTime::from_hms_opt(h, 0, 0).unwrap()
    }

    #[test]
    fn quiet_hours_hold_back_all_but_allowed_critical() {
        let mut p = NotifyPrefs { quiet: QuietHours { enabled: true, ..Default::default() }, ..Default::default() };
        assert!(silenced(&p, Urgency::Warning, at(2)));
        assert!(!silenced(&p, Urgency::Critical, at(2)));
        assert!(!silenced(&p, Urgency::Warning, at(12)));
        p.quiet.allow_critical = false;
        assert!(silenced(&p, Urgency::Critical, at(2)));
    }

    #[test]
    fn chime_by_urgency() {
        let mut p = NotifyPrefs::default();
        assert!(audible(&p, Urgency::Critical));
        assert!(!audible(&p, Urgency::Warning));
        p.sound.critical_only = false;
        assert!(audible(&p, Urgency::Info));
        p.sound.enabled = false;
        assert!(!audible(&p, Urgency::Critical));
    }

    #[test]
    fn disk_threshold_from_preferences() {
        let gb = 1024 * 1024 * 1024;
        let mut p = NotifyPrefs::default();
        assert!(disk_low(&p, Some(4 * gb)));
        assert!(!disk_low(&p, Some(6 * gb)));
        assert!(!disk_low(&p, None));
        p.low_disk_gb = 20;
        assert!(disk_low(&p, Some(6 * gb)));
    }
}
