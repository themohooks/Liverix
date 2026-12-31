//! API smoke tests against a temporary project (no FFmpeg needed: the
//! channel is not started).

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

use lvx_api::{AppState, router};
use lvx_core::config::{ApiToken, Role};
use lvx_core::project::Project;
use lvx_engine::Engine;

fn project(tokens: Vec<ApiToken>) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let mut p = Project::init(dir.path(), "main").unwrap();
    p.app.api.tokens = tokens;
    p.save_app().unwrap();
    let ch = p.channel_mut("main").unwrap();
    ch.config.autostart = false;
    ch.library.upsert(lvx_core::media::MediaItem::new("a", "media/a.mp4", lvx_core::media::MediaKind::Program, lvx_core::Dur::secs(60)));
    ch.save().unwrap();
    dir
}

async fn app(dir: &tempfile::TempDir) -> axum::Router {
    let engine = Arc::new(Engine::start(dir.path()).unwrap());
    router(AppState::new(engine))
}

async fn call(app: &axum::Router, method: &str, uri: &str, token: Option<&str>, body: Option<&str>) -> (StatusCode, String) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    if body.is_some() {
        req = req.header("content-type", "application/json");
    }
    let req = req.body(body.map(|b| Body::from(b.to_string())).unwrap_or_else(Body::empty)).unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

#[tokio::test]
async fn local_access_without_tokens() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    let (st, body) = call(&app, "GET", "/api/v1/channels", None, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("\"channel\":\"main\""));
    let (st, body) = call(&app, "GET", "/api/v1/channels/main/media", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(body.contains("media/a.mp4"));
    let (st, _) = call(&app, "GET", "/api/v1/channels/nope/status", None, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

/// Clips put in or taken out of a playlist reach the rundown, and open
/// windows are told to read the channel again.
#[tokio::test]
async fn playlist_edits_update_the_rundown_and_tell_the_clients() {
    let dir = project(vec![]);
    let mut p = Project::load(dir.path()).unwrap();
    let ch = p.channel_mut("main").unwrap();
    ch.library.upsert(lvx_core::media::MediaItem::new("b", "media/b.mp4", lvx_core::media::MediaKind::Program, lvx_core::Dur::secs(60)));
    ch.playlists = vec![lvx_core::playlist::Playlist::new("day").with_media(&["a"])];
    ch.config.planning.mode = lvx_core::planner::PlanMode::Sequential { playlist: "day".into() };
    ch.save().unwrap();
    let engine = Arc::new(Engine::start(dir.path()).unwrap());
    let mut events = engine.channel("main").unwrap().subscribe();
    let app = router(AppState::new(engine));
    let edits = [
        ("POST", "/api/v1/channels/main/playlists/day/entries", Some(r#"{"media":"b"}"#), true),
        ("DELETE", "/api/v1/channels/main/playlists/day/entries/1", None, false),
    ];
    for (method, uri, body, there) in edits {
        while events.try_recv().is_ok() {}
        let (st, b) = call(&app, method, uri, None, body).await;
        assert!(st.is_success(), "{method} {uri}: {st} {b}");
        let mut told = false;
        while let Ok(ev) = events.try_recv() {
            told |= ev.kind == lvx_engine::channel::EventKind::ChannelReloaded;
        }
        assert!(told, "{method}: no event");
        let planned = async {
            loop {
                let (_, b) = call(&app, "GET", "/api/v1/channels/main/rundown", None, None).await;
                let r: serde_json::Value = serde_json::from_str(&b).unwrap();
                let items = r["items"].as_array().unwrap();
                if !items.is_empty() && items.iter().any(|i| i["media"] == "b") == there {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), planned).await.expect("the rundown follows the playlist");
    }
}

#[tokio::test]
async fn graphic_commands_immediately_publish_the_new_state() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    let graphics = r##"{"elements":[{"id":"logo","type":"rect","color":"#ffffff","width":20,"height":20}],"rules":[{"id":"always","element":"logo"}]}"##;
    let (status, body) = call(&app, "PUT", "/api/v1/channels/main/graphics", None, Some(graphics)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for (command, visible) in [("hide", false), ("show", true), ("auto", true)] {
        let body = if command == "auto" {
            r#"{"cmd":"graphic_auto","element":"logo"}"#.to_string()
        } else {
            format!(r#"{{"cmd":"graphic","element":"logo","action":"{command}"}}"#)
        };
        let (status, response) = call(&app, "POST", "/api/v1/channels/main/command", None, Some(&body)).await;
        assert_eq!(status, StatusCode::OK, "{response}");
        let (_, response) = call(&app, "GET", "/api/v1/channels/main/status", None, None).await;
        let state: serde_json::Value = serde_json::from_str(&response).unwrap();
        let on = state["graphics"].as_array().unwrap().iter().any(|g| g["element"] == "logo");
        assert_eq!(on, visible, "{command}: {response}");
    }
}

#[tokio::test]
async fn roles_are_enforced() {
    let dir = project(vec![
        ApiToken { name: "view".into(), token: "v-token".into(), role: Role::Viewer },
        ApiToken { name: "op".into(), token: "o-token".into(), role: Role::Operator },
    ]);
    let app = app(&dir).await;
    assert_eq!(call(&app, "GET", "/api/v1/channels", None, None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(call(&app, "GET", "/api/v1/channels", Some("bad"), None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(call(&app, "GET", "/api/v1/channels", Some("v-token"), None).await.0, StatusCode::OK);
    assert_eq!(call(&app, "POST", "/api/v1/channels/main/skip", Some("v-token"), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(call(&app, "GET", "/api/v1/channels/main/config", Some("o-token"), None).await.0, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn old_errors_do_not_block_other_documents() {
    let dir = project(vec![]);
    // a playlist with a missing media id: an error that already exists on disk
    let mut p = Project::load(dir.path()).unwrap();
    let ch = p.channel_mut("main").unwrap();
    let mut broken = lvx_core::playlist::Playlist::new("broken");
    broken.entries.push(lvx_core::playlist::PlaylistEntry::new("gone"));
    ch.playlists.push(broken);
    ch.save().unwrap();
    let app = app(&dir).await;
    // saving graphics must still work …
    let (st, body) = call(&app, "PUT", "/api/v1/channels/main/graphics", None, Some(r#"{}"#)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    // … while a new error in the saved document is still rejected and named
    let (st, body) = call(&app, "PUT", "/api/v1/channels/main/graphics", None, Some(r#"{"rules":[{"id":"r","element":"nope"}]}"#)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(body.contains("unknown element 'nope'") && !body.contains("gone"), "{body}");
}

#[tokio::test]
async fn create_channel_while_running() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    let (st, body) = call(&app, "POST", "/api/v1/channels", None, Some(r#"{"id":"second","name":"Второй","copy_from":"main"}"#)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(dir.path().join("channels/second/channel.toml").exists());
    let (_, body) = call(&app, "GET", "/api/v1/channels", None, None).await;
    assert!(body.contains("\"channel\":\"second\""), "{body}");
    let (st, body) = call(&app, "GET", "/api/v1/channels/second/config", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(body.contains("Второй") && body.contains("\"autostart\":false"), "{body}");
    // duplicates and bad ids are rejected
    assert_eq!(call(&app, "POST", "/api/v1/channels", None, Some(r#"{"id":"second"}"#)).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(call(&app, "POST", "/api/v1/channels", None, Some(r#"{"id":"../x"}"#)).await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn playlist_crud_and_plan_preview() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    let (st, body) = call(&app, "POST", "/api/v1/channels/main/playlists", None, Some(r#"{"id":"main","entries":[{"media":"a"}]}"#)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (st, _) = call(&app, "POST", "/api/v1/channels/main/playlists", None, Some(r#"{"id":"bad","entries":[{"media":"zzz"}]}"#)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, body) = call(&app, "POST", "/api/v1/channels/main/playlists/main/entries", None, Some(r#"{"media":"a","index":0}"#)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (_, body) = call(&app, "GET", "/api/v1/channels/main/playlists", None, None).await;
    assert!(body.contains("\"entries\":2"), "{body}");
    assert!(dir.path().join("channels/main/playlists/main.json").exists());
    let (st, body) = call(&app, "GET", "/api/v1/channels/main/plan?hours=2", None, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (st, body) = call(&app, "GET", "/api/v1/channels/main/validate", None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(body.contains("file not found"), "{body}");
}

#[tokio::test]
async fn playlist_ids_cannot_leave_the_playlists_folder() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    let (st, _) = call(&app, "POST", "/api/v1/channels/main/playlists", None, Some(r#"{"id":"..\\..\\..\\..\\test","entries":[]}"#)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = call(&app, "POST", "/api/v1/channels/main/playlists", None, Some(r#"{"id":"../../escape","entries":[]}"#)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    // `..%5C..%5Cescape` = `..\..\escape` in the path
    let (st, _) = call(&app, "PUT", "/api/v1/channels/main/playlists/..%5C..%5Cescape", None, Some(r#"{"id":"x","entries":[]}"#)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = call(&app, "POST", "/api/v1/channels/main/playlists/..%5Cescape/m3u", None, Some("#EXTM3U\n")).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert!(!dir.path().join("escape.json").exists());
    assert!(!dir.path().join("channels/escape.json").exists());
    assert!(!dir.path().join("channels/main/escape.json").exists());
    let (_, body) = call(&app, "GET", "/api/v1/channels/main/playlists", None, None).await;
    assert!(!body.contains("escape"), "{body}");
}

#[tokio::test]
async fn programme_guide() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    let (st, body) = call(&app, "GET", "/api/v1/channels/main/epg?days=1", None, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.starts_with("<?xml") && body.contains("<channel id=\"main\">"), "{body}");
    let (st, body) = call(&app, "GET", "/api/v1/channels/main/epg?format=json&mode=items", None, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(v["programmes"].is_array(), "{body}");
    let (st, _) = call(&app, "GET", "/api/v1/channels/main/epg?format=pdf", None, None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn smart_playlists_preview_and_plan() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    let (st, body) = call(
        &app,
        "POST",
        "/api/v1/channels/main/playlists",
        None,
        Some(r#"{"id":"new","smart":{"order":"newest","max_duration":"00:00:30"}}"#),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (st, body) = call(&app, "GET", "/api/v1/channels/main/playlists/new/preview", None, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("\"count\":0"), "{body}");
    let (st, body) = call(&app, "POST", "/api/v1/channels/main/smart/preview", None, Some(r#"{"kinds":["program"]}"#)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("\"count\":1") && body.contains("\"id\":\"a\""), "{body}");
    let (_, body) = call(&app, "GET", "/api/v1/channels/main/playlists", None, None).await;
    assert!(body.contains("\"smart\":true"), "{body}");
    let (st, _) = call(&app, "POST", "/api/v1/channels/main/playlists", None, Some(r#"{"id":"plain","entries":[{"media":"a"}]}"#)).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call(&app, "GET", "/api/v1/channels/main/playlists/plain/preview", None, None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn plan_with_draft_documents() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    let (st, body) = call(&app, "POST", "/api/v1/channels/main/plan", None, Some(r#"{"hours":2}"#)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("\"items\""), "{body}");
    let (st, body) =
        call(&app, "POST", "/api/v1/channels/main/plan", None, Some(r#"{"from":"2030-01-01T10:00:00","hours":1,"rules":{}}"#)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    // a malformed draft is rejected, never stored
    let (st, _) = call(&app, "POST", "/api/v1/channels/main/plan", None, Some(r#"{"rules":{"rules":"nope"}}"#)).await;
    assert!(st.is_client_error());
}

async fn call_bytes(app: &axum::Router, method: &str, uri: &str, body: &str) -> (StatusCode, Vec<u8>) {
    let req =
        Request::builder().method(method).uri(uri).header("content-type", "application/json").body(Body::from(body.to_string())).unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    (status, axum::body::to_bytes(res.into_body(), 16 << 20).await.unwrap().to_vec())
}

#[tokio::test]
async fn graphics_render_draws_the_draft() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    let cfg = r##"{"config":{"elements":[{"id":"plate","type":"rect","color":"#FF0000","width":200,"height":100,
        "placement":{"anchor":"top_left","x":0,"y":0}}]},"width":480}"##;
    let (st, png) = call_bytes(&app, "POST", "/api/v1/channels/main/graphics/render", cfg).await;
    assert_eq!(st, StatusCode::OK, "{}", String::from_utf8_lossy(&png));
    let img = image::load_from_memory(&png).unwrap().to_rgba8();
    assert_eq!(img.width(), 480);
    // the plate is drawn top-left and the rest of the frame stays transparent
    assert_eq!(img.get_pixel(5, 5).0, [255, 0, 0, 255]);
    assert_eq!(img.get_pixel(470, 260).0[3], 0);
    // half-way through a fade-in the plate is partly transparent
    let cfg = cfg
        .replace(r#""width":480"#, r#""width":480,"t_ms":250"#)
        .replace(r#""y":0}"#, r#""y":0},"animation":{"in":"fade","duration":"500ms"}"#);
    let (st, png) = call_bytes(&app, "POST", "/api/v1/channels/main/graphics/render", &cfg).await;
    assert_eq!(st, StatusCode::OK, "{}", String::from_utf8_lossy(&png));
    let a = image::load_from_memory(&png).unwrap().to_rgba8().get_pixel(5, 5).0[3];
    assert!(a > 0 && a < 255, "alpha {a}");
}

#[tokio::test]
async fn a_plate_past_the_frame_is_returned_whole() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    let cfg = |whole: bool| {
        serde_json::json!({ "config": { "elements": [{ "id": "p", "type": "plate", "color": "#FF0000", "width": 600, "radius": 0,
            "fields": [{ "text": "НАЗВАНИЕ" }], "placement": { "anchor": "top_left", "x": -400, "y": 0 } }] },
            "elements": ["p"], "whole": whole })
        .to_string()
    };
    let render = async |body: String| {
        let req = Request::builder()
            .method("POST")
            .uri("/api/v1/channels/main/graphics/render")
            .header("content-type", "application/json")
            .body(Body::from(body))
            .unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let header = res.headers()["x-lvx-plate-box"].to_str().unwrap().to_string();
        let png = axum::body::to_bytes(res.into_body(), 16 << 20).await.unwrap();
        (header, image::load_from_memory(&png).unwrap().to_rgba8())
    };
    let (_, frame) = render(cfg(false)).await;
    let (header, plate) = render(cfg(true)).await;
    assert!(frame.width() > 600);
    assert_eq!(plate.width(), 600, "the part left of the frame is there: {header}");
    assert!(header.starts_with(&format!("0,0,600,{}", plate.height())), "{header}");
    assert_eq!(plate.get_pixel(3, plate.height() / 2).0, [255, 0, 0, 255]);
}

#[tokio::test]
async fn media_thumbnails() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    // missing file and unknown media: no thumbnail
    assert_eq!(call(&app, "GET", "/api/v1/channels/main/media/a/thumb.jpg", None, None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(call(&app, "GET", "/api/v1/channels/main/media/zzz/thumb.jpg", None, None).await.0, StatusCode::NOT_FOUND);
    for what in ["audio.pcm", "video.mjpeg?at=1000", "waveform.png"] {
        assert_eq!(call(&app, "GET", &format!("/api/v1/channels/main/media/a/play/{what}"), None, None).await.0, StatusCode::NOT_FOUND);
        assert_eq!(call(&app, "GET", &format!("/api/v1/channels/main/media/zzz/play/{what}"), None, None).await.0, StatusCode::NOT_FOUND);
    }
    std::fs::create_dir_all(dir.path().join("media")).unwrap();
    let ok = std::process::Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=640x360:rate=25:duration=2",
            "-pix_fmt",
            "yuv420p",
        ])
        .arg(dir.path().join("media/a.mp4"))
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("ffmpeg not available: frame extraction not tested");
        return;
    }
    let req = Request::builder().uri("/api/v1/channels/main/media/a/thumb.jpg?w=160").body(Body::empty()).unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    if status != StatusCode::OK {
        let b = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
        panic!("{status}: {}", String::from_utf8_lossy(&b));
    }
    assert_eq!(res.headers()["content-type"], "image/jpeg");
    let jpg = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
    let img = image::load_from_memory(&jpg).unwrap();
    assert_eq!((img.width(), img.height()), (160, 90));
    let cached = std::fs::read_dir(dir.path().join("cache/thumbs/main")).unwrap().count();
    assert_eq!(cached, 1);
}

#[tokio::test]
async fn channels_are_renamed_duplicated_and_deleted() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    let (st, body) = call(&app, "PUT", "/api/v1/channels/main", None, Some(r#"{"name":"Главный","autostart":true}"#)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("\"name\":\"Главный\"") && body.contains("\"autostart\":true"), "{body}");

    let (st, body) = call(&app, "POST", "/api/v1/channels/main/duplicate", None, Some(r#"{"id":"copy"}"#)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("Главный (копия)"), "{body}");
    let (_, body) = call(&app, "GET", "/api/v1/channels/copy/media", None, None).await;
    assert!(body.contains("media/a.mp4"), "library copied: {body}");

    let (st, body) = call(&app, "PUT", "/api/v1/channels/copy", None, Some(r#"{"id":"second"}"#)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(dir.path().join("channels/second/channel.toml").exists());
    assert!(!dir.path().join("channels/copy").exists());
    assert_eq!(call(&app, "GET", "/api/v1/channels/copy/status", None, None).await.0, StatusCode::NOT_FOUND);

    let (st, body) = call(&app, "DELETE", "/api/v1/channels/second", None, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("deleted"), "{body}");
    assert!(!dir.path().join("channels/second").exists());
    let (_, body) = call(&app, "GET", "/api/v1/channels", None, None).await;
    assert!(!body.contains("\"second\""), "{body}");
    assert_eq!(call(&app, "POST", "/api/v1/channels/main/command", None, Some(r#"{"cmd":"shutdown"}"#)).await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn media_copies_and_folders() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    let src = dir.path().join("Логотип.png");
    image::RgbaImage::from_pixel(4, 4, image::Rgba([1, 2, 3, 255])).save(&src).unwrap();
    let body = serde_json::json!({ "paths": [src.to_string_lossy()], "copy": true, "folder": "Графика/Логотипы" }).to_string();
    let (st, body) = call(&app, "POST", "/api/v1/channels/main/media/import", None, Some(&body)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let job: serde_json::Value = serde_json::from_str(&body).unwrap();
    let job = job["job"].as_u64().unwrap();
    let mut state = String::new();
    for _ in 0..100 {
        let (_, b) = call(&app, "GET", &format!("/api/v1/jobs/{job}"), None, None).await;
        let v: serde_json::Value = serde_json::from_str(&b).unwrap();
        state = v["state"].as_str().unwrap().to_string();
        if state != "running" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(state, "done");
    let (_, body) = call(&app, "GET", "/api/v1/channels/main/media", None, None).await;
    let items: Vec<serde_json::Value> = serde_json::from_str(&body).unwrap();
    let it = items.iter().find(|m| m["original_name"] == "Логотип.png").expect("copied item");
    let path = it["path"].as_str().unwrap();
    assert!(path.starts_with("channels/main/media/") && path.ends_with(".png"), "{path}");
    assert_eq!(it["folder"], "Графика/Логотипы");
    assert!(dir.path().join(path).exists());

    let (_, body) = call(&app, "GET", "/api/v1/channels/main/media/folders", None, None).await;
    assert_eq!(body, r#"["Графика","Графика/Логотипы"]"#);
    let (st, body) =
        call(&app, "POST", "/api/v1/channels/main/media/folders", None, Some(r#"{"op":"rename","path":"Графика","to":"Оформление"}"#))
            .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body, r#"["Оформление","Оформление/Логотипы"]"#);
    let (st, _) = call(
        &app,
        "POST",
        "/api/v1/channels/main/media/folders",
        None,
        Some(r#"{"op":"icon","path":"Оформление/Логотипы","icon":"palette"}"#),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (_, body) = call(&app, "GET", "/api/v1/channels/main/media/folder-icons", None, None).await;
    assert_eq!(body, r#"{"Оформление/Логотипы":"palette"}"#);

    let (st, body) = call(
        &app,
        "POST",
        "/api/v1/channels/main/media/categories",
        None,
        Some(r#"{"op":"create","name":"Спорт","icon":"sports-soccer"}"#),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains(r#"{"name":"Спорт","icon":"sports-soccer"}"#), "{body}");
    let (st, _) =
        call(&app, "POST", "/api/v1/channels/main/media/categories", None, Some(r#"{"op":"rename","name":"Спорт","to":"Футбол"}"#)).await;
    assert_eq!(st, StatusCode::OK);
    let (_, body) = call(&app, "GET", "/api/v1/channels/main/media/categories", None, None).await;
    assert!(body.contains(r#"{"name":"Футбол","icon":"sports-soccer"}"#) && !body.contains("Спорт"), "{body}");
    let (st, _) = call(&app, "POST", "/api/v1/channels/main/media/categories", None, Some(r#"{"op":"nope","name":"x"}"#)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);

    let id = it["id"].as_str().unwrap();
    let (st, _) = call(&app, "DELETE", &format!("/api/v1/channels/main/media/{id}"), None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(!dir.path().join(path).exists(), "own copy removed with the item");
}

async fn wait_job(app: &axum::Router, body: &str) -> serde_json::Value {
    let v: serde_json::Value = serde_json::from_str(body).unwrap();
    let job = v["job"].as_u64().unwrap_or_else(|| panic!("no job: {body}"));
    for _ in 0..300 {
        let (_, b) = call(app, "GET", &format!("/api/v1/jobs/{job}"), None, None).await;
        let v: serde_json::Value = serde_json::from_str(&b).unwrap();
        if v["state"] != "running" {
            return v;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("job {job} did not finish");
}

#[tokio::test]
async fn channel_export_and_import() {
    let dir = project(vec![]);
    // an external file referenced by the library: travels with the archive
    let ext = dir.path().join("external.png");
    image::RgbaImage::from_pixel(2, 2, image::Rgba([9, 9, 9, 255])).save(&ext).unwrap();
    let mut p = Project::load(dir.path()).unwrap();
    let ch = p.channel_mut("main").unwrap();
    ch.library.upsert(lvx_core::media::MediaItem::new("ext", "external.png", lvx_core::media::MediaKind::Image, lvx_core::Dur::secs(5)));
    ch.config.outputs.push(lvx_core::config::OutputTarget::new("yt", "rtmp://x/key"));
    ch.save().unwrap();
    let app = app(&dir).await;

    let zip = dir.path().join("out/main.zip");
    let body = serde_json::json!({ "path": zip.to_string_lossy(), "parts": { "history": false } }).to_string();
    let (st, body) = call(&app, "POST", "/api/v1/channels/main/export", None, Some(&body)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let job = wait_job(&app, &body).await;
    assert_eq!(job["state"], "done", "{job}");
    assert!(zip.exists());

    let body = serde_json::json!({ "path": zip.to_string_lossy() }).to_string();
    let (st, body) = call(&app, "POST", "/api/v1/archives/inspect", None, Some(&body)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("\"channel\":\"main\"") && body.contains("\"media_files\":1"), "{body}");

    // same id is taken
    let same = serde_json::json!({ "path": zip.to_string_lossy() }).to_string();
    let (st, _) = call(&app, "POST", "/api/v1/archives/import", None, Some(&same)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let body = serde_json::json!({ "path": zip.to_string_lossy(), "id": "restored", "name": "Восстановленный" }).to_string();
    let (st, body) = call(&app, "POST", "/api/v1/archives/import", None, Some(&body)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let job = wait_job(&app, &body).await;
    assert_eq!(job["state"], "done", "{job}");

    let (_, body) = call(&app, "GET", "/api/v1/channels/restored/media", None, None).await;
    let items: Vec<serde_json::Value> = serde_json::from_str(&body).unwrap();
    let ext = items.iter().find(|m| m["id"] == "ext").unwrap();
    let path = ext["path"].as_str().unwrap();
    assert!(path.starts_with("channels/restored/media/"), "{path}");
    assert!(dir.path().join(path).exists());
    let (_, cfg) = call(&app, "GET", "/api/v1/channels/restored/config", None, None).await;
    assert!(cfg.contains("Восстановленный") && !cfg.contains("rtmp://x/key"), "outputs are not exported by default: {cfg}");
    assert!(!std::fs::read_dir(dir.path().join("channels")).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with('.')));
}

#[tokio::test]
async fn downloads_reject_bad_requests() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    let (st, body) = call(&app, "GET", "/api/v1/tools/ytdlp", None, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("\"available\""), "{body}");
    let (st, body) = call(&app, "GET", "/api/v1/tools/ffmpeg", None, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("\"can_install\""), "{body}");
    // checked before yt-dlp is looked for: no program is ever started with these
    let (st, _) = call(&app, "POST", "/api/v1/channels/main/media/download", None, Some(r#"{"url":"file:///etc/passwd"}"#)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) =
        call(&app, "POST", "/api/v1/channels/main/media/download", None, Some(r#"{"url":"https://example.com/v","quality":"--exec x"}"#))
            .await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = call(&app, "POST", "/api/v1/channels/nope/media/download/probe", None, Some(r#"{"url":"https://example.com/v"}"#)).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn editor_checks_the_item() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    let (st, _) = call(&app, "POST", "/api/v1/channels/main/media/nope/edit", None, Some("{}")).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    // "a" was never probed: no video known, nothing is started
    let (st, body) = call(&app, "POST", "/api/v1/channels/main/media/a/edit", None, Some(r#"{"spec":{"start_ms":1000}}"#)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("no video"), "{body}");
    let (st, _) = call(&app, "POST", "/api/v1/channels/main/media/a/edit/frame.jpg?at=5000", None, Some("{}")).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn graphics_editor_atlas_preserves_layers_and_legacy_png_requests() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    let element = |id: &str, color: &str, layer: i32| {
        serde_json::json!({
            "id": id, "type": "rect", "color": color, "width": 1280, "height": 720, "layer": layer
        })
    };
    let mut config = serde_json::json!({"elements": [element("lower", "#FF0000", 1),
        element("selected", "#00FF00", 2), element("upper", "#0000FF", 3)]});
    for interactive in [true, false] {
        let mut body = serde_json::json!({"config": config, "width": 64});
        if interactive {
            body["interactive"] = true.into();
            body["edit_layer"] = "selected".into();
        }
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/channels/main/graphics/render")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["x-lvx-preview-pending"], "0");
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await.unwrap();
        let image = image::load_from_memory(&bytes).unwrap().to_rgba8();
        if interactive {
            assert_eq!(image.dimensions(), (64, 108));
            assert_eq!(image.get_pixel(20, 20).0, [255, 0, 0, 255]);
            assert_eq!(image.get_pixel(20, 56).0, [0, 255, 0, 255]);
            assert_eq!(image.get_pixel(20, 92).0, [0, 0, 255, 255]);
        } else {
            assert_eq!(image.dimensions(), (64, 36));
            assert_eq!(image.get_pixel(20, 20).0, [0, 0, 255, 255]);
        }
        config["elements"][1]["color"] = "#FFFFFF".into();
    }
}

#[tokio::test]
async fn videos_are_kept_and_planned() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    let videos = "/api/v1/channels/main/videos";
    let ok = |(st, body): (StatusCode, String)| {
        assert_eq!(st, StatusCode::OK, "{body}");
        serde_json::from_str::<serde_json::Value>(&body).unwrap()
    };
    ok(call(
        &app,
        "POST",
        "/api/v1/channels/main/playlists",
        None,
        Some(r#"{"id":"p","name":"P","entries":[{"media":"a"},{"media":"a"}]}"#),
    )
    .await);
    ok(call(&app, "POST", videos, None, Some(r#"{"id":"v","name":"Ролик","playlist":"p","start":"10:00:00"}"#)).await);
    // the same id, a bad id, a bad format, a rule without its element
    for bad in [
        r#"{"id":"v","playlist":"p"}"#,
        r#"{"id":"../v","playlist":"p"}"#,
        r#"{"id":"w","playlist":"p","format":{"crf":99}}"#,
        r#"{"id":"w","playlist":"p","graphics":{"rules":[{"id":"r","element":"gone"}]}}"#,
    ] {
        let (st, body) = call(&app, "POST", videos, None, Some(bad)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }
    let list = ok(call(&app, "GET", videos, None, None).await);
    assert_eq!(list.as_array().unwrap().len(), 1);
    let plan = ok(call(&app, "GET", &format!("{videos}/v/plan"), None, None).await);
    assert_eq!(plan["duration_ms"], 120_000);
    assert_eq!(plan["items"].as_array().unwrap().len(), 2);
    // a project not saved yet is planned as it is
    ok(call(&app, "POST", "/api/v1/channels/main/playlists", None, Some(r#"{"id":"one","entries":[{"media":"a"}]}"#)).await);
    let plan = ok(call(&app, "POST", &format!("{videos}/v/plan"), None, Some(r#"{"id":"v","playlist":"one"}"#)).await);
    assert_eq!(plan["duration_ms"], 60_000);
    let mut v = ok(call(&app, "GET", &format!("{videos}/v"), None, None).await);
    v["hidden_rules"] = serde_json::json!(["logo"]);
    ok(call(&app, "PUT", &format!("{videos}/v"), None, Some(&v.to_string())).await);
    assert_eq!(ok(call(&app, "GET", &format!("{videos}/v"), None, None).await)["hidden_rules"][0], "logo");
    // the channel's rules, when the video asks for them
    let rule = r#"{"rules":[{"id":"r","trigger":{"type":"every_n_items","n":1},"action":{"type":"media","items":["a"]}}]}"#;
    ok(call(&app, "PUT", "/api/v1/channels/main/rules", None, Some(rule)).await);
    let origins = |plan: &serde_json::Value| -> Vec<String> {
        plan["items"].as_array().unwrap().iter().map(|i| i["origin"].as_str().unwrap().to_string()).collect()
    };
    let plan = ok(call(&app, "GET", &format!("{videos}/v/plan"), None, None).await);
    assert_eq!(origins(&plan), ["main", "main"]);
    let plan = ok(call(&app, "POST", &format!("{videos}/v/plan"), None, Some(r#"{"id":"v","playlist":"p","channel_rules":true}"#)).await);
    let with_rules = origins(&plan);
    assert_eq!(with_rules.len(), 4);
    assert_ne!(with_rules[1], "main");
    let off = r#"{"id":"v","playlist":"p","channel_rules":true,"skipped_rules":["r"]}"#;
    let plan = ok(call(&app, "POST", &format!("{videos}/v/plan"), None, Some(off)).await);
    assert_eq!(origins(&plan), ["main", "main"]);
    ok(call(&app, "DELETE", &format!("{videos}/v"), None, None).await);
    for (method, uri) in [("GET", "/v"), ("DELETE", "/v"), ("GET", "/v/plan"), ("POST", "/v/render"), ("GET", "/v/frame.jpg")] {
        let (st, body) = call(&app, method, &format!("{videos}{uri}"), None, None).await;
        assert_eq!(st, StatusCode::NOT_FOUND, "{method} {uri}: {body}");
    }
}

#[tokio::test]
async fn air_export_says_what_there_is() {
    let dir = project(vec![ApiToken { name: "view".into(), token: "v".into(), role: Role::Viewer }]);
    let app = app(&dir).await;
    let base = "/api/v1/channels/main/export/air";
    let past = r#"{"from":"2020-01-01T10:00:00","to":"2020-01-01T11:00:00"}"#;
    let (st, body) = call(&app, "POST", &format!("{base}/preview"), Some("v"), Some(past)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!((&v["duration_ms"], &v["fast"]), (&0.into(), &false.into()));
    let (st, _) = call(&app, "POST", base, Some("v"), Some(past)).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    let backwards = r#"{"from":"2020-01-01T11:00:00","to":"2020-01-01T10:00:00"}"#;
    let (st, _) = call(&app, "POST", &format!("{base}/preview"), Some("v"), Some(backwards)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn exported_files_are_served_from_their_folder_only() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    let exports = "/api/v1/channels/main/exports";
    let (st, body) = call(&app, "GET", exports, None, None).await;
    assert_eq!((st, body.as_str()), (StatusCode::OK, "[]"));
    let channel = Project::load(dir.path()).unwrap().channel_mut("main").unwrap().dir.clone();
    std::fs::create_dir_all(channel.join("exports")).unwrap();
    std::fs::write(channel.join("exports/a.mp4"), b"video").unwrap();
    std::fs::write(channel.join("exports/b.mp4.part"), b"half").unwrap();
    let (_, body) = call(&app, "GET", exports, None, None).await;
    assert!(body.contains("a.mp4") && !body.contains("b.mp4"), "{body}");
    assert_eq!(call(&app, "GET", &format!("{exports}/a.mp4"), None, None).await, (StatusCode::OK, "video".into()));
    for bad in ["b.mp4.part", "..%2Fchannel.toml", "%2E%2E%5Cchannel.toml"] {
        for method in ["GET", "DELETE"] {
            let (st, _) = call(&app, method, &format!("{exports}/{bad}"), None, None).await;
            assert_eq!(st, StatusCode::NOT_FOUND, "{method} {bad}");
        }
    }
    assert!(channel.join("channel.toml").exists());
    assert_eq!(call(&app, "DELETE", &format!("{exports}/a.mp4"), None, None).await.0, StatusCode::OK);
    assert!(!channel.join("exports/a.mp4").exists());
}

async fn call_full(
    app: &axum::Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let mut req = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let req = req.body(body.map(|b| Body::from(b.to_string())).unwrap_or_else(Body::empty)).unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let (status, headers) = (res.status(), res.headers().clone());
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
    (status, headers, String::from_utf8_lossy(&bytes).into_owned())
}

#[tokio::test]
async fn documents_carry_revisions() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    let (st, h, body) = call_full(&app, "GET", "/api/v1/channels/main/rules", &[], None).await;
    assert_eq!(st, StatusCode::OK);
    let tag = h["etag"].to_str().unwrap().to_string();
    let json = [("content-type", "application/json")];
    // a save with the current revision works and gives a new one
    let (st, h2, b) = call_full(&app, "PUT", "/api/v1/channels/main/rules", &[json[0], ("if-match", &tag)], Some(&body)).await;
    assert_eq!(st, StatusCode::OK, "{b}");
    assert_eq!(h2["etag"].to_str().unwrap(), tag, "same document, same revision");
    let (st, _, _) = call_full(&app, "PUT", "/api/v1/channels/main/rules", &[json[0], ("if-match", "\"0000\"")], Some(&body)).await;
    assert_eq!(st, StatusCode::CONFLICT);
    // a proxy that compresses the answer (Caddy, Apache) marks the revision
    for sent in [tag.replace("\"", "") + "-gzip", tag.replace("\"", "") + "-zstd"] {
        let sent = format!("\"{sent}\"");
        let (st, _, b) = call_full(&app, "PUT", "/api/v1/channels/main/rules", &[json[0], ("if-match", &sent)], Some(&body)).await;
        assert_eq!(st, StatusCode::OK, "{sent}: {b}");
    }
    let (st, _, _) = call_full(&app, "PUT", "/api/v1/channels/main/rules", &[json[0], ("if-match", "\"0000-gzip\"")], Some(&body)).await;
    assert_eq!(st, StatusCode::CONFLICT);
    // without If-Match the old behaviour stays
    let (st, _, _) = call_full(&app, "PUT", "/api/v1/channels/main/rules", &json, Some(&body)).await;
    assert_eq!(st, StatusCode::OK);
}

#[tokio::test]
async fn version_names_features_and_a_stable_id() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    let (_, body) = call(&app, "GET", "/api/v1/version", None, None).await;
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["api_level"], 2);
    assert!(v["features"].as_array().unwrap().iter().any(|f| f == "uploads"));
    let id = v["server_id"].as_str().unwrap().to_string();
    assert_eq!(std::fs::read_to_string(dir.path().join(".server_id")).unwrap_or(id.clone()), id);
}

#[tokio::test]
async fn uploads_resume_and_store_assets() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    let (st, body) =
        call(&app, "POST", "/api/v1/channels/main/uploads", None, Some(r#"{"kind":"asset","name":"../logo.png","size":8}"#)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    let id = v["id"].as_str().unwrap();
    let (st, _) = call(&app, "PUT", &format!("/api/v1/uploads/{id}?offset=0"), None, Some("1234")).await;
    assert_eq!(st, StatusCode::OK);
    // a part at the wrong place is refused; the client asks where to go on
    let (st, _) = call(&app, "PUT", &format!("/api/v1/uploads/{id}?offset=2"), None, Some("5678")).await;
    assert_eq!(st, StatusCode::CONFLICT);
    let (_, body) = call(&app, "GET", &format!("/api/v1/uploads/{id}"), None, None).await;
    assert!(body.contains("\"offset\":4"), "{body}");
    let (st, body) = call(&app, "POST", &format!("/api/v1/uploads/{id}/finish"), None, None).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "unfinished: {body}");
    call(&app, "PUT", &format!("/api/v1/uploads/{id}?offset=4"), None, Some("5678")).await;
    let (st, body) = call(&app, "POST", &format!("/api/v1/uploads/{id}/finish"), None, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    let stored = v["path"].as_str().unwrap();
    assert!(stored.ends_with("logo.png") && stored.starts_with("channels/main/"), "{stored}");
    assert_eq!(std::fs::read(dir.path().join(stored)).unwrap(), b"12345678");
    let (st, _) = call(&app, "GET", &format!("/api/v1/uploads/{id}"), None, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn templates_are_shared() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    let (st, _) = call(&app, "PUT", "/api/v1/graphics/templates/Lower%20third", None, Some(r#"{"elements":[]}"#)).await;
    assert_eq!(st, StatusCode::OK);
    let (_, body) = call(&app, "GET", "/api/v1/graphics/templates", None, None).await;
    assert!(body.contains("\"name\":\"Lower third\""), "{body}");
    let (st, _) = call(&app, "PUT", "/api/v1/graphics/templates/..%2Fx", None, Some("{}")).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (st, _) = call(&app, "DELETE", "/api/v1/graphics/templates/Lower%20third", None, None).await;
    assert_eq!(st, StatusCode::OK);
}

#[tokio::test]
async fn folders_are_browsed_inside_the_roots_only() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    let (st, body) = call(&app, "GET", "/api/v1/fs/list", None, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let q = |p: &std::path::Path| format!("/api/v1/fs/list?path={}", p.to_string_lossy().replace('\\', "/").replace(' ', "%20"));
    let (st, body) = call(&app, "GET", &q(&root), None, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("\"name\":\"channels\""), "{body}");
    let (st, _) = call(&app, "GET", &q(root.parent().unwrap()), None, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

struct TestAuthority;

impl lvx_api::auth::Authority for TestAuthority {
    fn resolve(&self, token: &str, _channel: Option<&str>) -> Option<lvx_api::auth::Caller> {
        let channels = |ids: &[&str]| Some(Arc::new(ids.iter().map(|s| s.to_string()).collect()));
        match token {
            "main-op" => Some(lvx_api::auth::Caller { channels: channels(&["main"]), ..lvx_api::auth::Caller::new("a", Role::Operator) }),
            "other-op" => Some(lvx_api::auth::Caller { channels: channels(&["other"]), ..lvx_api::auth::Caller::new("b", Role::Operator) }),
            _ => None,
        }
    }
}

#[tokio::test]
async fn an_authority_hides_foreign_channels() {
    let dir = project(vec![]);
    let engine = Arc::new(Engine::start(dir.path()).unwrap());
    let app = router(AppState::new(engine).with_authority(Arc::new(TestAuthority)));
    let (st, _) = call(&app, "GET", "/api/v1/channels", None, None).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);
    let (_, body) = call(&app, "GET", "/api/v1/channels", Some("main-op"), None).await;
    assert!(body.contains("\"main\""), "{body}");
    let (_, body) = call(&app, "GET", "/api/v1/channels", Some("other-op"), None).await;
    assert_eq!(body, "[]");
    let (st, _) = call(&app, "GET", "/api/v1/channels/main/status", Some("other-op"), None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
    let (st, _) = call(&app, "GET", "/api/v1/channels/main/status", Some("main-op"), None).await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call(&app, "GET", "/api/v1/fs/list", Some("main-op"), None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn standby_is_a_command_of_a_running_channel() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    let (st, body) = call(&app, "POST", "/api/v1/channels/main/command", None, Some(r#"{"cmd":"standby"}"#)).await;
    // parsed and routed to the channel, which is not on air in tests
    assert_ne!(st, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body.contains("not broadcasting"), "{body}");
}

#[tokio::test]
async fn backups_are_configured_made_and_listed() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    let (st, body) = call(&app, "GET", "/api/v1/server/settings", None, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["backup"]["enabled"], false);
    assert_eq!(v["backup"]["keep"], 7);

    let bad = r#"{"backup":{"enabled":true,"interval_hours":0,"keep":3,"dir":"backups"}}"#;
    assert_eq!(call(&app, "PUT", "/api/v1/server/settings", None, Some(bad)).await.0, StatusCode::BAD_REQUEST);
    let good = r#"{"backup":{"enabled":false,"interval_hours":12,"keep":3,"dir":"arch"}}"#;
    let (st, body) = call(&app, "PUT", "/api/v1/server/settings", None, Some(good)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("\"interval_hours\":12"), "{body}");
    // written to liverix.toml, other settings kept
    let app_cfg = Project::load(dir.path()).unwrap().app;
    assert_eq!(app_cfg.backup.keep, 3);
    assert_eq!(app_cfg.backup.dir, "arch");
    // an empty update changes nothing
    let (_, body) = call(&app, "PUT", "/api/v1/server/settings", None, Some("{}")).await;
    assert!(body.contains("\"keep\":3"), "{body}");

    let (st, body) = call(&app, "POST", "/api/v1/server/backup", None, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let made: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(made["auto"], false);
    assert!(dir.path().join("arch").join(made["name"].as_str().unwrap()).exists());
    let (st, body) = call(&app, "GET", "/api/v1/server/backups", None, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let list: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    assert!(list["items"][0]["size"].as_u64().unwrap() > 0);
}

#[tokio::test]
async fn server_maintenance_is_for_admins() {
    let dir = project(vec![ApiToken { name: "op".into(), token: "o-token".into(), role: Role::Operator }]);
    let app = app(&dir).await;
    for (m, uri) in [
        ("GET", "/api/v1/server/settings"),
        ("POST", "/api/v1/server/backup"),
        ("GET", "/api/v1/server/backups"),
        ("GET", "/api/v1/server/storage"),
        ("POST", "/api/v1/server/cache/clear"),
    ] {
        assert_eq!(call(&app, m, uri, Some("o-token"), None).await.0, StatusCode::FORBIDDEN, "{uri}");
    }
}

#[tokio::test]
async fn storage_is_counted_kept_and_cleared() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    let thumbs = dir.path().join("cache").join("thumbs").join("main");
    std::fs::create_dir_all(&thumbs).unwrap();
    std::fs::write(thumbs.join("a-1-160.jpg"), b"jpeg").unwrap();
    let (st, body) = call(&app, "GET", "/api/v1/server/storage", None, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["cache"]["files"], 1);
    assert_eq!(v["cache"]["bytes"], 4);

    let (_, body) = call(&app, "GET", "/api/v1/server/settings", None, None).await;
    assert!(body.contains("\"log_days\":90"), "{body}");
    let bad = r#"{"retention":{"asrun_days":5000,"log_days":1,"cache_days":1}}"#;
    assert_eq!(call(&app, "PUT", "/api/v1/server/settings", None, Some(bad)).await.0, StatusCode::BAD_REQUEST);
    let good = r#"{"retention":{"asrun_days":365,"log_days":14,"cache_days":7}}"#;
    let (st, body) = call(&app, "PUT", "/api/v1/server/settings", None, Some(good)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(Project::load(dir.path()).unwrap().app.retention.log_days, 14);
    // new files are kept by the sweep
    let (st, body) = call(&app, "POST", "/api/v1/server/storage/sweep", None, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(thumbs.join("a-1-160.jpg").exists());

    let (st, body) = call(&app, "POST", "/api/v1/server/cache/clear", None, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("\"files\":1"), "{body}");
    assert!(!thumbs.join("a-1-160.jpg").exists());
}

#[tokio::test]
async fn the_air_can_be_listened_to() {
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;
    let dir = project(vec![]);
    let engine = Arc::new(Engine::start(dir.path()).unwrap());
    let port = engine.channel("main").unwrap().shared.monitor.as_ref().expect("monitor port").port();
    let app = router(AppState::new(engine));
    let req = Request::builder().uri("/api/v1/channels/main/monitor.pcm").body(Body::empty()).unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()["x-lvx-pcm"], "s16le;rate=48000;channels=2");
    // the encoder's side: one 50 ms chunk
    let chunk = vec![7u8; 48_000 / 20 * 4];
    let mut enc = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    enc.write_all(&chunk).await.unwrap();
    let mut body = res.into_body().into_data_stream();
    // silence may come first while nothing plays
    let got = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let b = body.next().await.unwrap().unwrap();
            if b.iter().any(|&x| x != 0) {
                return b;
            }
        }
    })
    .await
    .expect("no audio");
    assert_eq!(&got[..], &chunk[..]);
    let (st, _) = call(&app, "GET", "/api/v1/channels/nope/monitor.pcm", None, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn audio_stream_choice_is_stored() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    let (_, body) = call(&app, "GET", "/api/v1/channels/main/media/a", None, None).await;
    let mut m: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(m.get("audio_track").is_none());
    m["audio_track"] = 1.into();
    m["probe"]["audio_streams"] = serde_json::json!([{"index":0,"lang":"eng","codec":"aac","channels":2,"default":true},{"index":1,"lang":"rus","codec":"ac3","channels":6}]);
    let (st, b) = call(&app, "PUT", "/api/v1/channels/main/media/a", None, Some(&m.to_string())).await;
    assert_eq!(st, StatusCode::OK, "{b}");
    let (_, body) = call(&app, "GET", "/api/v1/channels/main/media/a", None, None).await;
    let m: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(m["audio_track"], 1);
    assert_eq!(m["probe"]["audio_streams"][1]["lang"], "rus");
    // the channel's preferred language
    let (_, body) = call(&app, "GET", "/api/v1/channels/main/config", None, None).await;
    let mut cfg: serde_json::Value = serde_json::from_str(&body).unwrap();
    cfg["audio"]["preferred_lang"] = "ru".into();
    let (st, b) = call(&app, "PUT", "/api/v1/channels/main/config", None, Some(&cfg.to_string())).await;
    assert_eq!(st, StatusCode::OK, "{b}");
    let (_, body) = call(&app, "GET", "/api/v1/channels/main/config", None, None).await;
    assert!(body.contains("\"preferred_lang\":\"ru\""), "{body}");
}

#[tokio::test]
async fn journal_records_changes_and_rolls_them_back() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    // a handover can be the first entry of a channel
    let (st, body) = call(&app, "POST", "/api/v1/channels/main/journal/note", None, Some(r#"{"text":"","handover":true}"#)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(body.contains("Передача смены") && body.contains("изменений 0"), "{body}");
    std::fs::remove_dir_all(dir.path().join("channels/main/.journal")).unwrap();
    let pl = dir.path().join("channels/main/playlists/news.json");
    let (st, body) = call(&app, "POST", "/api/v1/channels/main/playlists", None, Some(r#"{"id":"news","entries":[{"media":"a"}]}"#)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(pl.exists());
    // reads and failed requests are not recorded
    call(&app, "GET", "/api/v1/channels/main/playlists", None, None).await;
    call(&app, "POST", "/api/v1/channels/main/playlists", None, Some(r#"{"id":"bad","entries":[{"media":"zzz"}]}"#)).await;
    let (st, _) = call(&app, "POST", "/api/v1/channels/main/journal/note", None, Some(r#"{"text":"Выпуск в 21:00 без титров"}"#)).await;
    assert_eq!(st, StatusCode::OK);
    let (_, body) = call(&app, "GET", "/api/v1/channels/main/journal", None, None).await;
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    let list = v.as_array().unwrap();
    assert_eq!(list.len(), 2, "{body}");
    assert_eq!(list[0]["kind"], "note");
    assert_eq!(list[1]["action"], "Новый плейлист");
    assert_eq!(list[1]["who"], "local");
    assert_eq!(list[1]["files"][0], "playlists/news.json");
    let id = list[1]["id"].as_i64().unwrap();
    let (st, body) = call(&app, "POST", &format!("/api/v1/channels/main/journal/{id}/undo"), None, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(!pl.exists());
    let (_, body) = call(&app, "GET", "/api/v1/channels/main/playlists", None, None).await;
    assert!(!body.contains("news"), "{body}");
    // the undo is itself recorded and can be undone
    let (_, body) = call(&app, "GET", "/api/v1/channels/main/journal?limit=1", None, None).await;
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v[0]["kind"], "undo");
    let undo = v[0]["id"].as_i64().unwrap();
    let (st, _) = call(&app, "POST", &format!("/api/v1/channels/main/journal/{undo}/undo"), None, None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(pl.exists());
}

#[tokio::test]
async fn night_check_reports_missing_files_and_keeps_the_report() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    let (st, body) = call(&app, "GET", "/api/v1/channels/main/night", None, None).await;
    assert_eq!((st, body.as_str()), (StatusCode::OK, "null"));
    let (st, body) = call(&app, "POST", "/api/v1/channels/main/night", None, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["files"], 1, "{body}");
    assert_eq!(v["missing"][0]["media"], "a", "{body}");
    let (_, body) = call(&app, "GET", "/api/v1/channels/main/night", None, None).await;
    let saved: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(saved["missing"], v["missing"]);
    assert!(std::fs::read_dir(dir.path().join("channels/main/reports")).unwrap().count() == 1);
}

#[tokio::test]
async fn approvals_keep_operator_changes_until_a_producer_decides() {
    let dir = project(vec![
        ApiToken { name: "editor".into(), token: "e-token".into(), role: Role::Operator },
        ApiToken { name: "producer".into(), token: "p-token".into(), role: Role::Admin },
    ]);
    {
        let mut p = Project::load(dir.path()).unwrap();
        p.channel_mut("main").unwrap().config.approvals = true;
        p.channel_mut("main").unwrap().save().unwrap();
    }
    let app = app(&dir).await;
    let pl = dir.path().join("channels/main/playlists/news.json");
    let body = r#"{"id":"news","entries":[{"media":"a"}]}"#;
    let (st, res) = call(&app, "POST", "/api/v1/channels/main/playlists", Some("e-token"), Some(body)).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{res}");
    assert!(!pl.exists(), "not applied before approval");
    // live operation is not held back
    assert_ne!(call(&app, "POST", "/api/v1/channels/main/skip", Some("e-token"), None).await.0, StatusCode::ACCEPTED);
    let (_, res) = call(&app, "POST", "/api/v1/channels/main/playlists", Some("e-token"), Some(r#"{"id":"other","entries":[]}"#)).await;
    let other: serde_json::Value = serde_json::from_str(&res).unwrap();

    let (_, res) = call(&app, "GET", "/api/v1/channels/main/proposals", Some("p-token"), None).await;
    let v: serde_json::Value = serde_json::from_str(&res).unwrap();
    assert_eq!(v.as_array().unwrap().len(), 2, "{res}");
    let first = v.as_array().unwrap().iter().find(|p| p["id"] != other["proposal"]).unwrap();
    assert_eq!((first["who"].as_str(), first["status"].as_str()), (Some("editor"), Some("pending")));
    let id = first["id"].as_i64().unwrap();
    // an editor cannot approve
    assert_eq!(
        call(&app, "POST", &format!("/api/v1/channels/main/proposals/{id}/approve"), Some("e-token"), None).await.0,
        StatusCode::FORBIDDEN
    );
    let (st, res) = call(&app, "POST", &format!("/api/v1/channels/main/proposals/{id}/approve"), Some("p-token"), Some("{}")).await;
    assert_eq!(st, StatusCode::OK, "{res}");
    assert!(pl.exists(), "applied on approval");
    assert!(res.contains("\"approved\""), "{res}");
    // decided once
    assert_eq!(
        call(&app, "POST", &format!("/api/v1/channels/main/proposals/{id}/approve"), Some("p-token"), None).await.0,
        StatusCode::NOT_FOUND
    );

    let oid = other["proposal"].as_i64().unwrap();
    let (st, _) =
        call(&app, "POST", &format!("/api/v1/channels/main/proposals/{oid}/reject"), Some("p-token"), Some(r#"{"note":"пустой"}"#)).await;
    assert_eq!(st, StatusCode::OK);
    assert!(!dir.path().join("channels/main/playlists/other.json").exists());

    let (_, res) = call(&app, "GET", "/api/v1/channels/main/journal", Some("p-token"), None).await;
    assert!(res.contains("одобрено") && res.contains("Отклонено: Новый плейлист") && res.contains("Предложение: Новый плейлист"), "{res}");
}

#[tokio::test]
async fn shared_library_with_access_and_rights() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    for id in ["second", "third"] {
        let body = format!(r#"{{"id":"{id}","copy_from":"main"}}"#);
        assert_eq!(call(&app, "POST", "/api/v1/channels", None, Some(&body)).await.0, StatusCode::OK);
    }
    let (_, body) = call(&app, "GET", "/api/v1/shared", None, None).await;
    assert!(body.contains("\"exists\":false"), "{body}");
    // no shared library yet: nothing can go into its folder
    let clip = r#"{"id":"s1","path":"media/s1.mp4","kind":"program","duration":60000,"title":"Общий","folder":"Общая медиатека"}"#;
    let (st, body) = call(&app, "POST", "/api/v1/channels/main/media", None, Some(clip)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("общей медиатеки нет"), "{body}");

    // main edits, second only airs, third does not see it
    let put = r#"{"default":"use","access":{"main":"edit","third":"none"}}"#;
    let (st, body) = call(&app, "PUT", "/api/v1/shared", None, Some(put)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(dir.path().join("shared/library.json").exists());
    let clip = r#"{"id":"s1","path":"media/s1.mp4","kind":"program","duration":60000,"title":"Общий","folder":"Общая медиатека/Фильмы",
        "rights":{"until":"2099-12-31","note":"договор 14"}}"#;
    let (st, body) = call(&app, "POST", "/api/v1/channels/main/media", None, Some(clip)).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let file = std::fs::read_to_string(dir.path().join("shared/library.json")).unwrap();
    assert!(file.contains("\"folder\": \"Фильмы\"") && file.contains("договор 14"), "{file}");
    let own = std::fs::read_to_string(dir.path().join("channels/main/library.json")).unwrap();
    assert!(!own.contains("s1"), "{own}");

    // the other channels pick the change up from the file
    let mut seen = String::new();
    for _ in 0..40 {
        seen = call(&app, "GET", "/api/v1/channels/second/media", None, None).await.1;
        if seen.contains("\"s1\"") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    assert!(seen.contains("\"s1\"") && seen.contains("\"shared\":true"), "{seen}");
    let (_, third) = call(&app, "GET", "/api/v1/channels/third/media", None, None).await;
    assert!(!third.contains("\"s1\""), "{third}");

    // second may air it but not change it
    let (st, body) = call(
        &app,
        "PUT",
        "/api/v1/channels/second/media/s1",
        None,
        Some(r#"{"id":"s1","path":"media/s1.mp4","kind":"program","duration":60000,"title":"Чужой","folder":"Общая медиатека/Фильмы"}"#),
    )
    .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("только эфир"), "{body}");
    let (_, after) = call(&app, "GET", "/api/v1/channels/second/media/s1", None, None).await;
    assert!(after.contains("Общий"), "the failed save left memory as on disk: {after}");

    let (_, body) = call(&app, "GET", "/api/v1/shared", None, None).await;
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["items"], 1);
    let by: std::collections::BTreeMap<String, String> = v["channels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["id"].as_str().unwrap().into(), c["access"].as_str().unwrap().into()))
        .collect();
    assert_eq!(by["main"], "edit");
    assert_eq!(by["second"], "use");
    assert_eq!(by["third"], "none");
}

#[tokio::test]
async fn simulcast_premiere_shows_on_each_target() {
    let dir = project(vec![]);
    let app = app(&dir).await;
    for id in ["second", "third"] {
        let body = format!(r#"{{"id":"{id}","copy_from":"main"}}"#);
        assert_eq!(call(&app, "POST", "/api/v1/channels", None, Some(&body)).await.0, StatusCode::OK);
    }
    // the concert is in main and second, not in third
    let clip = r#"{"id":"concert","path":"media/concert.mp4","kind":"program","duration":60000,"title":"Концерт"}"#;
    for ch in ["main", "second"] {
        let (st, body) = call(&app, "POST", &format!("/api/v1/channels/{ch}/media"), None, Some(clip)).await;
        assert_eq!(st, StatusCode::OK, "{body}");
    }
    let auto = r#"{"premieres":[{"id":"premiere-1","title":"Концерт","at":"2099-12-31T20:00:00","media":"concert",
        "countdown_element":"count","channels":["second","third","ghost"],"countdown_on":{"second":"second-count"}}]}"#;
    let (st, body) = call(&app, "PUT", "/api/v1/channels/main/automation", None, Some(auto)).await;
    assert_eq!(st, StatusCode::OK, "{body}");

    let (st, body) = call(&app, "GET", "/api/v1/channels/second/simulcast", None, None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    let inc = &v["incoming"][0];
    assert_eq!(
        (inc["origin"].as_str(), inc["id"].as_str(), inc["media_found"].as_bool()),
        (Some("main"), Some("premiere-1"), Some(true)),
        "{body}"
    );
    assert_eq!(inc["countdown_element"], "second-count");
    let names: Vec<&str> = v["channels"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["main", "third"]);

    let (_, body) = call(&app, "GET", "/api/v1/channels/third/simulcast", None, None).await;
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["incoming"][0]["media_found"], false, "{body}");

    let (_, body) = call(&app, "GET", "/api/v1/channels/main/simulcast", None, None).await;
    let v: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(v["incoming"].as_array().unwrap().len(), 0);
    let t = v["outgoing"][0]["targets"].as_array().unwrap();
    let row = |i: usize| (t[i]["channel"].as_str().unwrap(), t[i]["found"].as_bool().unwrap(), t[i]["media_found"].as_bool().unwrap());
    assert_eq!((row(0), row(1), row(2)), (("second", true, true), ("third", true, false), ("ghost", false, false)), "{body}");
}
