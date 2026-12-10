//! Local HTTP API (REST + WebSocket) for controlling channels.
//!
//! All routes live under `/api/v1`. See `docs/api.md` for the reference.
//!
//! * [`auth`] — bearer tokens and roles
//! * [`error`] — JSON error responses
//! * [`routes`] — REST endpoints grouped by area
//! * [`ws`] — real-time event stream
//! * [`upload`] — resumable file uploads from remote operators

pub mod auth;
pub mod error;
pub mod hls;
pub mod routes;
pub mod upload;
pub mod ws;

use std::net::SocketAddr;
use std::sync::Arc;

use lvx_core::config::ApiConfig;
use lvx_engine::Engine;

/// Shared state for handlers.
#[derive(Clone)]
pub struct AppState {
    pub engine: Arc<Engine>,
    pub api: Arc<ApiConfig>,
    /// Replaces the token check of `liverix.toml` (see [`auth::Authority`]).
    pub authority: Option<Arc<dyn auth::Authority>>,
    /// Uploads in progress.
    pub uploads: Arc<upload::Uploads>,
    /// `GET/PUT /server/settings` are served by the embedding server, which
    /// adds the engine's part through [`routes::server`].
    pub own_server_settings: bool,
}

impl AppState {
    /// State with the API settings of the project.
    pub fn new(engine: Arc<Engine>) -> Self {
        let api = Arc::new(engine.app.api.clone());
        let uploads = Arc::new(upload::Uploads::new(&engine.project_root));
        AppState { engine, api, authority: None, uploads, own_server_settings: false }
    }

    /// Resolve callers with `authority` instead of the configured tokens.
    pub fn with_authority(mut self, authority: Arc<dyn auth::Authority>) -> Self {
        self.authority = Some(authority);
        self
    }

    /// Leave `/server/settings` to the embedding server (it has settings of
    /// its own at that path).
    pub fn with_own_server_settings(mut self) -> Self {
        self.own_server_settings = true;
        self
    }
}

/// Build the router (useful for tests).
pub fn router(state: AppState) -> axum::Router {
    routes::router(state)
}

/// Serve the API until `shutdown` resolves.
pub async fn serve(engine: Arc<Engine>, shutdown: impl std::future::Future<Output = ()> + Send + 'static) -> std::io::Result<()> {
    let api = engine.app.api.clone();
    let addr: SocketAddr = api.bind.parse().map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("api.bind: {e}")))?;
    if !addr.ip().is_loopback() && api.tokens.is_empty() {
        tracing::warn!("API bound to {addr} without tokens: only loopback clients are allowed");
    }
    // channels made before backgrounds existed (or by the CLI) get them now
    for h in engine.channels() {
        if lvx_engine::library::backgrounds::missing(&h) {
            lvx_engine::library::backgrounds::spawn(&engine, h);
        }
    }
    let state = AppState::new(engine);
    let app = router(state).into_make_service_with_connect_info::<SocketAddr>();
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("API listening on http://{addr}/api/v1");
    axum::serve(listener, app).with_graceful_shutdown(shutdown).await
}
