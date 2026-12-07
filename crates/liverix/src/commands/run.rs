//! `run`: headless engine (+ API) until Ctrl+C / service stop.

use std::sync::Arc;

use anyhow::Result;
use tokio::sync::watch;

use lvx_engine::Engine;

use crate::ctx::Ctx;

/// Run until `stop` flips to true (or Ctrl+C).
pub async fn serve(ctx: &Ctx, api: bool, mut stop: watch::Receiver<bool>) -> Result<()> {
    let engine = Arc::new(Engine::start(&ctx.root)?);
    let hls_monitor = tokio::spawn(lvx_api::hls::monitor(engine.clone()));
    let version = lvx_media::hw::ffmpeg_version(&engine.app.ffmpeg.ffmpeg).await;
    match &version {
        Some(v) => tracing::info!("{v}"),
        None => {
            tracing::error!("ffmpeg not found ('{}'); install FFmpeg or set [ffmpeg] ffmpeg in liverix.toml", engine.app.ffmpeg.ffmpeg)
        }
    }
    for ch in engine.channels() {
        tracing::info!(channel = %ch.id(), "channel loaded");
    }
    let (api_stop_tx, api_stop_rx) = tokio::sync::oneshot::channel::<()>();
    let api_task = if api && engine.app.api.enabled {
        let e = engine.clone();
        Some(tokio::spawn(async move {
            if let Err(err) = lvx_api::serve(e, async {
                let _ = api_stop_rx.await;
            })
            .await
            {
                tracing::error!("API stopped: {err}");
            }
        }))
    } else {
        None
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => tracing::info!("interrupted, shutting down"),
        _ = async { while stop.changed().await.is_ok() { if *stop.borrow() { break; } } } => tracing::info!("stop requested"),
    }
    engine.shutdown().await;
    hls_monitor.abort();
    let _ = api_stop_tx.send(());
    if let Some(t) = api_task {
        let _ = t.await;
    }
    Ok(())
}

pub fn run(ctx: &Ctx, api: bool) -> Result<()> {
    let (_tx, rx) = watch::channel(false);
    super::block_on(serve(ctx, api, rx))
}

/// GUI: connect to a server (signing in when it asks for it) or run on this
/// computer, starting an embedded engine first.
#[cfg(feature = "gui")]
pub fn gui(ctx: &Ctx, connect: Option<String>, sign_in: Option<&str>, minimized: bool) -> Result<()> {
    let Some(url) = connect else {
        return gui_local(ctx, minimized);
    };
    let url = (!url.trim().is_empty()).then(|| lvx_gui::normalize_url(&url));
    // a server without logins: an instance with API tokens (`--token`)
    if let Some(u) = &url
        && sign_in.is_none()
        && !needs_login(u)
    {
        return open(ctx, u.clone(), ctx.token.clone(), !lvx_gui::is_local_url(u), minimized);
    }
    let message = match sign_in {
        Some("expired") => Some("Сеанс завершён — войдите снова"),
        Some(_) => Some(""),
        None => None,
    };
    match lvx_gui::choose_server(url.as_deref(), true, message).map_err(|e| anyhow::anyhow!(e))? {
        lvx_gui::Choice::Server { base, token } => open(ctx, base, Some(token), true, minimized),
        lvx_gui::Choice::Cancel => Ok(()),
        lvx_gui::Choice::Local => {
            let root = if ctx.root.join(lvx_core::project::APP_FILE).exists() { ctx.root.clone() } else { crate::desktop::project() };
            let local = Ctx { root, channel: ctx.channel.clone(), token: ctx.token.clone(), json: false };
            if !local.root.join(lvx_core::project::APP_FILE).exists() {
                super::init::run(&local, "main", false)?;
            }
            gui_local(&local, minimized)
        }
    }
}

/// The server signs operators in (it reports the `login` feature).
#[cfg(feature = "gui")]
fn needs_login(url: &str) -> bool {
    crate::api_client::Client::new(url, None, std::time::Duration::from_secs(5))
        .get_json("/version")
        .is_ok_and(|v| v["features"].as_array().is_some_and(|f| f.iter().any(|x| x == "login")))
}

#[cfg(feature = "gui")]
fn open(ctx: &Ctx, base: String, token: Option<String>, remote: bool, minimized: bool) -> Result<()> {
    lvx_gui::run(lvx_gui::GuiOptions {
        base_url: base,
        token,
        channel: ctx.channel.clone(),
        embedded_engine: false,
        project: None,
        remote,
        minimized,
    })
    .map_err(|e| anyhow::anyhow!("GUI error: {e}"))
}

#[cfg(feature = "gui")]
fn gui_local(ctx: &Ctx, minimized: bool) -> Result<()> {
    let project = ctx.project()?;
    // the next start from a shortcut opens the same project
    crate::desktop::remember(&ctx.root);
    let mut embedded_engine = false;
    let base = format!("http://{}", project.app.api.bind.replace("0.0.0.0", "127.0.0.1"));
    let token = ctx.token.clone().or_else(|| project.app.api.tokens.iter().max_by_key(|t| t.role).map(|t| t.token.clone()));
    // embedded engine on a background runtime unless this project's engine
    // is already running; another server on the port is not taken for it
    let running = crate::api_client::Client::new(&base, token.clone(), std::time::Duration::from_secs(1)).get_json("/version").ok();
    if let Some(v) = &running {
        // the engine writes this file when it first reports its id
        let own = std::fs::read_to_string(ctx.root.join(".server_id")).unwrap_or_default();
        if v["server_id"].as_str().is_some_and(|id| id != own.trim()) {
            anyhow::bail!(
                "Адрес {} занят другим сервером Liverix, поэтому эфир на этом компьютере не запустить. Остановите тот сервер или поменяйте [api] bind в {}",
                project.app.api.bind,
                ctx.root.join(lvx_core::project::APP_FILE).display()
            );
        }
    }
    if running.is_none() {
        let (tx, rx) = watch::channel(false);
        let ctx2 = Ctx { root: ctx.root.clone(), channel: ctx.channel.clone(), token: ctx.token.clone(), json: false };
        std::thread::spawn(move || {
            if let Err(e) = super::block_on(serve(&ctx2, true, rx)) {
                tracing::error!("embedded engine failed: {e}");
            }
        });
        std::mem::forget(tx);
        embedded_engine = true;
    }
    lvx_gui::run(lvx_gui::GuiOptions {
        base_url: base,
        token,
        channel: ctx.channel.clone(),
        embedded_engine,
        project: Some(ctx.root.clone()),
        remote: false,
        minimized,
    })
    .map_err(|e| anyhow::anyhow!("GUI error: {e}"))
}
