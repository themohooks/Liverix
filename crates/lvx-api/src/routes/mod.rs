//! REST routes under `/api/v1`.
//!
//! | area | module |
//! |------|--------|
//! | channels, status, rundown, preview | [`status`] |
//! | listening to the air (PCM) | [`monitor`] |
//! | playback / graphics commands | [`control`] |
//! | media library | [`library`] |
//! | downloads from sites (yt-dlp) | [`download`] |
//! | video editor (frames, render job) | [`edit`] |
//! | playlists | [`playlists`] |
//! | videos made of playlists, export of the air | [`export`] |
//! | schedules, rules, graphics, channel config | [`config`] |
//! | graphics render (draft preview) | [`render`] |
//! | fonts for graphics | [`fonts`] |
//! | media thumbnails | [`thumbs`] |
//! | as-run, statistics, logs | [`reports`] |
//! | background jobs | [`jobs`] |
//! | channel export / import | [`transfer`] |
//! | moving a channel to a server, synchronisation | [`mirror`] |
//! | server settings, backups, storage | [`server`] |
//! | the project's shared media library | [`shared`] |
//! | simulcast premieres of a channel | [`simulcast`] |

pub mod avatar;
pub mod backgrounds;
pub mod config;
pub mod control;
pub mod download;
pub mod edit;
pub mod export;
pub mod files;
pub mod fonts;
pub mod guests;
pub mod jobs;
pub mod journal;
pub mod library;
pub mod mirror;
pub mod monitor;
pub mod play;
pub mod playlists;
pub mod proposals;
pub mod render;
pub mod reports;
pub mod server;
pub mod shared;
pub mod simulcast;
pub mod status;
pub mod styles;
pub mod telegram;
pub mod thumbs;
pub mod transfer;

use axum::Router;
use axum::routing::{get, post, put};
use tower_http::cors::CorsLayer;

use crate::AppState;
use crate::error::ApiResult;
use lvx_engine::ChannelHandle;

/// Resolve a channel id from the path.
pub(crate) fn channel(state: &AppState, id: &str) -> ApiResult<ChannelHandle> {
    Ok(state.engine.channel(id)?)
}

pub fn router(state: AppState) -> Router {
    let ch = Router::new()
        .route("/", put(status::update_channel).delete(status::delete_channel))
        .route("/duplicate", post(status::duplicate_channel))
        .route("/export", post(transfer::export))
        .route("/mirror", get(mirror::manifest).put(mirror::write).layer(axum::extract::DefaultBodyLimit::max(mirror::MAX_BODY)))
        .route("/mirror/read", post(mirror::read).layer(axum::extract::DefaultBodyLimit::max(mirror::MAX_BODY)))
        .route("/mirror/files", post(mirror::files).layer(axum::extract::DefaultBodyLimit::max(mirror::MAX_BODY)))
        .route("/mirror/file", get(mirror::file))
        .route("/mirror/air", get(mirror::get_air).put(mirror::put_air).layer(axum::extract::DefaultBodyLimit::max(mirror::MAX_BODY)))
        .route(
            "/mirror/remote",
            get(mirror::get_remote)
                .put(mirror::put_remote)
                .delete(mirror::delete_remote)
                .layer(axum::extract::DefaultBodyLimit::max(mirror::MAX_BODY)),
        )
        .route("/status", get(status::status))
        .route("/avatar.png", get(avatar::get))
        .route(
            "/avatar",
            put(avatar::put).delete(avatar::delete).layer(axum::extract::DefaultBodyLimit::max(lvx_engine::channel::avatar::MAX_BYTES)),
        )
        .route("/rundown", get(status::rundown))
        .route("/preview.jpg", get(status::preview))
        .route("/monitor.pcm", get(monitor::pcm))
        .route("/plan", get(status::plan_preview).post(status::plan_draft))
        .route("/epg", get(status::epg))
        .route("/validate", get(status::validate))
        .route("/night", get(status::night_report).post(status::night_check))
        .route("/command", post(control::command))
        .route("/journal", get(journal::list))
        .route("/journal/note", post(journal::note))
        .route("/journal/{entry}/undo", post(journal::undo))
        .route("/proposals", get(proposals::list))
        .route("/proposals/{proposal}/approve", post(proposals::approve))
        .route("/proposals/{proposal}/reject", post(proposals::reject))
        .route("/proposals/{proposal}/withdraw", post(proposals::withdraw))
        .route("/start", post(control::start))
        .route("/stop", post(control::stop))
        .route("/skip", post(control::skip))
        .route("/automation", get(config::get_automation).put(config::put_automation))
        .route("/simulcast", get(simulcast::get))
        .route("/macros/{macro}/run", post(control::run_macro))
        .route("/media", get(library::list).post(library::add))
        .route("/media/import", post(library::import))
        .route("/media/check", post(library::check))
        .route("/media/download", post(download::download))
        .route("/media/download/probe", post(download::probe))
        .route("/media/{media}/sponsor", post(download::sponsor_refresh))
        .route("/media/folders", get(library::folders).post(library::folder_op))
        .route("/media/folder-icons", get(library::folder_icons))
        .route("/media/categories", get(library::categories).post(library::category_op))
        .route("/media/{media}/play/audio.pcm", get(play::audio))
        .route("/media/{media}/play/video.mjpeg", get(play::video))
        .route("/media/{media}/play/waveform.png", get(play::waveform))
        .route("/media/{media}/thumb.jpg", get(thumbs::thumb))
        .route("/media/{media}/preview.jpg", post(thumbs::preview))
        .route("/media/{media}/edit", post(edit::render))
        .route("/media/{media}/edit/frame.jpg", post(edit::frame))
        .route("/media/{media}/edit/waveform.png", get(edit::waveform))
        .route("/media/{media}", get(library::get_one).put(library::update).delete(library::remove))
        .route("/playlists", get(playlists::list).post(playlists::create))
        .route("/playlists/{pl}", get(playlists::get_one).put(playlists::replace).delete(playlists::remove))
        .route("/playlists/{pl}/entries", post(playlists::add_entry))
        .route("/playlists/{pl}/entries/{idx}", axum::routing::delete(playlists::remove_entry))
        .route("/playlists/{pl}/move", post(playlists::move_entry))
        .route("/playlists/{pl}/m3u", get(playlists::export_m3u).post(playlists::import_m3u))
        .route("/playlists/{pl}/preview", get(playlists::preview))
        .route("/videos", get(export::list).post(export::create))
        .route("/videos/{video}", get(export::get_one).put(export::replace).delete(export::remove))
        .route("/videos/{video}/plan", get(export::plan).post(export::plan_draft))
        .route("/videos/{video}/frame.jpg", get(export::frame).post(export::frame_draft))
        .route("/videos/{video}/render", post(export::render))
        .route("/export/air", post(export::air))
        .route("/export/air/preview", post(export::air_preview))
        .route("/exports", get(export::files))
        .route("/exports/{file}", get(export::download).delete(export::delete_file))
        .route("/smart/preview", post(playlists::preview_query))
        .route("/schedules", get(config::get_schedules).put(config::put_schedules))
        .route("/rules", get(config::get_rules).put(config::put_rules))
        .route("/graphics", get(config::get_graphics).put(config::put_graphics))
        .route("/graphics/render", post(render::render))
        .route("/graphics/live", get(render::live_state))
        .route("/graphics/video", get(render::video))
        .route("/graphics/style-export", post(styles::export))
        .route("/graphics/style-import", post(styles::import))
        .route("/guests", get(guests::list).put(guests::put))
        .route("/guests/{guest}/apply", post(guests::apply))
        .route("/fonts", get(fonts::list).post(fonts::add))
        .route("/graphics/backgrounds", get(backgrounds::plates))
        .route("/graphics/backgrounds/{file}", get(backgrounds::plate_file))
        .route("/fonts/google", post(fonts::google_download))
        .route("/uploads", post(crate::upload::create_for_channel))
        .route("/config", get(config::get_config).put(config::put_config))
        .route("/telegram/test", post(telegram::test))
        .route("/telegram/card.png", post(telegram::card))
        .route("/asrun", get(reports::asrun))
        .route("/stats", get(reports::stats));
    let mut api = Router::new();
    if !state.own_server_settings {
        api = api.route("/server/settings", get(server::get_settings).put(server::put_settings));
    }
    let api = api
        .route("/channels", get(status::channels).post(status::create_channel))
        .route("/events", get(crate::ws::events_all))
        .route("/shared", get(shared::get).put(shared::put))
        .route("/logs", get(reports::logs))
        .route("/fonts/google", get(fonts::google_search))
        .route("/version", get(status::version))
        .route("/telegram/bot", post(telegram::bot))
        .route("/telegram/chats", post(telegram::chats))
        .route("/system", get(status::system))
        .route("/server/backup", post(server::backup_now))
        .route("/server/backups", get(server::backups))
        .route("/server/storage", get(server::storage_usage))
        .route("/server/storage/sweep", post(server::sweep))
        .route("/server/cache/clear", post(server::clear_cache))
        .route("/archives/inspect", post(transfer::inspect))
        .route("/archives/import", post(transfer::import))
        .route("/jobs", get(jobs::list))
        .route("/tools/ytdlp", get(download::status))
        .route("/tools/ytdlp/install", post(download::install))
        .route("/tools/ffmpeg", get(download::ffmpeg_status))
        .route("/tools/ffmpeg/install", post(download::ffmpeg_install))
        .route(
            "/tools/ytdlp/login",
            get(download::get_login)
                .put(download::put_login)
                .layer(axum::extract::DefaultBodyLimit::max(lvx_engine::download::login::MAX_COOKIES * 2)),
        )
        .route("/jobs/{job}", get(jobs::get_one).delete(jobs::cancel))
        .route("/uploads", post(crate::upload::create))
        .route(
            "/uploads/{up}",
            get(crate::upload::get_one)
                .put(crate::upload::put_part)
                .delete(crate::upload::cancel)
                .layer(axum::extract::DefaultBodyLimit::max(crate::upload::MAX_CHUNK)),
        )
        .route("/uploads/{up}/finish", post(crate::upload::finish))
        .route("/fs/list", get(files::list))
        .route("/fs/mkdir", post(files::mkdir))
        .route("/downloads/{file}", get(files::download))
        .route("/graphics/templates", get(files::templates))
        .route("/graphics/templates/{name}", put(files::put_template).delete(files::delete_template))
        .nest("/channels/{id}", ch.route("/events", get(crate::ws::events_channel)))
        .route("/channels/{id}/var/{key}", put(control::set_var));
    let api = api.layer(axum::middleware::from_fn_with_state(state.clone(), journal::record));
    let slot = state.router.clone();
    let r = Router::new().nest("/api/v1", api).layer(axum::middleware::from_fn(measure)).layer(CorsLayer::permissive()).with_state(state);
    let _ = slot.set(r.clone());
    r
}

async fn measure(request: axum::extract::Request, next: axum::middleware::Next) -> axum::response::Response {
    use axum::body::Body;
    use futures_util::StreamExt;
    let (parts, body) = request.into_parts();
    let stream = body.into_data_stream().inspect(|chunk| {
        if let Ok(bytes) = chunk {
            lvx_core::traffic::received(lvx_core::traffic::API, bytes.len() as u64);
        }
    });
    let response = next.run(axum::extract::Request::from_parts(parts, Body::from_stream(stream))).await;
    if response.status() == axum::http::StatusCode::SWITCHING_PROTOCOLS {
        return response;
    }
    response.map(|body| {
        Body::from_stream(body.into_data_stream().inspect(|chunk| {
            if let Ok(bytes) = chunk {
                lvx_core::traffic::sent(lvx_core::traffic::API, bytes.len() as u64);
            }
        }))
    })
}
