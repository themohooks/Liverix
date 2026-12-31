//! Background jobs of the server: progress in the app bar and a list with
//! cancel / dismiss; finished jobs trigger their follow-up (reload the
//! library after copying media, report where an export was written).
//! Transfers between this computer and a remote server ([`transfer`]) are
//! shown in the same list.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;
use slint::ComponentHandle;

use super::{Ctx, vec_model, with};
use crate::model::JobView;
use crate::net::Msg;
use crate::net::api::Api;
use crate::net::upload::CANCELLED;
use crate::shell::{AppWindow, JobRow, Jobs};

/// Ids of transfers of this window (above the server's job ids).
const LOCAL_BASE: u64 = 1 << 30;

#[derive(Default)]
pub struct JobsState {
    /// Jobs seen running (their completion is reported once).
    running: HashSet<u64>,
    /// Jobs started from this window (only those get follow-ups / toasts).
    mine: HashSet<u64>,
    /// The server's list, as last received.
    last: Vec<JobView>,
    /// Uploads and downloads running in this window.
    local: Vec<Local>,
    next_local: u64,
    /// Follow-ups that replace the usual one ([`then`]).
    follow: std::collections::HashMap<u64, FollowUp>,
}

/// What to do when a job ends, instead of the usual.
type FollowUp = Box<dyn FnOnce(&mut Ctx, &JobView)>;

struct Local {
    view: JobView,
    cancel: Arc<AtomicBool>,
}

pub fn connect(ui: &AppWindow) {
    ui.global::<Jobs>().on_cancel(|id| {
        with(move |c| {
            if id as u64 >= LOCAL_BASE {
                if let Some(l) = c.jobs.local.iter().find(|l| l.view.id == id as u64) {
                    l.cancel.store(true, Ordering::Release);
                }
                return;
            }
            c.worker.spawn(move |api| {
                api.delete(&format!("/jobs/{id}"))?;
                Ok(Msg::Apply(Box::new(|_| {})))
            });
        })
    });
}

/// Run a transfer between this computer and the server (`work` gets the
/// progress callback: `(done, total)` bytes, false = cancelled); it is
/// shown with the server's jobs and can be cancelled there. `done` gets the
/// result unless the user cancelled.
pub fn transfer<W, D>(c: &mut Ctx, title: String, channel: Option<String>, work: W, done: D)
where
    W: FnOnce(&Api, &dyn Fn(u64, u64) -> bool) -> Result<Value, String> + Send + 'static,
    D: FnOnce(&mut Ctx, Result<Value, String>) + Send + 'static,
{
    let id = LOCAL_BASE + c.jobs.next_local;
    c.jobs.next_local += 1;
    let cancel = Arc::new(AtomicBool::new(false));
    let view = JobView {
        id,
        kind: "transfer".into(),
        title: title.clone(),
        channel,
        state: "running".into(),
        progress: 0.0,
        message: String::new(),
        result: None,
        eta_secs: None,
        speed: None,
    };
    c.jobs.local.push(Local { view, cancel: cancel.clone() });
    render(c);
    let notify = c.worker.notifier();
    c.worker.spawn(move |api| {
        let start = Instant::now();
        let shown = std::sync::Mutex::new(None::<Instant>);
        let progress = |sent: u64, total: u64| -> bool {
            if cancel.load(Ordering::Acquire) {
                return false;
            }
            let mut last = shown.lock().unwrap_or_else(|e| e.into_inner());
            if last.is_none_or(|t| t.elapsed() >= Duration::from_millis(250)) || sent == total {
                *last = Some(Instant::now());
                let speed = sent as f64 / start.elapsed().as_secs_f64().max(0.001);
                let eta = (speed > 1.0 && total > sent).then(|| ((total - sent) as f64 / speed) as u64);
                let frac = if total > 0 { sent as f32 / total as f32 } else { 0.0 };
                notify(Msg::Apply(Box::new(move |c| {
                    if let Some(l) = c.jobs.local.iter_mut().find(|l| l.view.id == id) {
                        l.view.progress = frac;
                        l.view.speed = Some(speed);
                        l.view.eta_secs = eta;
                    }
                    render(c);
                })));
            }
            true
        };
        let r = work(api, &progress);
        Ok(Msg::Apply(Box::new(move |c| {
            c.jobs.local.retain(|l| l.view.id != id);
            render(c);
            match r {
                Err(e) if e == CANCELLED => c.toast(format!("{title}: отменено"), false),
                r => done(c, r),
            }
        })))
    });
}

/// Remember a job started here (its completion gets a follow-up).
pub fn started(c: &mut Ctx, job: u64) {
    c.jobs.mine.insert(job);
    c.jobs.running.insert(job);
}

/// Remember a job started here and what to do when it ends (instead of the
/// usual report).
pub fn then(c: &mut Ctx, job: u64, f: impl FnOnce(&mut Ctx, &JobView) + 'static) {
    started(c, job);
    c.jobs.follow.insert(job, Box::new(f));
}

/// The job as it is now, unless it is gone from the server's list.
pub fn find(c: &Ctx, job: u64) -> Option<&JobView> {
    c.jobs.last.iter().find(|j| j.id == job)
}

pub(super) fn state_text(j: &JobView) -> String {
    match j.state.as_str() {
        "running" => {
            let mut parts = vec![format!("{:.0} %", j.progress * 100.0)];
            if !j.message.is_empty() {
                parts.push(j.message.clone());
            }
            if let Some(s) = j.speed {
                parts.push(format!("{}/с", crate::fmt::bytes(s as u64)));
            }
            if let Some(t) = j.eta_secs {
                parts.push(format!("осталось {}", crate::fmt::left(t)));
            }
            parts.join(" · ")
        }
        "done" => "Готово".into(),
        "cancelled" => "Отменено".into(),
        _ => format!("Ошибка: {}", crate::ru::server(&j.message)),
    }
}

pub fn changed(c: &mut Ctx, list: Vec<JobView>) {
    let ended: Vec<&JobView> = list.iter().filter(|j| j.state != "running" && c.jobs.running.contains(&j.id)).collect();
    for j in ended {
        c.jobs.running.remove(&j.id);
        if c.jobs.mine.remove(&j.id) {
            match c.jobs.follow.remove(&j.id) {
                Some(f) => f(c, j),
                None => finished(c, j),
            }
        }
    }
    for j in list.iter().filter(|j| j.state == "running") {
        c.jobs.running.insert(j.id);
    }
    c.jobs.last = list;
    render(c);
    super::videos::jobs_changed(c);
}

/// Server jobs and transfers of this window in the app bar and the list.
fn render(c: &mut Ctx) {
    let mut list = c.jobs.last.clone();
    list.extend(c.jobs.local.iter().map(|l| l.view.clone()));
    let Some(ui) = c.window() else { return };
    let g = ui.global::<Jobs>();
    let running: Vec<&JobView> = list.iter().filter(|j| j.state == "running").collect();
    let progress = if running.is_empty() { 1.0 } else { running.iter().map(|j| j.progress).sum::<f32>() / running.len() as f32 };
    g.set_running(running.len() as i32);
    g.set_progress(progress);
    g.set_summary(
        match running.as_slice() {
            [] => String::new(),
            [one] => match one.eta_secs {
                Some(t) => format!("{:.0} % · {} · {}", one.progress * 100.0, crate::fmt::left(t), one.title),
                None => format!("{:.0} % · {}", one.progress * 100.0, one.title),
            },
            many => format!("{:.0} % · задач: {}", progress * 100.0, many.len()),
        }
        .into(),
    );
    let rows: Vec<JobRow> = list
        .iter()
        .rev()
        .map(|j| JobRow {
            id: j.id as i32,
            title: j.title.as_str().into(),
            channel: j.channel.clone().unwrap_or_default().into(),
            state: j.state.as_str().into(),
            text: state_text(j).into(),
            progress: j.progress,
        })
        .collect();
    g.set_rows(vec_model(rows));
}

/// Follow-up of a job started from this window.
fn finished(c: &mut Ctx, j: &JobView) {
    let result = j.result.clone().unwrap_or_default();
    match (j.state.as_str(), j.kind.as_str()) {
        ("done", "import_media") => {
            let added = result["added"].as_array().map(|a| a.len()).unwrap_or(0);
            let errors = result["errors"].as_array().map(|a| a.len()).unwrap_or(0);
            let text = if errors > 0 {
                format!("Скопировано в медиатеку: {added}, ошибок: {errors}")
            } else {
                format!("Скопировано в медиатеку: {added}")
            };
            c.toast(text, errors > 0);
            if j.channel.as_deref() == c.model.channel.as_deref() {
                c.load_all();
            }
        }
        ("done", "download_media") => {
            let added = result["added"].as_array().map(|a| a.len()).unwrap_or(0);
            let errors: Vec<String> = result["errors"]
                .as_array()
                .map(|a| a.iter().filter_map(|e| e.as_str().map(crate::ru::server)).collect())
                .unwrap_or_default();
            let text = match (added, errors.len()) {
                (n, 0) => format!("Скачано в медиатеку: {n}"),
                (n, e) => format!("Скачано: {n}, не получилось {e}: {}", errors.join("; ")),
            };
            c.toast(text, !errors.is_empty());
            if j.channel.as_deref() == c.model.channel.as_deref() {
                c.load_all();
            }
        }
        ("done", "edit_media") => {
            let text = if result["replaced"].as_bool() == Some(true) {
                "Монтаж готов: файл ролика заменён".to_string()
            } else {
                "Монтаж готов: новый ролик добавлен в медиатеку".to_string()
            };
            c.toast(text, false);
            if j.channel.as_deref() == c.model.channel.as_deref() {
                c.load_all();
            }
        }
        ("failed", "download_media") if super::download::needs_login(&j.message) => {
            c.toast_with("Сайт просит войти в аккаунт, чтобы скачать это видео", "Войти", super::download::open_login);
        }
        (state, "install_ffmpeg") => {
            if state != "done" {
                c.toast(format!("Установка FFmpeg: {}", crate::ru::server(&j.message)), true);
            }
            super::ffmpeg::installed(c, state == "done");
        }
        (state, "install_ytdlp") => {
            if state != "done" {
                c.toast(format!("Установка компонента загрузки: {}", crate::ru::server(&j.message)), true);
            }
            super::download::tool_installed(c, state == "done");
        }
        ("done", "backgrounds") => {
            let added = result["added"].as_array().map(|a| a.len()).unwrap_or(0);
            let errors = result["errors"].as_array().map(|a| a.len()).unwrap_or(0);
            let text = match (added, errors) {
                (0, 0) => "Готовые фоны уже есть в медиатеке (папка «Фоны»)".to_string(),
                (n, 0) => format!("Готовые фоны добавлены в медиатеку: {n} (папка «Фоны»)"),
                (n, e) => format!("Готовые фоны: добавлено {n}, не получилось {e}"),
            };
            c.toast(text, errors > 0);
            if j.channel.as_deref() == c.model.channel.as_deref() {
                c.load_all();
            }
        }
        ("done", "render_video" | "export_air") => {
            let file = result["file"].as_str().unwrap_or_default();
            let warnings: Vec<String> = result["warnings"]
                .as_array()
                .map(|a| a.iter().filter_map(|w| w.as_str().map(crate::ru::server)).collect())
                .unwrap_or_default();
            if warnings.is_empty() {
                c.toast_with(format!("Видео готово: {file}"), "Показать", super::videos::show_files);
            } else {
                c.toast_with(format!("Видео готово: {file}. Обратите внимание: {}", warnings.join("; ")), "Показать", super::videos::show_files);
            }
            super::videos::load_files(c);
            if result["media"].is_string() && j.channel.as_deref() == c.model.channel.as_deref() {
                c.load_all();
            }
        }
        ("done", "export_channel") => {
            let path = result["path"].as_str().unwrap_or_default().to_string();
            c.toast(format!("Экспорт готов: {path}"), false);
        }
        ("done", "import_channel") => {
            let id = result["channel"].as_str().unwrap_or_default().to_string();
            c.toast(format!("Канал «{id}» импортирован"), false);
            c.model.channel = Some(id);
            c.load_channels();
        }
        ("done", _) => c.toast(format!("{}: готово", j.title), false),
        ("cancelled", _) => {
            c.toast(format!("{}: отменено", j.title), false);
            if j.kind == "import_media" || j.kind == "download_media" {
                c.load_all(); // files finished before the cancel stay
            }
        }
        _ => c.toast(format!("{}: {}", j.title, crate::ru::server(&j.message)), true),
    }
}
