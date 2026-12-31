//! Blocking HTTP client for the Liverix API.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

/// The server answered 401: the session ended (signed out, password
/// changed, user removed).
static SESSION_LOST: AtomicBool = AtomicBool::new(false);

/// Was the session lost since the last call? (Clears the mark.)
pub fn take_session_lost() -> bool {
    SESSION_LOST.swap(false, Ordering::AcqRel)
}

#[derive(Clone)]
pub struct Api {
    pub base: String,
    token: Option<String>,
    agent: ureq::Agent,
    /// Revision tag of each document as last read (`ETag`); a save sends
    /// it back (`If-Match`), so a save over someone else's changes is
    /// refused instead of silently replacing them.
    etags: Arc<Mutex<HashMap<String, String>>>,
    /// Not the server the window works with: losing this session does not
    /// sign the window out.
    aside: bool,
}

impl Api {
    pub fn new(base: &str, token: Option<String>) -> Self {
        let cfg = ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(Duration::from_secs(20))).build();
        Api {
            base: base.trim_end_matches('/').to_string(),
            token,
            agent: ureq::Agent::new_with_config(cfg),
            etags: Default::default(),
            aside: false,
        }
    }

    /// A client for a place other than the one the window works with.
    pub fn aside(base: &str, token: Option<String>) -> Self {
        Api { aside: true, ..Api::new(base, token) }
    }

    /// The same client with a longer timeout, for requests where the
    /// server itself waits on the internet (font downloads).
    pub fn patient(&self, secs: u64) -> Api {
        let cfg = ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(Duration::from_secs(secs))).build();
        Api {
            base: self.base.clone(),
            token: self.token.clone(),
            agent: ureq::Agent::new_with_config(cfg),
            etags: self.etags.clone(),
            aside: self.aside,
        }
    }

    fn remember_etag(&self, path: &str, res: &Result<ureq::http::Response<ureq::Body>, ureq::Error>) {
        let Ok(r) = res else { return };
        if !r.status().is_success() {
            return;
        }
        let mut map = self.etags.lock().unwrap_or_else(|e| e.into_inner());
        match r.headers().get("etag").and_then(|v| v.to_str().ok()) {
            Some(tag) => {
                map.insert(path.to_string(), lvx_core::revision::plain(tag));
            }
            None => {
                map.remove(path);
            }
        }
    }

    fn etag(&self, path: &str) -> Option<String> {
        self.etags.lock().unwrap_or_else(|e| e.into_inner()).get(path).cloned()
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}/api/v1{path}", self.base)
    }

    /// WebSocket URL for the event stream (`wss://` for an HTTPS server).
    pub fn ws_url(&self, path: &str) -> String {
        self.url(path).replacen("http://", "ws://", 1).replacen("https://", "wss://", 1)
    }

    /// The session token (sent in the `Authorization` header, also for the
    /// event stream: a query string would end up in proxy logs).
    pub fn token(&self) -> Option<&str> {
        self.token.as_deref()
    }

    /// The answer to a change that waits for approval.
    pub const PROPOSED: &str = "Отправлено на одобрение: изменение вступит в силу, когда его одобрит продюсер";

    fn finish(&self, res: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<Vec<u8>, String> {
        let mut res = res.map_err(|e| format!("Нет связи с сервером: {e}"))?;
        let status = res.status().as_u16();
        let body = res.body_mut().with_config().limit(64 * 1024 * 1024).read_to_vec().map_err(|e| e.to_string())?;
        if status == 401 && !self.aside {
            SESSION_LOST.store(true, Ordering::Release);
        }
        // kept as a proposal (approvals on): not applied, so not "saved"
        if status == 202 && serde_json::from_slice::<Value>(&body).is_ok_and(|v| v.get("proposal").is_some()) {
            return Err(Self::PROPOSED.to_string());
        }
        if status >= 400 {
            let text = String::from_utf8_lossy(&body).to_string();
            let msg = serde_json::from_str::<Value>(&text).ok().and_then(|v| v["error"].as_str().map(str::to_string)).unwrap_or(text);
            return Err(humanize(status, &msg));
        }
        Ok(body)
    }

    pub fn get_bytes(&self, path: &str) -> Result<Vec<u8>, String> {
        let mut r = self.agent.get(self.url(path));
        if let Some(t) = &self.token {
            r = r.header("Authorization", format!("Bearer {t}"));
        }
        let res = r.call();
        self.remember_etag(path, &res);
        self.finish(res)
    }

    pub fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, String> {
        serde_json::from_slice(&self.get_bytes(path)?).map_err(|e| format!("bad response from {path}: {e}"))
    }

    fn send<B: Serialize>(&self, method: &str, path: &str, body: &B) -> Result<Value, String> {
        let json = serde_json::to_string(body).map_err(|e| e.to_string())?;
        let url = self.url(path);
        let mut r = match method {
            "PUT" => self.agent.put(url),
            _ => self.agent.post(url),
        }
        .header("content-type", "application/json");
        if let Some(t) = &self.token {
            r = r.header("Authorization", format!("Bearer {t}"));
        }
        if method == "PUT"
            && let Some(tag) = self.etag(path)
        {
            r = r.header("If-Match", tag);
        }
        let res = r.send(json.as_str());
        if method == "PUT" {
            self.remember_etag(path, &res);
        }
        let bytes = self.finish(res)?;
        Ok(serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    /// POST returning the raw body (images).
    pub fn post_bytes<B: Serialize>(&self, path: &str, body: &B) -> Result<Vec<u8>, String> {
        self.post_bytes_header(path, body, "content-type").map(|(bytes, _)| bytes)
    }

    /// Image preview metadata without a second HTTP request.
    pub fn post_bytes_header<B: Serialize>(&self, path: &str, body: &B, header: &str) -> Result<(Vec<u8>, Option<String>), String> {
        let json = serde_json::to_string(body).map_err(|e| e.to_string())?;
        let mut r = self.agent.post(self.url(path)).header("content-type", "application/json");
        if let Some(t) = &self.token {
            r = r.header("Authorization", format!("Bearer {t}"));
        }
        let response = r.send(json.as_str());
        let value = response.as_ref().ok().and_then(|r| r.headers().get(header)).and_then(|v| v.to_str().ok()).map(str::to_string);
        self.finish(response).map(|bytes| (bytes, value))
    }

    /// PUT of raw bytes (pictures).
    pub fn put_bytes(&self, path: &str, content_type: &str, bytes: &[u8]) -> Result<Value, String> {
        let mut r = self.agent.put(self.url(path)).header("content-type", content_type);
        if let Some(t) = &self.token {
            r = r.header("Authorization", format!("Bearer {t}"));
        }
        let out = self.finish(r.send(bytes))?;
        Ok(serde_json::from_slice(&out).unwrap_or(Value::Null))
    }

    pub fn post<B: Serialize>(&self, path: &str, body: &B) -> Result<Value, String> {
        self.send("POST", path, body)
    }

    pub fn put<B: Serialize>(&self, path: &str, body: &B) -> Result<Value, String> {
        self.send("PUT", path, body)
    }

    pub fn delete(&self, path: &str) -> Result<Value, String> {
        let mut r = self.agent.delete(self.url(path));
        if let Some(t) = &self.token {
            r = r.header("Authorization", format!("Bearer {t}"));
        }
        let bytes = self.finish(r.call())?;
        Ok(serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    /// Open a long response (`path` read for as long as it flows): only
    /// connecting and each read are timed, not the whole response.
    pub fn stream(&self, path: &str, read_timeout: Duration) -> Result<ureq::BodyReader<'static>, String> {
        let cfg = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(5)))
            .timeout_recv_response(Some(Duration::from_secs(10)))
            .timeout_recv_body(Some(read_timeout))
            .build();
        let mut r = ureq::Agent::new_with_config(cfg).get(self.url(path));
        if let Some(t) = &self.token {
            r = r.header("Authorization", format!("Bearer {t}"));
        }
        let res = r.call().map_err(|e| format!("Нет связи с сервером: {e}"))?;
        if res.status().as_u16() >= 400 {
            return Err(self.finish(Ok(res)).err().unwrap_or_default());
        }
        Ok(res.into_body().into_with_config().limit(u64::MAX).reader())
    }

    /// Download `path` into the local file `to` (written next to it, then
    /// moved into place), reporting `(done, total)`.
    pub fn download_to(&self, path: &str, to: &std::path::Path, progress: &dyn Fn(u64, u64) -> bool) -> Result<(), String> {
        use std::io::{Read, Write};
        let mut r = self.agent.get(self.url(path));
        if let Some(t) = &self.token {
            r = r.header("Authorization", format!("Bearer {t}"));
        }
        let mut res = r.call().map_err(|e| format!("Нет связи с сервером: {e}"))?;
        let status = res.status().as_u16();
        if status >= 400 {
            return self.finish(Ok(res)).map(|_| ());
        }
        let total = res.headers().get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok()).unwrap_or(0);
        let part = to.with_extension("part");
        let mut out = std::fs::File::create(&part).map_err(|e| format!("{}: {e}", part.display()))?;
        let mut body = res.body_mut().with_config().limit(u64::MAX).reader();
        let mut buf = vec![0u8; 256 * 1024];
        let mut done = 0u64;
        let result = loop {
            match body.read(&mut buf) {
                Ok(0) => break Ok(()),
                Ok(n) => {
                    if let Err(e) = out.write_all(&buf[..n]) {
                        break Err(format!("{}: {e}", part.display()));
                    }
                    done += n as u64;
                    if !progress(done, total) {
                        break Err(super::upload::CANCELLED.into());
                    }
                }
                Err(e) => break Err(format!("Загрузка прервалась: {e}")),
            }
        };
        drop(out);
        match result {
            Ok(()) => std::fs::rename(&part, to).map_err(|e| format!("{}: {e}", to.display())),
            Err(e) => {
                let _ = std::fs::remove_file(&part);
                Err(e)
            }
        }
    }
}

/// `s` for a query string.
pub fn enc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Server error → text for the operator: what failed and every reason,
/// instead of a bare status code.
pub fn humanize(status: u16, msg: &str) -> String {
    let msg = msg.trim();
    if let Some(list) = msg.strip_prefix("validation failed:") {
        let items: Vec<String> = list
            .split("; ")
            .map(|x| {
                let x = x.trim();
                // "schedule/main/day: block 'b' at …": a known message says
                // it in Russian, without the internal location
                let known = x.split_once(": ").map(|(_, m)| (m.trim(), crate::ru::server(m))).filter(|(m, ru)| ru != m);
                format!("• {}", known.map_or_else(|| x.to_string(), |(_, ru)| ru))
            })
            .filter(|x| x.len() > 4)
            .collect();
        return format!(
            "Не сохранено — проверка канала нашла ошибки:
{}",
            items.join(
                "
"
            )
        );
    }
    // channel start (engine pre-flight check)
    if let Some(m) = msg.strip_prefix("validation failed with") {
        return format!(
            "Канал не прошёл проверку перед запуском —{}. Подробности: «Журнал» или `liverix validate`",
            m.replace("error(s); first:", "ошибок, первая:")
        );
    }
    if let Some(m) = msg.strip_prefix("invalid:") {
        return format!("Неверные данные: {}", m.trim());
    }
    // axum's JSON extractor (shape of the document did not match)
    if let Some((_, m)) = msg.split_once("into the target type:") {
        return format!("Сервер не принял данные: {}", m.trim());
    }
    let ru = crate::ru::server(msg);
    // a known message says enough without the status code
    if ru != msg {
        return ru;
    }
    match status {
        401 => "Нет доступа: неверный или отсутствующий токен API".into(),
        403 => format!("Недостаточно прав: {msg}"),
        404 => format!("Не найдено: {msg}"),
        409 if msg.contains("changed by someone else") => "Документ изменён другим оператором — данные обновлены, повторите правку".into(),
        409 => format!("Конфликт: {msg}"),
        _ => format!("Ошибка {status}: {msg}"),
    }
}

#[cfg(test)]
mod tests {
    use super::{Api, humanize};

    /// Behind a proxy that compresses answers (Caddy) the revision comes
    /// back marked with the encoding; a save must name the server's own.
    #[test]
    fn a_save_through_a_compressing_proxy_names_the_real_revision() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let api = Api::new(&format!("http://{}", listener.local_addr().unwrap()), None);
        let server = std::thread::spawn(move || {
            let mut heads = Vec::new();
            for tag in ["\"0a1b-gzip\"", "\"2c3d-zstd\"", "\"4e5f\""] {
                let (mut s, _) = listener.accept().unwrap();
                let (mut head, mut buf) = (Vec::new(), [0u8; 4096]);
                // the body of a save is `{}`
                let whole = |h: &[u8]| if h.starts_with(b"PUT") { h.ends_with(b"\r\n\r\n{}") } else { h.ends_with(b"\r\n\r\n") };
                while !whole(&head) {
                    let n = s.read(&mut buf).unwrap();
                    assert!(n > 0, "the request ended early");
                    head.extend_from_slice(&buf[..n]);
                }
                heads.push(String::from_utf8(head).unwrap().to_lowercase());
                write!(s, "HTTP/1.1 200 OK\r\nETag: {tag}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}").unwrap();
            }
            heads
        });
        let body = serde_json::json!({});
        api.get::<serde_json::Value>("/doc").unwrap();
        api.put("/doc", &body).unwrap();
        api.put("/doc", &body).unwrap();
        let heads = server.join().unwrap();
        assert!(heads[1].contains("if-match: \"0a1b\"\r\n"), "{}", heads[1]);
        assert!(heads[2].contains("if-match: \"2c3d\"\r\n"), "{}", heads[2]);
    }

    #[test]
    fn known_validation_errors_are_in_russian() {
        let t = humanize(400, "validation failed: schedule/main/day: block 'block-2' at 10:00:00 overlaps / is out of order");
        assert!(t.contains("• Блок в 10:00:00 начинается не позже предыдущего"), "{t}");
        assert!(!t.contains("block-2"), "{t}");
    }

    #[test]
    fn validation_errors_are_listed() {
        let t = humanize(400, "validation failed: graphics/rules/a: unknown element 'x'; schedule: bad");
        assert!(t.starts_with("Не сохранено"));
        assert!(
            t.contains(
                "
• graphics/rules/a: unknown element 'x'
• schedule: bad"
            ),
            "{t}"
        );
        assert_eq!(
            humanize(422, "Failed to deserialize the JSON body into the target type: missing field `id`"),
            "Сервер не принял данные: missing field `id`"
        );
    }
}
