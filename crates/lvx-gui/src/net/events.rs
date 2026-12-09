//! WebSocket event stream (`/api/v1/events`), reconnecting on failure.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::Value;

use super::api::Api;
use super::{Msg, Wake};

/// Ends the stream's thread when dropped (the window connects elsewhere);
/// the server's status message every second lets it notice.
pub struct Events(Arc<AtomicBool>);

impl Drop for Events {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

pub fn start(api: &Api, tx: std::sync::mpsc::Sender<Msg>, wake: Wake) -> Events {
    let url = api.ws_url("/events");
    let token = api.token().map(str::to_string);
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    std::thread::spawn(move || {
        while !stopped.load(Ordering::Relaxed) {
            match request(&url, token.as_deref()).and_then(|r| tungstenite::connect(r).map_err(|e| e.to_string())) {
                Ok((mut ws, _)) => loop {
                    if stopped.load(Ordering::Relaxed) {
                        let _ = ws.close(None);
                        return;
                    }
                    match ws.read() {
                        Ok(tungstenite::Message::Text(t)) => {
                            if let Ok(v) = serde_json::from_str::<Value>(t.as_str()) {
                                // periodic status snapshots are handled by the poller
                                if v["type"] != "status" {
                                    if tx.send(Msg::Event(v)).is_err() {
                                        return;
                                    }
                                    wake();
                                }
                            }
                        }
                        Ok(tungstenite::Message::Close(_)) | Err(_) => break,
                        Ok(_) => {}
                    }
                },
                Err(_) => std::thread::sleep(Duration::from_secs(3)),
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
    Events(stop)
}

fn request(url: &str, token: Option<&str>) -> Result<tungstenite::handshake::client::Request, String> {
    use tungstenite::client::IntoClientRequest;
    let mut r = url.into_client_request().map_err(|e| e.to_string())?;
    if let Some(t) = token
        && let Ok(v) = format!("Bearer {t}").parse()
    {
        r.headers_mut().insert("Authorization", v);
    }
    Ok(r)
}
