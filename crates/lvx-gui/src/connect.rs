//! Signing in to a Liverix server: the connection screen, the list of
//! servers used before (`<config dir>/liverix/servers.json`) and session
//! tokens kept in the system keyring (Windows Credential Manager, macOS
//! Keychain, the Linux kernel keyring).

use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use slint::{ComponentHandle, Model};

use crate::shell::{ConnectWindow, SavedServer};

const KEYRING_SERVICE: &str = "liverix";
const MAX_SERVERS: usize = 8;

/// What the user chose on the connection screen.
#[derive(Debug, Clone, PartialEq)]
pub enum Choice {
    /// Signed in: work with this server.
    Server { base: String, token: String },
    /// Run the broadcast on this computer.
    Local,
    /// The window was closed.
    Cancel,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Servers {
    /// Most recent first.
    pub list: Vec<Server>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Server {
    pub url: String,
    pub user: String,
}

impl Servers {
    fn path() -> Option<PathBuf> {
        dirs::config_dir().map(|d| d.join("liverix").join("servers.json"))
    }

    pub fn load() -> Self {
        Self::path().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(p) = Self::path() else { return };
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        if let Ok(text) = serde_json::to_vec_pretty(self) {
            let _ = std::fs::write(p, text);
        }
    }

    /// Put `s` first.
    fn used(&mut self, s: Server) {
        self.list.retain(|x| !(x.url == s.url && x.user == s.user));
        self.list.insert(0, s);
        self.list.truncate(MAX_SERVERS);
    }
}

/// `host:port` → `http://host:port`, no trailing slash.
pub fn normalize_url(url: &str) -> String {
    let u = url.trim().trim_end_matches('/');
    if u.is_empty() || u.contains("://") { u.to_string() } else { format!("http://{u}") }
}

/// The address is this computer (its files are the server's files).
pub fn is_local_url(url: &str) -> bool {
    let u = url.to_lowercase();
    ["://127.0.0.1", "://localhost", "://[::1]"].iter().any(|h| u.contains(h))
}

fn entry(url: &str, user: &str) -> Option<keyring::Entry> {
    keyring::Entry::new(KEYRING_SERVICE, &format!("{user}@{url}")).ok()
}

fn saved_token(url: &str, user: &str) -> Option<String> {
    entry(url, user)?.get_password().ok().filter(|t| !t.is_empty())
}

fn store_token(url: &str, user: &str, token: &str) {
    if let Some(e) = entry(url, user)
        && let Err(err) = e.set_password(token)
    {
        tracing_warn(&format!("keyring: {err}"));
    }
}

/// Forget the session of `user` on `url` (sign out).
pub fn forget_token(url: &str, user: &str) {
    if let Some(e) = entry(url, user) {
        let _ = e.delete_credential();
    }
}

/// Forget the sessions of every user of `url` (sign out).
pub fn forget_url(url: &str) {
    for s in Servers::load().list.iter().filter(|s| s.url == url) {
        forget_token(&s.url, &s.user);
    }
}

/// The user signed in to `url` most recently.
pub fn user_of(url: &str) -> Option<String> {
    Servers::load().list.into_iter().find(|s| s.url == url).map(|s| s.user)
}

fn tracing_warn(msg: &str) {
    eprintln!("liverix: {msg}");
}

fn agent() -> ureq::Agent {
    ureq::Agent::new_with_config(
        ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(Duration::from_secs(15))).build(),
    )
}

/// The session token still works.
fn token_valid(url: &str, token: &str) -> bool {
    agent()
        .get(format!("{url}/api/v1/auth/me"))
        .header("Authorization", format!("Bearer {token}"))
        .call()
        .is_ok_and(|r| r.status().is_success())
}

/// Sign in; returns the session token.
pub fn login(url: &str, user: &str, password: &str) -> Result<String, String> {
    let body = json!({ "username": user, "password": password }).to_string();
    let mut res = agent()
        .post(format!("{url}/api/v1/auth/login"))
        .header("content-type", "application/json")
        .send(body.as_str())
        .map_err(|e| format!("Нет связи с сервером: {e}"))?;
    let status = res.status().as_u16();
    let v: Value = res.body_mut().read_to_vec().ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
    match status {
        200..=299 => v["token"].as_str().map(str::to_string).ok_or_else(|| "Сервер не выдал токен".to_string()),
        401 | 403 => Err("Неверный логин или пароль".into()),
        404 | 405 => Err("По этому адресу нет сервера Liverix с входом по паролю".into()),
        429 => Err("Слишком много попыток входа, подождите минуту".into()),
        _ => Err(v["error"].as_str().map(|e| format!("Ошибка {status}: {e}")).unwrap_or_else(|| format!("Ошибка {status}"))),
    }
}

/// The token of the most recent session on `url`, if it is still valid.
pub fn resume(url: Option<&str>) -> Option<Choice> {
    let servers = Servers::load();
    let url = url.map(normalize_url);
    let s = servers.list.iter().find(|s| url.as_deref().is_none_or(|u| u == s.url))?;
    let token = saved_token(&s.url, &s.user)?;
    token_valid(&s.url, &token).then(|| Choice::Server { base: s.url.clone(), token })
}

type Done = Box<dyn FnOnce(Choice)>;

thread_local! {
    /// The connection screen while it is open (one at a time) and who
    /// waits for its answer.
    static OPEN: std::cell::RefCell<Option<(ConnectWindow, Option<Done>)>> = const { std::cell::RefCell::new(None) };
}

/// The connection screen is already open: bring it to the front.
pub fn raise_open() -> bool {
    OPEN.with(|o| {
        let o = o.borrow();
        let Some((w, _)) = o.as_ref() else { return false };
        let _ = w.show();
        w.window().set_minimized(false);
        true
    })
}

/// Close the screen and report the choice (once).
fn finish(w: &ConnectWindow, choice: Choice) {
    let _ = w.hide();
    let done = OPEN.with(|o| o.borrow_mut().as_mut().and_then(|(_, d)| d.take()));
    if let Some(f) = done {
        f(choice);
    }
    // not dropped inside its own callback
    slint::Timer::single_shot(Duration::ZERO, || OPEN.with(|o| drop(o.borrow_mut().take())));
}

/// Show the connection screen (blocks until the user signs in or leaves).
/// `url` fills in the address; `message` explains why it is shown (the
/// session ended).
pub fn choose(url: Option<&str>, can_local: bool, message: Option<&str>) -> Result<Choice, String> {
    let result = Rc::new(std::cell::RefCell::new(Choice::Cancel));
    let r = result.clone();
    open(url, can_local, message, move |c| {
        *r.borrow_mut() = c;
        let _ = slint::quit_event_loop();
    })?;
    slint::run_event_loop_until_quit().map_err(|e| e.to_string())?;
    let c = result.borrow().clone();
    Ok(c)
}

/// Open the connection screen next to a running interface (switching
/// servers inside the program); `done` gets the choice once it closes.
pub fn open(url: Option<&str>, can_local: bool, message: Option<&str>, done: impl FnOnce(Choice) + 'static) -> Result<(), String> {
    let servers = Servers::load();
    let w = ConnectWindow::new().map_err(|e| e.to_string())?;
    crate::chrome::wire(&w);
    let rows = |s: &Servers| -> Vec<SavedServer> {
        s.list.iter().map(|x| SavedServer { url: x.url.clone().into(), user: x.user.clone().into() }).collect()
    };
    w.set_servers(Rc::new(slint::VecModel::from(rows(&servers))).into());
    w.set_can_local(can_local);
    let url = url.map(normalize_url).filter(|u| !u.is_empty());
    match url.as_deref().and_then(|u| servers.list.iter().find(|s| s.url == u)).or_else(|| servers.list.first()) {
        Some(s) if url.as_deref().is_none_or(|u| u == s.url) => {
            w.set_url(s.url.clone().into());
            w.set_username(s.user.clone().into());
        }
        _ => w.set_url(url.clone().unwrap_or_default().into()),
    }
    if let Some(m) = message {
        w.set_error(m.into());
    }
    let done: Done = Box::new(done);

    w.window().on_close_requested({
        let weak = w.as_weak();
        move || {
            if let Some(w) = weak.upgrade() {
                finish(&w, Choice::Cancel);
            }
            slint::CloseRequestResponse::HideWindow
        }
    });
    w.on_pick({
        let w = w.as_weak();
        move |i| {
            let Some(w) = w.upgrade() else { return };
            if let Some(s) = w.get_servers().row_data(i as usize) {
                w.set_url(s.url);
                w.set_username(s.user);
                w.set_password("".into());
                w.set_error("".into());
            }
        }
    });
    w.on_forget({
        let w = w.as_weak();
        move |i| {
            let Some(w) = w.upgrade() else { return };
            let mut s = Servers::load();
            if (i as usize) < s.list.len() {
                let x = s.list.remove(i as usize);
                forget_token(&x.url, &x.user);
                s.save();
            }
            w.set_servers(Rc::new(slint::VecModel::from(rows(&s))).into());
        }
    });
    w.on_use_local({
        let weak = w.as_weak();
        move || {
            if let Some(w) = weak.upgrade() {
                finish(&w, Choice::Local);
            }
        }
    });
    w.on_connect({
        let weak = w.as_weak();
        move || {
            let Some(w) = weak.upgrade() else { return };
            let url = normalize_url(&w.get_url());
            let user = w.get_username().trim().to_string();
            let password = w.get_password().to_string();
            w.set_url(url.clone().into());
            w.set_busy(true);
            w.set_error("".into());
            let weak = weak.clone();
            let _ = std::thread::Builder::new().name("lvx-login".into()).spawn(move || {
                let r = login(&url, &user, &password);
                if let Ok(token) = &r {
                    store_token(&url, &user, token);
                    let mut s = Servers::load();
                    s.used(Server { url: url.clone(), user: user.clone() });
                    s.save();
                }
                let _ = weak.upgrade_in_event_loop(move |w| {
                    w.set_busy(false);
                    match r {
                        Ok(token) => finish(&w, Choice::Server { base: url, token }),
                        Err(e) => w.set_error(e.into()),
                    }
                });
            });
        }
    });
    w.show().map_err(|e| e.to_string())?;
    crate::chrome::decorate(w.window());
    OPEN.with(|o| *o.borrow_mut() = Some((w, Some(done))));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_get_a_scheme() {
        assert_eq!(normalize_url(" tv.example.ru:8787/ "), "http://tv.example.ru:8787");
        assert_eq!(normalize_url("https://tv.example.ru"), "https://tv.example.ru");
        assert_eq!(normalize_url(""), "");
    }

    #[test]
    fn recent_server_goes_first() {
        let mut s = Servers::default();
        s.used(Server { url: "a".into(), user: "x".into() });
        s.used(Server { url: "b".into(), user: "x".into() });
        s.used(Server { url: "a".into(), user: "x".into() });
        assert_eq!(s.list.iter().map(|x| x.url.as_str()).collect::<Vec<_>>(), ["a", "b"]);
    }
}
