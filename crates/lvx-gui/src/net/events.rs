//! WebSocket event stream (`/api/v1/events`), reconnecting on failure.

use std::time::Duration;

use serde_json::Value;

use super::api::Api;
use super::{Msg, Wake};

pub fn start(api: &Api, tx: std::sync::mpsc::Sender<Msg>, wake: Wake) {
    let url = api.ws_url("/events");
    let token = api.token().map(str::to_string);
    std::thread::spawn(move || {
        loop {
            match request(&url, token.as_deref()).and_then(|r| tungstenite::connect(r).map_err(|e| e.to_string())) {
                Ok((mut ws, _)) => loop {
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
