//! FFmpeg missing on this computer: offer to download a build
//! (lvx_engine::ffmpeg_tool) at start and from the encoder error dialog.

use serde_json::{Value, json};
use slint::ComponentHandle;

use super::Ctx;
use crate::net::Msg;
use crate::shell::App;

/// At start, local mode only: a server is set up by its administrator.
pub fn check(c: &mut Ctx) {
    if c.remote {
        return;
    }
    c.worker.spawn(|api| {
        let r: Result<Value, String> = api.get("/tools/ffmpeg");
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| {
            let Ok(s) = r else { return };
            if s["available"].as_bool().unwrap_or(true) {
                return;
            }
            if s["can_install"].as_bool().unwrap_or(false) {
                c.confirm(
                    "FFmpeg не найден",
                    "Без FFmpeg эфир не запустится. Скачать сборку FFmpeg с GitHub (BtbN FFmpeg-Builds, около 200 МБ) в папку проекта?",
                    "Установить",
                    install,
                );
            } else {
                c.toast("FFmpeg не найден: установите его (macOS: brew install ffmpeg) и перезапустите Liverix", true);
            }
        })))
    });
}

/// Start the install job (its end: [`installed`]).
pub fn install(c: &mut Ctx) {
    if let Some(ui) = c.window() {
        let g = ui.global::<App>();
        if g.get_encoder_error_open() {
            c.ffmpeg_retry = Some(g.get_encoder_error_channel().to_string());
        }
        g.set_encoder_error_open(false);
    }
    c.worker.spawn(|api| {
        let r = api.post("/tools/ffmpeg/install", &json!({}));
        Ok(Msg::Apply(Box::new(move |c: &mut Ctx| match r {
            Ok(r) => super::jobs::started(c, r["job"].as_u64().unwrap_or_default()),
            Err(e) => c.toast(format!("Установка FFmpeg: {}", crate::ru::server(&e)), true),
        })))
    });
}

/// The install job ended: restart the encoders that could not start.
pub fn installed(c: &mut Ctx, ok: bool) {
    if !ok {
        return;
    }
    c.toast("FFmpeg установлен", false);
    // the channel of the error dialog and those left in an error (an
    // autostart that failed); stopped channels stay stopped
    let mut retry: Vec<String> = c.model.channel_info.iter().filter(|e| e.state == "error").map(|e| e.id.clone()).collect();
    if let Some(ch) = c.ffmpeg_retry.take().filter(|ch| !retry.contains(ch)) {
        retry.push(ch);
    }
    for ch in retry {
        super::shell::encoder_command(c, ch, "restart_encoder");
    }
}

/// The encoder error says the program itself is missing.
pub fn is_missing(error: &str) -> bool {
    let e = error.to_ascii_lowercase();
    e.contains("failed to start 'ffmpeg") || e.contains("failed to start 'ffprobe") || e.contains("is ffmpeg installed")
}
