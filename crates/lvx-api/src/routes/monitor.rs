//! Listening to the air: `GET /channels/{id}/monitor.pcm` streams the
//! channel's outgoing audio as raw PCM (s16le, 48 kHz, stereo) for as long
//! as the client reads. A client that falls behind skips ahead; nothing it
//! does can hold the broadcast up (see `lvx_engine::channel::monitor`).

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use tokio::sync::broadcast::error::RecvError;

use lvx_core::config::Role;
use lvx_engine::channel::monitor::{CHANNELS, CHUNK, RATE};

use super::channel;
use crate::AppState;
use crate::auth::Caller;
use crate::error::{ApiError, ApiResult};

/// No audio for this long: a chunk of silence is sent instead.
const IDLE: std::time::Duration = std::time::Duration::from_secs(1);
static SILENCE: [u8; CHUNK] = [0; CHUNK];

pub async fn pcm(State(s): State<AppState>, c: Caller, Path(id): Path<String>) -> ApiResult<Response> {
    c.require(Role::Viewer)?;
    let ch = channel(&s, &id)?;
    let rx = ch.shared.monitor.as_ref().ok_or_else(|| ApiError::not_found("air monitor is not available"))?.subscribe();
    tracing::debug!(channel = %id, user = %c.name, "listening to the air");
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        loop {
            match tokio::time::timeout(IDLE, rx.recv()).await {
                // the air is silent or stopped: silence keeps the connection (and
                // the client's read timeout) alive
                Err(_) => return Some((Ok(axum::body::Bytes::from_static(&SILENCE)), rx)),
                Ok(Ok(chunk)) => return Some((Ok::<_, std::io::Error>(axum::body::Bytes::copy_from_slice(&chunk)), rx)),
                // fell behind: carry on from the newest audio
                Ok(Err(RecvError::Lagged(_))) => continue,
                Ok(Err(RecvError::Closed)) => return None,
            }
        }
    });
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_string()),
            (header::CACHE_CONTROL, "no-store".to_string()),
            (header::HeaderName::from_static("x-lvx-pcm"), format!("s16le;rate={RATE};channels={CHANNELS}")),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}
