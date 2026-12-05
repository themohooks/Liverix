//! Authentication: `Authorization: Bearer <token>` (or `?token=` for
//! WebSocket clients). Without configured tokens, loopback clients get admin
//! access and everyone else is rejected.
//!
//! A server built on this API can replace the token check with its own
//! [`Authority`] (user accounts, per-channel roles): the role of a caller
//! is then resolved for the channel named in the request path, and
//! channels the caller may not see answer "not found".

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, FromRequestParts, OriginalUri};
use axum::http::request::Parts;

use lvx_core::config::Role;

use crate::AppState;
use crate::error::ApiError;

/// Authenticated caller.
#[derive(Debug, Clone)]
pub struct Caller {
    pub name: String,
    /// Role for this request (for the channel in the path, if any).
    pub role: Role,
    /// Channels the caller may see; `None`: all of them.
    pub channels: Option<Arc<HashSet<String>>>,
}

impl Caller {
    /// A caller who sees every channel.
    pub fn new(name: impl Into<String>, role: Role) -> Self {
        Caller { name: name.into(), role, channels: None }
    }

    pub fn require(&self, role: Role) -> Result<(), ApiError> {
        if self.role >= role { Ok(()) } else { Err(ApiError::forbidden(format!("requires {role:?} role"))) }
    }

    /// The caller may see channel `id`.
    pub fn sees(&self, id: &str) -> bool {
        self.channels.as_ref().is_none_or(|c| c.contains(id))
    }

    /// The caller sees every channel (and so may see server-wide data).
    pub fn sees_all(&self) -> bool {
        self.channels.is_none()
    }
}

/// Resolves tokens to callers instead of the static tokens of
/// `liverix.toml`.
pub trait Authority: Send + Sync + 'static {
    /// `channel`: the channel named in the request path (`/channels/{id}/…`),
    /// for which the returned role must hold. `None`: not a valid token.
    fn resolve(&self, token: &str, channel: Option<&str>) -> Option<Caller>;
}

pub(crate) fn token_from(parts: &Parts) -> Option<String> {
    if let Some(h) = parts.headers.get(axum::http::header::AUTHORIZATION).and_then(|v| v.to_str().ok())
        && let Some(t) = h.strip_prefix("Bearer ")
    {
        return Some(t.trim().to_string());
    }
    parts.uri.query().and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("token=").map(str::to_string)))
}

/// The channel id of a `…/channels/{id}/…` path.
pub fn channel_in_path(path: &str) -> Option<String> {
    let mut seg = path.split('/');
    while let Some(s) = seg.next() {
        if s == "channels" {
            return seg.next().filter(|id| !id.is_empty()).map(percent_decode);
        }
    }
    None
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = b.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        match (b[i], hex) {
            (b'%', Some(v)) => {
                out.push(v);
                i += 3;
            }
            (c, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

impl FromRequestParts<AppState> for Caller {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        if let Some(auth) = &state.authority {
            let path =
                parts.extensions.get::<OriginalUri>().map(|u| u.0.path().to_string()).unwrap_or_else(|| parts.uri.path().to_string());
            let channel = channel_in_path(&path);
            let t = token_from(parts).ok_or_else(ApiError::unauthorized)?;
            let caller = auth.resolve(&t, channel.as_deref()).ok_or_else(ApiError::unauthorized)?;
            if let Some(ch) = &channel
                && !caller.sees(ch)
            {
                // do not tell whether the channel exists
                return Err(ApiError::not_found(format!("unknown channel: {ch}")));
            }
            return Ok(caller);
        }
        let tokens = &state.api.tokens;
        if tokens.is_empty() {
            let loopback = parts.extensions.get::<ConnectInfo<SocketAddr>>().is_none_or(|ci| ci.0.ip().is_loopback());
            return if loopback { Ok(Caller::new("local", Role::Admin)) } else { Err(ApiError::unauthorized()) };
        }
        let t = token_from(parts).ok_or_else(ApiError::unauthorized)?;
        tokens
            .iter()
            .find(|k| constant_time_eq(k.token.as_bytes(), t.as_bytes()))
            .map(|k| Caller::new(k.name.clone(), k.role))
            .ok_or_else(ApiError::unauthorized)
    }
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_from_path() {
        assert_eq!(channel_in_path("/api/v1/channels/main/status").as_deref(), Some("main"));
        assert_eq!(channel_in_path("/api/v1/channels/my%20tv").as_deref(), Some("my tv"));
        assert_eq!(channel_in_path("/api/v1/channels"), None);
        assert_eq!(channel_in_path("/api/v1/channels/"), None);
        assert_eq!(channel_in_path("/api/v1/jobs"), None);
    }

    #[test]
    fn visibility() {
        let all = Caller::new("a", Role::Viewer);
        assert!(all.sees("x") && all.sees_all());
        let some = Caller { channels: Some(Arc::new(["x".to_string()].into())), ..all };
        assert!(some.sees("x") && !some.sees("y") && !some.sees_all());
    }
}
