//! Telegram messages of a channel: rules of its `[telegram]` settings
//! turn events (a programme starts, the encoder fails, …) into messages to
//! chats through a bot, with the text's `{variables}` filled in from the
//! programme and the event, and a picture from the card constructor.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use tokio::sync::{broadcast, watch};

use lvx_core::config::{TelegramCard, TelegramConfig, TelegramRule, TelegramTrigger};
use lvx_core::rundown::{Origin, RundownItem};
use lvx_gfx::card::{Frame, encode_png, render_card};
use lvx_gfx::fonts::FontStore;
use lvx_gfx::images::ImageCache;
use lvx_media::process::encoder::PreviewFrame;

use crate::channel::status::RunState;
use crate::channel::{ChannelShared, ChannelStatus, Event, EventKind, Level, vars};

const API: &str = "https://api.telegram.org";
/// Telegram limits a photo caption to 1024 characters, a message to 4096.
const CAPTION_MAX: usize = 1024;
const TEXT_MAX: usize = 4096;
/// How often "minutes before the programme" is checked.
const CHECK_EVERY: Duration = Duration::from_secs(10);

/// What happened, for the triggers.
#[derive(Default)]
struct Seen {
    program_key: Option<String>,
    encoder_down: bool,
    sent: HashMap<String, Instant>,
    /// (rule, programme start) already announced ahead.
    announced: HashSet<(String, i64)>,
}

/// One message ready to go: everything the sending thread needs.
pub struct Outgoing {
    pub token: String,
    pub chats: Vec<String>,
    pub text: String,
    pub html: bool,
    pub silent: bool,
    pub card: Option<TelegramCard>,
    pub vars: HashMap<String, String>,
    pub frame: PreviewFrame,
    pub root: std::path::PathBuf,
}

/// Watch the channel's events while it exists.
pub async fn run(
    shared: Weak<ChannelShared>,
    mut events: broadcast::Receiver<Event>,
    status: watch::Receiver<ChannelStatus>,
    preview: watch::Receiver<PreviewFrame>,
) {
    let mut seen = Seen::default();
    let mut tick = tokio::time::interval(CHECK_EVERY);
    loop {
        let ev = tokio::select! {
            ev = events.recv() => match ev {
                Ok(ev) => Some(ev),
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return,
            },
            _ = tick.tick() => None,
        };
        let Some(shared) = shared.upgrade() else { return };
        let cfg = shared.data.read().unwrap_or_else(|e| e.into_inner()).config.telegram.clone();
        let st = status.borrow().clone();
        let fired: Vec<(TelegramTrigger, Option<&Event>)> = match &ev {
            Some(ev) => triggers(&mut seen, ev).into_iter().map(|t| (t, Some(ev))).collect(),
            None => vec![(TelegramTrigger::BeforeProgram, None)],
        };
        if !cfg.active() {
            continue;
        }
        for (trigger, ev) in fired {
            for rule in cfg.rules.iter().filter(|r| r.enabled && r.trigger == trigger) {
                if trigger == TelegramTrigger::BeforeProgram && !due_ahead(&mut seen, rule, &st) {
                    continue;
                }
                if rule.cooldown_s > 0 && seen.sent.get(&rule.id).is_some_and(|t| t.elapsed() < Duration::from_secs(rule.cooldown_s.into()))
                {
                    continue;
                }
                seen.sent.insert(rule.id.clone(), Instant::now());
                let vars = message_vars(&shared, &st, ev);
                let out = outgoing(&cfg, rule, vars, preview.borrow().clone(), &shared.root);
                let channel = shared.id.clone();
                tokio::task::spawn_blocking(move || {
                    for e in deliver(&out) {
                        tracing::warn!(channel = %channel, "telegram: {e}");
                    }
                });
            }
        }
    }
}

/// Which triggers an event fires.
fn triggers(seen: &mut Seen, ev: &Event) -> Vec<TelegramTrigger> {
    use TelegramTrigger as T;
    let mut out = vec![];
    match &ev.kind {
        EventKind::Started => out.push(T::AirStarted),
        EventKind::Stopped => {
            seen.program_key = None;
            out.push(T::AirStopped);
        }
        EventKind::ItemStarted { item } => {
            out.push(T::ItemStarted);
            if starts_program(seen, item) {
                out.push(T::ProgramStarted);
            }
        }
        EventKind::EncoderStopped { error: Some(_) } if !seen.encoder_down => {
            seen.encoder_down = true;
            out.push(T::EncoderDown);
        }
        EventKind::EncoderStarted { .. } if seen.encoder_down => {
            seen.encoder_down = false;
            out.push(T::EncoderRestored);
        }
        EventKind::SignalProblem { .. } => out.push(T::SignalProblem),
        _ => {}
    }
    if ev.level == Level::Critical {
        out.push(T::Critical);
    }
    out
}

/// A main item of another block than the programme before it.
fn starts_program(seen: &mut Seen, item: &RundownItem) -> bool {
    if item.origin != Origin::Main {
        return false;
    }
    let key = item.block_key.clone().or_else(|| Some(item.uid.clone()));
    if key == seen.program_key {
        return false;
    }
    seen.program_key = key;
    true
}

/// The next programme is `lead_min` away (once per programme).
fn due_ahead(seen: &mut Seen, rule: &TelegramRule, st: &ChannelStatus) -> bool {
    if st.state == RunState::Stopped {
        return false;
    }
    let (Some(p), Some(ms)) = (&st.next_program, st.time_to_next_program_ms) else { return false };
    let lead = i64::from(rule.lead_min.max(1)) * 60_000;
    if ms <= 0 || ms > lead {
        return false;
    }
    seen.announced.insert((rule.id.clone(), p.start.and_utc().timestamp()))
}

fn message_vars(shared: &ChannelShared, st: &ChannelStatus, ev: Option<&Event>) -> HashMap<String, String> {
    let data = shared.data.read().unwrap_or_else(|e| e.into_inner());
    // the item that just started is on air even if the status lags behind
    let started = ev.and_then(|e| match &e.kind {
        EventKind::ItemStarted { item } => Some(item),
        _ => None,
    });
    let on_air = started.or(st.on_air.as_ref().map(|o| &o.item));
    let mut v = vars::build(&data, on_air, st.next.as_ref(), st.next_program.as_ref(), &HashMap::new());
    let now = chrono::Local::now();
    v.insert("channel_id".into(), shared.id.clone());
    v.insert("time".into(), now.format("%H:%M").to_string());
    v.insert("date".into(), now.format("%d.%m.%Y").to_string());
    if let Some(ms) = st.time_to_next_program_ms {
        v.insert("minutes_to_next_program".into(), (ms.max(0) / 60_000).to_string());
    }
    let s = &st.output.stats;
    v.insert("fps".into(), format!("{:.1}", s.fps));
    v.insert("bitrate".into(), format!("{:.0}", s.bitrate_kbps));
    v.insert("dropped".into(), (s.drop_frames + s.sync_drop_frames).to_string());
    v.insert("event".into(), ev.map(event_text).unwrap_or_else(|| "Скоро программа".into()));
    if let Some(e) = ev {
        let (problem, error) = match &e.kind {
            EventKind::SignalProblem { problem } => (format!("{problem:?}").to_lowercase(), String::new()),
            EventKind::EncoderStopped { error } => (String::new(), error.clone().unwrap_or_default()),
            EventKind::Message { text } => (String::new(), text.clone()),
            _ => Default::default(),
        };
        v.insert("problem".into(), problem);
        v.insert("error".into(), error);
    }
    v
}

/// The event in words.
pub fn event_text(ev: &Event) -> String {
    match &ev.kind {
        EventKind::Started => "Эфир запущен".into(),
        EventKind::Stopped => "Эфир остановлен".into(),
        EventKind::ItemStarted { item } => format!("В эфире: {}", item.title),
        EventKind::EncoderStarted { .. } => "Кодировщик работает".into(),
        EventKind::EncoderStopped { error } => match error {
            Some(e) => format!("Кодировщик остановился: {e}"),
            None => "Кодировщик остановлен".into(),
        },
        EventKind::SignalProblem { problem } => match problem {
            crate::channel::events::SignalProblem::Silence => "Тишина в эфире".into(),
            crate::channel::events::SignalProblem::Black => "Чёрный кадр в эфире".into(),
            crate::channel::events::SignalProblem::Freeze => "Стоп-кадр в эфире".into(),
        },
        EventKind::Message { text } => text.clone(),
        other => format!("{other:?}"),
    }
}

pub fn outgoing(cfg: &TelegramConfig, rule: &TelegramRule, vars: HashMap<String, String>, frame: PreviewFrame, root: &Path) -> Outgoing {
    Outgoing {
        token: cfg.token.trim().to_string(),
        chats: cfg.targets(rule).map(|c| c.id.clone()).collect(),
        text: lvx_core::graphics::render_template(&rule.text, &vars),
        html: rule.html,
        silent: rule.silent,
        card: rule.card.clone(),
        vars,
        frame,
        root: root.to_path_buf(),
    }
}

/// Fonts are found once per project folder (scanning is slow).
fn with_fonts<R>(root: &Path, f: impl FnOnce(&mut FontStore) -> R) -> R {
    static FONTS: Mutex<Option<HashMap<std::path::PathBuf, FontStore>>> = Mutex::new(None);
    let mut g = FONTS.lock().unwrap_or_else(|e| e.into_inner());
    let store = g.get_or_insert_with(HashMap::new).entry(root.to_path_buf()).or_insert_with(|| FontStore::new(root));
    f(store)
}

/// The picture of a message (PNG).
pub fn card_png(card: &TelegramCard, vars: &HashMap<String, String>, frame: &PreviewFrame, root: &Path) -> Option<Vec<u8>> {
    let frame = frame.as_ref().and_then(|f| Frame::decode(f));
    let mut images = ImageCache::new(root);
    let pm = with_fonts(root, |fonts| render_card(card, vars, frame.as_ref(), fonts, &mut images))?;
    encode_png(&pm)
}

/// Send to every chat; returns the errors (empty = all delivered).
pub fn deliver(out: &Outgoing) -> Vec<String> {
    let photo = out.card.as_ref().and_then(|c| card_png(c, &out.vars, &out.frame, &out.root));
    let agent = agent();
    out.chats
        .iter()
        .filter_map(|chat| {
            let r = match &photo {
                Some(png) => send_photo(&agent, &out.token, chat, png, &out.text, out.html, out.silent),
                None => send_message(&agent, &out.token, chat, &out.text, out.html, out.silent),
            };
            r.err().map(|e| format!("{chat}: {e}"))
        })
        .collect()
}

fn agent() -> ureq::Agent {
    let cfg = ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(Duration::from_secs(30))).build();
    ureq::Agent::new_with_config(cfg)
}

fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max { s.to_string() } else { s.chars().take(max - 1).chain(['…']).collect() }
}

fn send_message(agent: &ureq::Agent, token: &str, chat: &str, text: &str, html: bool, silent: bool) -> Result<(), String> {
    if text.trim().is_empty() {
        return Err("пустой текст сообщения".into());
    }
    let mut body = serde_json::json!({ "chat_id": chat, "text": cut(text, TEXT_MAX), "disable_notification": silent });
    if html {
        body["parse_mode"] = "HTML".into();
    }
    let resp = agent
        .post(format!("{API}/bot{token}/sendMessage"))
        .header("content-type", "application/json")
        .send(body.to_string().as_str())
        .map_err(|e| e.to_string())?;
    answer(resp)
}

fn send_photo(agent: &ureq::Agent, token: &str, chat: &str, png: &[u8], caption: &str, html: bool, silent: bool) -> Result<(), String> {
    let boundary = format!("lvx{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
    let mut b: Vec<u8> = Vec::with_capacity(png.len() + 1024);
    let mut field = |name: &str, value: &str| {
        b.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").as_bytes());
    };
    field("chat_id", chat);
    if !caption.trim().is_empty() {
        field("caption", &cut(caption, CAPTION_MAX));
    }
    if html {
        field("parse_mode", "HTML");
    }
    if silent {
        field("disable_notification", "true");
    }
    b.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"photo\"; filename=\"card.png\"\r\nContent-Type: image/png\r\n\r\n")
            .as_bytes(),
    );
    b.extend_from_slice(png);
    b.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let resp = agent
        .post(format!("{API}/bot{token}/sendPhoto"))
        .header("content-type", format!("multipart/form-data; boundary={boundary}"))
        .send(&b[..])
        .map_err(|e| e.to_string())?;
    answer(resp)
}

fn answer(mut resp: ureq::http::Response<ureq::Body>) -> Result<(), String> {
    let status = resp.status();
    let text = resp.body_mut().read_to_string().unwrap_or_default();
    let v: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    if status.is_success() && v["ok"].as_bool() == Some(true) {
        return Ok(());
    }
    Err(v["description"].as_str().map(str::to_string).unwrap_or_else(|| format!("HTTP {status}")))
}

/// Check the token: the bot's @name.
pub fn bot_name(token: &str) -> Result<String, String> {
    let mut resp = agent().get(format!("{API}/bot{}/getMe", token.trim())).call().map_err(|e| e.to_string())?;
    let v: serde_json::Value = serde_json::from_str(&resp.body_mut().read_to_string().unwrap_or_default()).unwrap_or_default();
    match v["result"]["username"].as_str() {
        Some(u) if v["ok"].as_bool() == Some(true) => Ok(format!("@{u}")),
        _ => Err(v["description"].as_str().unwrap_or("неверный токен").to_string()),
    }
}

/// Chats that wrote to the bot lately (to find their ids).
pub fn recent_chats(token: &str) -> Result<Vec<(String, String)>, String> {
    let mut resp = agent().get(format!("{API}/bot{}/getUpdates", token.trim())).call().map_err(|e| e.to_string())?;
    let v: serde_json::Value = serde_json::from_str(&resp.body_mut().read_to_string().unwrap_or_default()).unwrap_or_default();
    if v["ok"].as_bool() != Some(true) {
        return Err(v["description"].as_str().unwrap_or("ошибка Telegram").to_string());
    }
    let mut out: Vec<(String, String)> = vec![];
    for u in v["result"].as_array().into_iter().flatten() {
        let chat = ["message", "channel_post", "my_chat_member", "edited_message"].iter().find_map(|k| u[*k]["chat"].as_object());
        let Some(chat) = chat else { continue };
        let id = chat.get("id").map(|i| i.to_string()).unwrap_or_default();
        let name = ["title", "username", "first_name"].iter().find_map(|k| chat.get(*k).and_then(|n| n.as_str())).unwrap_or("").to_string();
        if !id.is_empty() && !out.iter().any(|(i, _)| *i == id) {
            out.push((id, name));
        }
    }
    Ok(out)
}

/// Shared by the API: a test of one rule right now.
/// `cfg` is the settings as edited (they may not be saved yet).
pub fn test_rule(
    shared: &Arc<ChannelShared>,
    status: &ChannelStatus,
    preview: PreviewFrame,
    cfg: &TelegramConfig,
    rule: &TelegramRule,
) -> Vec<String> {
    if cfg.token.trim().is_empty() {
        return vec!["не задан токен бота".into()];
    }
    if cfg.targets(rule).next().is_none() {
        return vec!["не выбран ни один чат".into()];
    }
    let mut vars = message_vars(shared, status, None);
    vars.insert("event".into(), "Проверка".into());
    deliver(&outgoing(cfg, rule, vars, preview, &shared.root))
}

/// The picture of a rule with the current variables (settings preview).
pub fn preview_card(shared: &Arc<ChannelShared>, status: &ChannelStatus, preview: PreviewFrame, card: &TelegramCard) -> Option<Vec<u8>> {
    let mut vars = message_vars(shared, status, None);
    vars.insert("event".into(), "Проверка".into());
    card_png(card, &vars, &preview, &shared.root)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(uid: &str, block: Option<&str>, origin: Origin) -> RundownItem {
        let mut it: RundownItem = serde_json::from_value(serde_json::json!({
            "uid": uid, "media": uid, "title": uid, "kind": "program", "origin": "main",
            "start": "2026-01-01T00:00:00", "duration_ms": 1000
        }))
        .unwrap();
        it.block_key = block.map(str::to_string);
        it.origin = origin;
        it
    }

    fn ev(kind: EventKind, level: Level) -> Event {
        Event { channel: "c".into(), at: chrono::Local::now().naive_local(), level, kind }
    }

    #[test]
    fn programme_starts_once_per_block_and_encoder_down_once() {
        let mut s = Seen::default();
        let started = |s: &mut Seen, it: RundownItem| triggers(s, &ev(EventKind::ItemStarted { item: it }, Level::Info));
        assert!(started(&mut s, item("a", Some("news"), Origin::Main)).contains(&TelegramTrigger::ProgramStarted));
        assert!(!started(&mut s, item("b", Some("news"), Origin::Main)).contains(&TelegramTrigger::ProgramStarted));
        assert!(!started(&mut s, item("j", None, Origin::Rule)).contains(&TelegramTrigger::ProgramStarted));
        assert!(started(&mut s, item("c", Some("film"), Origin::Main)).contains(&TelegramTrigger::ProgramStarted));

        let down = ev(EventKind::EncoderStopped { error: Some("x".into()) }, Level::Critical);
        let t = triggers(&mut s, &down);
        assert!(t.contains(&TelegramTrigger::EncoderDown) && t.contains(&TelegramTrigger::Critical));
        assert!(!triggers(&mut s, &down).contains(&TelegramTrigger::EncoderDown));
        assert!(
            triggers(&mut s, &ev(EventKind::EncoderStarted { codec: "h264".into() }, Level::Info))
                .contains(&TelegramTrigger::EncoderRestored)
        );
    }

    #[test]
    fn long_captions_are_cut() {
        let s = "я".repeat(2000);
        assert_eq!(cut(&s, CAPTION_MAX).chars().count(), CAPTION_MAX);
        assert_eq!(cut("abc", 10), "abc");
    }
}
