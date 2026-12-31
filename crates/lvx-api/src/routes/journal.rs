//! Journal of a channel: every change made through the API (and every
//! operator command) with who made it, the files as they were before, so
//! the channel can be put back as it was; notes for the next shift.
//!
//! `GET /channels/{id}/journal?limit=`, `POST /channels/{id}/journal/note`
//! `{"text"}`, `POST /channels/{id}/journal/{entry}/undo`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::{FromRequestParts, Path, Query, Request, State};
use axum::http::Method;
use axum::middleware::Next;
use axum::response::Response;
use serde::Deserialize;

use lvx_core::config::Role;
use lvx_core::project::ChannelData;
use lvx_core::project::journal::{self, Entry, EntryKind, Snapshot};
use lvx_core::project::proposals;

use super::channel;
use crate::AppState;
use crate::auth::{Caller, channel_in_path};
use crate::error::{ApiError, ApiResult};

/// One lock per channel: changes are recorded one at a time, so each
/// entry holds exactly the files its own request touched.
#[derive(Default)]
pub struct Locks(Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>);

impl Locks {
    fn of(&self, channel: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).entry(channel.to_string()).or_default().clone()
    }
}

/// Changes that wait for approval (with `approvals` on): the channel's
/// documents and media, not live operation (start, skip, macros, graphics
/// on air) and not adding files.
fn needs_approval(label: &str) -> bool {
    !matches!(
        label,
        "Запуск эфира"
            | "Остановка эфира"
            | "Пропуск ролика"
            | "Команда эфира"
            | "Макрос"
            | "Переменная графики"
            | "Добавление в медиатеку"
            | "Импорт в медиатеку"
            | "Проверка медиатеки"
            | "Ночная проверка"
            | "Загрузка с сайта"
            // videos never go on air by themselves
            | "Новый видеоролик"
            | "Изменение видеоролика"
            | "Удаление видеоролика"
    )
}

/// What a request does, for the journal; `None`: it changes nothing worth
/// recording (previews, renders, uploads in progress, the journal itself).
pub(crate) fn describe(method: &Method, rest: &str) -> Option<&'static str> {
    let seg: Vec<&str> = rest.trim_matches('/').split('/').collect();
    let m = method.as_str();
    Some(match (m, seg.as_slice()) {
        ("PUT", [""]) => "Канал: название и настройки",
        ("DELETE", [""]) => "Удаление канала",
        ("PUT" | "DELETE", ["avatar"]) => "Аватар канала",
        ("PUT", ["mirror"]) => "Синхронизация с другим сервером",
        ("PUT", ["mirror", "air"]) => "Перенос эфира",
        ("POST", ["start"]) => "Запуск эфира",
        ("POST", ["stop"]) => "Остановка эфира",
        ("POST", ["skip"]) => "Пропуск ролика",
        ("POST", ["command"]) => "Команда эфира",
        ("POST", ["macros", _, "run"]) => "Макрос",
        ("PUT", ["automation"]) => "Автоматизация",
        ("POST", ["media"]) => "Добавление в медиатеку",
        ("POST", ["media", "import"]) => "Импорт в медиатеку",
        ("POST", ["media", "check"]) => "Проверка медиатеки",
        ("POST", ["night"]) => "Ночная проверка",
        ("POST", ["media", "download"]) => "Загрузка с сайта",
        ("POST", ["media", "folders"]) => "Папки медиатеки",
        ("POST", ["media", "categories"]) => "Категории медиатеки",
        ("POST", ["media", _, "sponsor"]) => "Спонсорские метки",
        ("POST", ["media", _, "edit"]) => "Монтаж ролика",
        ("PUT", ["media", _]) => "Изменение ролика",
        ("DELETE", ["media", _]) => "Удаление ролика",
        ("POST", ["playlists"]) => "Новый плейлист",
        ("PUT", ["playlists", _]) => "Изменение плейлиста",
        ("DELETE", ["playlists", _]) => "Удаление плейлиста",
        ("POST", ["playlists", _, "entries"]) => "Добавление в плейлист",
        ("DELETE", ["playlists", _, "entries", _]) => "Удаление из плейлиста",
        ("POST", ["playlists", _, "move"]) => "Порядок в плейлисте",
        ("POST", ["playlists", _, "m3u"]) => "Импорт M3U в плейлист",
        ("POST", ["videos"]) => "Новый видеоролик",
        ("PUT", ["videos", _]) => "Изменение видеоролика",
        ("DELETE", ["videos", _]) => "Удаление видеоролика",
        ("PUT", ["schedules"]) => "Расписание",
        ("PUT", ["rules"]) => "Правила",
        ("PUT", ["graphics"]) => "Графика",
        ("PUT", ["config"]) => "Настройки канала",
        ("PUT", ["var", _]) => "Переменная графики",
        _ => return None,
    })
}

/// A command's own words: `{"cmd":"play_now","media":"x"}` → "Сразу в эфир: x".
fn command_detail(body: &[u8]) -> String {
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) else { return String::new() };
    let s = |k: &str| v.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_string();
    match s("cmd").as_str() {
        "start" => "Запуск".into(),
        "stop" => "Остановка".into(),
        "skip" => "Пропуск ролика".into(),
        "restart" => "Ролик сначала".into(),
        "restart_schedule" => "Сетка запущена с самого начала".into(),
        "restart_encoder" => "Перезапуск кодировщика".into(),
        "seek" => "Перемотка".into(),
        "manual" => if v.get("enabled").and_then(|x| x.as_bool()).unwrap_or(false) {
            "Ручной режим"
        } else {
            "Возврат к расписанию"
        }
        .into(),
        "standby" => "Заставка".into(),
        "maintenance" => "Эфир прерван на профилактику".into(),
        "resume" => match s("media") {
            m if m.is_empty() => "Эфир возобновлён по расписанию".into(),
            m => format!("Эфир возобновлён: {m}"),
        },
        "play_now" => format!("Сразу в эфир: {}", s("media")),
        "play_item" => "Ролик из эфирного листа сейчас".into(),
        "skip_item" => "Ролик пропущен в очереди".into(),
        "queue" => format!("В очередь: {}", s("media")),
        "clear_queue" => "Очередь очищена".into(),
        "ad_break" => format!("Рекламная пауза {}", s("ad_break")),
        "graphic" => format!("Графика «{}»: {}", s("element"), v.get("action").map(|a| a.to_string()).unwrap_or_default()),
        "graphic_auto" => format!("Графика «{}» по правилам", s("element")),
        "set_var" => format!("Переменная {{{}}}", s("key")),
        "switch_schedule" => "Смена расписания".into(),
        "run_macro" => format!("Макрос {}", s("id")),
        other => other.to_string(),
    }
}

/// Middleware: records changes to a channel in its journal.
pub async fn record(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let Some(id) = channel_in_path(&path) else { return next.run(req).await };
    let rest = path.split_once(&format!("/channels/{id}")).map_or("", |(_, r)| r).to_string();
    let Some(label) = describe(req.method(), &rest) else { return next.run(req).await };
    let Ok(ch) = channel(&state, &id) else { return next.run(req).await };
    let dir: PathBuf = ch.read(|d| d.dir.clone());
    let (mut parts, body) = req.into_parts();
    let caller = Caller::from_request_parts(&mut parts, &state).await.ok();
    let who = caller.as_ref().map_or_else(|| "?".to_string(), |c| c.name.clone());
    // an approved proposal: say whose it was
    let approved = caller
        .as_ref()
        .filter(|c| c.role >= Role::Admin)
        .and_then(|_| parts.headers.get(super::proposals::HEADER))
        .and_then(|v| v.to_str().ok()?.parse::<i64>().ok())
        .and_then(|id| proposals::list(&dir).into_iter().find(|p| p.id == id));
    if let Some(c) = &caller
        && c.role == Role::Operator
        && needs_approval(label)
        && ch.read(|d| d.config.approvals)
    {
        return super::proposals::propose(&state, &id, &dir, &parts, body, label, &c.name).await;
    }
    // the command itself says more than "command"
    let (body, detail) = if rest.trim_matches('/') == "command" {
        match axum::body::to_bytes(body, 1 << 20).await {
            Ok(b) => {
                let d = command_detail(&b);
                (axum::body::Body::from(b), d)
            }
            Err(_) => return ApiError::bad_request("command body too large").into_response_ok(),
        }
    } else {
        (body, String::new())
    };
    let lock = state.journal.of(&id);
    let _g = lock.lock().await;
    let snap_dir = dir.clone();
    let before = tokio::task::spawn_blocking(move || Snapshot::take(&snap_dir)).await.unwrap_or_default();
    let resp = next.run(Request::from_parts(parts, body)).await;
    if !resp.status().is_success() || label == "Удаление канала" {
        return resp;
    }
    let detail = match approved {
        Some(p) => format!("предложение {} от {} одобрено", p.at.format("%d.%m %H:%M"), p.who),
        None => detail,
    };
    let entry = Entry {
        id: 0,
        at: chrono::Local::now().naive_local(),
        who,
        kind: EntryKind::Action,
        action: label.to_string(),
        detail,
        files: vec![],
    };
    let _ = tokio::task::spawn_blocking(move || {
        // renamed: the channel lives elsewhere now
        if !lvx_core::project::files::exists(&dir.join("channel.toml")) {
            return;
        }
        let changed = before.changed(&Snapshot::take(&dir));
        if let Err(e) = journal::record(&dir, entry, &changed) {
            tracing::warn!("journal: {e}");
        }
    })
    .await;
    resp
}

trait IntoResponseOk {
    fn into_response_ok(self) -> Response;
}

impl IntoResponseOk for ApiError {
    fn into_response_ok(self) -> Response {
        axum::response::IntoResponse::into_response(self)
    }
}

#[derive(Deserialize)]
pub struct ListQuery {
    #[serde(default)]
    pub limit: Option<usize>,
}

/// `GET /channels/{id}/journal`: newest first.
pub async fn list(State(s): State<AppState>, c: Caller, Path(id): Path<String>, Query(q): Query<ListQuery>) -> ApiResult<Json<Vec<Entry>>> {
    c.require(Role::Viewer)?;
    let dir = channel(&s, &id)?.read(|d| d.dir.clone());
    let mut all = tokio::task::spawn_blocking(move || journal::entries(&dir)).await.unwrap_or_default();
    all.reverse();
    all.truncate(q.limit.unwrap_or(300).clamp(1, 5000));
    Ok(Json(all))
}

#[derive(Deserialize)]
pub struct NoteBody {
    #[serde(default)]
    pub text: String,
    /// The shift is handed over: the note closes it, with a count of what
    /// was done since the previous handover.
    #[serde(default)]
    pub handover: bool,
}

/// Action of a handover entry.
pub const HANDOVER: &str = "Передача смены";

/// What the journal holds since the previous handover.
fn shift_summary(entries: &[Entry]) -> String {
    let since: Vec<&Entry> = entries.iter().rev().take_while(|e| e.action != HANDOVER).collect();
    let changes = since.iter().filter(|e| e.kind != EntryKind::Note).count();
    let notes = since.iter().filter(|e| e.kind == EntryKind::Note).count();
    let mut who: Vec<&str> = since.iter().map(|e| e.who.as_str()).collect();
    who.sort();
    who.dedup();
    let mut s = format!("За смену: изменений {changes}, заметок {notes}");
    if let Some(first) = since.last() {
        s += &format!(", с {}", first.at.format("%d.%m %H:%M"));
    }
    if !who.is_empty() {
        s += &format!(" · {}", who.join(", "));
    }
    s
}

/// `POST /channels/{id}/journal/note`: a note for the next shift, or the
/// handover of the shift (`handover`).
pub async fn note(State(s): State<AppState>, c: Caller, Path(id): Path<String>, Json(b): Json<NoteBody>) -> ApiResult<Json<Entry>> {
    c.require(Role::Operator)?;
    let mut text = b.text.trim().to_string();
    if text.is_empty() && !b.handover {
        return Err(ApiError::bad_request("empty note"));
    }
    let dir = channel(&s, &id)?.read(|d| d.dir.clone());
    let lock = s.journal.of(&id);
    let _g = lock.lock().await;
    if b.handover {
        let summary = shift_summary(&journal::entries(&dir));
        text = if text.is_empty() { summary } else { format!("{text}\n{summary}") };
    }
    let e = Entry {
        id: 0,
        at: chrono::Local::now().naive_local(),
        who: c.name.clone(),
        kind: EntryKind::Note,
        action: if b.handover { HANDOVER } else { "Заметка смены" }.into(),
        detail: text,
        files: vec![],
    };
    Ok(Json(journal::record(&dir, e, &Default::default())?))
}

/// `POST /channels/{id}/journal/{entry}/undo`: the channel as it was
/// before that entry (later changes to the same files go too). The undo is
/// itself an entry, so it can be undone.
pub async fn undo(State(s): State<AppState>, c: Caller, Path((id, entry)): Path<(String, i64)>) -> ApiResult<Json<Entry>> {
    c.require(Role::Admin)?;
    let ch = channel(&s, &id)?;
    let dir = ch.read(|d| d.dir.clone());
    let lock = s.journal.of(&id);
    let _g = lock.lock().await;
    let what = journal::entries(&dir).into_iter().find(|e| e.id == entry).ok_or_else(|| ApiError::not_found("journal entry"))?;
    let before = Snapshot::take(&dir);
    let state = journal::state_before(&dir, entry)?;
    if state.is_empty() {
        return Err(ApiError::bad_request("с этого момента в файлах канала ничего не менялось"));
    }
    journal::apply(&dir, &state)?;
    let data = match ChannelData::load(&dir) {
        Ok(d) => d,
        Err(e) => {
            // put the files back as they were: nothing changes
            let back = before.0.iter().map(|(k, v)| (k.clone(), v.as_ref().map(|b| String::from_utf8_lossy(b).into_owned()))).collect();
            journal::apply(&dir, &back)?;
            return Err(ApiError::bad_request(format!("откат не удался: {e}")));
        }
    };
    ch.modify(|d| {
        *d = data;
        Ok(())
    })
    .await?;
    let changed = before.changed(&Snapshot::take(&dir));
    let e = Entry {
        id: 0,
        at: chrono::Local::now().naive_local(),
        who: c.name.clone(),
        kind: EntryKind::Undo,
        action: "Откат".into(),
        detail: format!("как было до «{}» ({}, {})", what.action, what.at.format("%d.%m %H:%M:%S"), what.who),
        files: vec![],
    };
    Ok(Json(journal::record(&dir, e, &changed)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_changes_and_skips_previews() {
        assert_eq!(describe(&Method::PUT, "/schedules"), Some("Расписание"));
        assert_eq!(describe(&Method::DELETE, "/media/abc"), Some("Удаление ролика"));
        assert_eq!(describe(&Method::POST, "/macros/m1/run"), Some("Макрос"));
        assert_eq!(describe(&Method::GET, "/schedules"), None);
        assert_eq!(describe(&Method::POST, "/graphics/render"), None);
        assert_eq!(describe(&Method::POST, "/plan"), None);
        assert_eq!(describe(&Method::POST, "/journal/note"), None);
        assert_eq!(describe(&Method::PUT, ""), Some("Канал: название и настройки"));
    }

    #[test]
    fn handover_counts_the_shift() {
        let at = chrono::NaiveDate::from_ymd_opt(2026, 12, 14).unwrap().and_hms_opt(8, 0, 0).unwrap();
        let e = |who: &str, kind, action: &str| Entry {
            id: 0,
            at,
            who: who.into(),
            kind,
            action: action.into(),
            detail: String::new(),
            files: vec![],
        };
        let list = vec![
            e("Ольга", EntryKind::Action, "Расписание"),
            e("Ольга", EntryKind::Note, HANDOVER),
            e("Анна", EntryKind::Action, "Правила"),
            e("Пётр", EntryKind::Undo, "Откат"),
            e("Анна", EntryKind::Note, "Заметка смены"),
        ];
        assert_eq!(shift_summary(&list), "За смену: изменений 2, заметок 1, с 14.12 08:00 · Анна, Пётр");
        assert_eq!(shift_summary(&[]), "За смену: изменений 0, заметок 0");
    }

    #[test]
    fn commands_in_words() {
        assert_eq!(command_detail(br#"{"cmd":"play_now","media":"intro"}"#), "Сразу в эфир: intro");
        assert_eq!(command_detail(br#"{"cmd":"manual","enabled":true}"#), "Ручной режим");
        assert_eq!(command_detail(b"nope"), "");
    }
}
