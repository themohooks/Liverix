//! Moving a channel between two projects through the mirror routes.

use std::path::Path;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{Value, json};
use tower::ServiceExt;

use lvx_api::{AppState, router};
use lvx_core::config::{ApiToken, Role};
use lvx_core::media::{MediaItem, MediaKind};
use lvx_core::project::Project;
use lvx_engine::Engine;

struct Side {
    dir: tempfile::TempDir,
    app: axum::Router,
}

fn side(edit: impl FnOnce(&Path, &mut Project)) -> Side {
    let dir = tempfile::tempdir().unwrap();
    let mut p = Project::init(dir.path(), "main").unwrap();
    p.channel_mut("main").unwrap().config.autostart = false;
    edit(dir.path(), &mut p);
    p.save_app().unwrap();
    p.channel_mut("main").unwrap().save().unwrap();
    let engine = Arc::new(Engine::start(dir.path()).unwrap());
    let app = router(AppState::new(engine));
    Side { dir, app }
}

impl Side {
    async fn raw(&self, method: &str, uri: &str, token: Option<&str>, body: Body) -> (StatusCode, Vec<u8>) {
        let mut req = Request::builder().method(method).uri(format!("/api/v1/channels{uri}")).header("content-type", "application/json");
        if let Some(t) = token {
            req = req.header("authorization", format!("Bearer {t}"));
        }
        let res = self.app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
        let status = res.status();
        (status, axum::body::to_bytes(res.into_body(), 1 << 24).await.unwrap().to_vec())
    }

    async fn call(&self, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
        let body = if body.is_null() { Body::empty() } else { Body::from(body.to_string()) };
        let (st, b) = self.raw(method, uri, None, body).await;
        (st, serde_json::from_slice(&b).unwrap_or(Value::Null))
    }

    async fn ok(&self, method: &str, uri: &str, body: Value) -> Value {
        let (st, v) = self.call(method, uri, body).await;
        assert_eq!(st, StatusCode::OK, "{method} {uri}: {v}");
        v
    }

    async fn upload(&self, channel: &str, name: &str, data: &[u8]) -> (StatusCode, Value) {
        let (st, up) = self.call("POST", &format!("/{channel}/uploads"), json!({"kind": "mirror", "name": name, "size": data.len()})).await;
        if st != StatusCode::OK {
            return (st, up);
        }
        let id = up["id"].as_str().unwrap();
        let send = |method: &str, uri: String, body: Body| {
            let req = Request::builder().method(method).uri(uri).body(body).unwrap();
            self.app.clone().oneshot(req)
        };
        let r = send("PUT", format!("/api/v1/uploads/{id}?offset=0"), Body::from(data.to_vec())).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let r = send("POST", format!("/api/v1/uploads/{id}/finish"), Body::empty()).await.unwrap();
        let st = r.status();
        (st, serde_json::from_slice(&axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap()).unwrap())
    }
}

fn enc(s: &str) -> String {
    s.bytes().map(|b| format!("%{b:02X}")).collect()
}

/// Everything `from` has, written over what `to` has.
async fn copy(from: &Side, to: &Side, to_id: &str) {
    let m = from.ok("GET", "/main/mirror", Value::Null).await;
    for f in m["files"].as_array().unwrap() {
        let path = f["path"].as_str().unwrap();
        let (st, data) = from.raw("GET", &format!("/main/mirror/file?path={}", enc(path)), None, Body::empty()).await;
        assert_eq!(st, StatusCode::OK);
        let (st, v) = to.upload(to_id, path, &data).await;
        assert_eq!(st, StatusCode::OK, "{v}");
    }
    let keys: Vec<&String> = m["sections"].as_object().unwrap().keys().collect();
    let docs = from.ok("POST", "/main/mirror/read", json!({ "keys": keys })).await;
    let there = to.ok("GET", &format!("/{to_id}/mirror"), Value::Null).await;
    let changes: Vec<Value> = docs["sections"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(k, v)| json!({"key": k, "expected": there["sections"][k], "value": v}))
        .collect();
    to.ok("PUT", &format!("/{to_id}/mirror"), json!({ "changes": changes })).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_channel_moves_with_its_files_and_comes_back_to_the_originals() {
    let films = tempfile::tempdir().unwrap();
    let film = films.path().join("Кино 1.mp4");
    std::fs::write(&film, b"film").unwrap();
    let stored = film.to_string_lossy().replace('\\', "/");
    let pc = side(|root, p| {
        let ch = p.channel_mut("main").unwrap();
        std::fs::create_dir_all(ch.dir.join("media")).unwrap();
        std::fs::write(ch.dir.join("media/own.mp4"), b"own").unwrap();
        std::fs::write(root.join("bg.png"), b"png").unwrap();
        ch.config.autostart = true;
        ch.config.name = "Мой канал".into();
        ch.config.radio.background = Some("bg.png".into());
        ch.library.upsert(MediaItem::new("own", "channels/main/media/own.mp4", MediaKind::Program, lvx_core::Dur::secs(60)));
        ch.library.upsert(MediaItem::new("film", stored.clone(), MediaKind::Program, lvx_core::Dur::secs(60)));
        ch.library.upsert(MediaItem::new("gone", "channels/main/media/gone.mp4", MediaKind::Program, lvx_core::Dur::secs(60)));
    });
    // the missing file is reported, not copied
    let m = pc.ok("GET", "/main/mirror", Value::Null).await;
    let gone = m["files"].as_array().unwrap().iter().find(|f| f["path"] == "media/gone.mp4").unwrap();
    assert_eq!(gone["missing"], true);
    std::fs::write(pc.dir.path().join("channels/main/media/gone.mp4"), b"back").unwrap();

    let server = side(|_, _| {});
    server.ok("POST", "", json!({"id": "tv", "name": "x", "empty": true})).await;
    copy(&pc, &server, "tv").await;

    // the same content on both sides has the same hashes
    let (a, b) = (pc.ok("GET", "/main/mirror", Value::Null).await, server.ok("GET", "/tv/mirror", Value::Null).await);
    assert_eq!(a["sections"], b["sections"]);
    let names = |m: &Value| m["files"].as_array().unwrap().iter().map(|f| f["path"].clone()).collect::<Vec<_>>();
    assert_eq!(names(&a), names(&b));

    let cfg = server.ok("GET", "/tv/config", Value::Null).await;
    assert_eq!((&cfg["id"], &cfg["name"], &cfg["autostart"]), (&json!("tv"), &json!("Мой канал"), &json!(false)));
    let bg = cfg["radio"]["background"].as_str().unwrap();
    assert!(bg.starts_with("channels/tv/media/linked/"), "{bg}");
    assert_eq!(std::fs::read(server.dir.path().join(bg)).unwrap(), b"png");
    let moved = server.ok("GET", "/tv/media/film", Value::Null).await;
    assert_eq!(std::fs::read(server.dir.path().join(moved["path"].as_str().unwrap())).unwrap(), b"film");

    // an edit on the server comes back; the path is the original one here
    let mut doc = server.ok("POST", "/tv/mirror/read", json!({"keys": ["item/film"]})).await["sections"]["item/film"].take();
    doc["title"] = json!("Новое имя");
    let expected = a["sections"]["item/film"].clone();
    pc.ok("PUT", "/main/mirror", json!({"changes": [{"key": "item/film", "expected": expected, "value": doc}]})).await;
    let film_doc = pc.ok("GET", "/main/media/film", Value::Null).await;
    assert_eq!((film_doc["title"].as_str(), film_doc["path"].as_str()), (Some("Новое имя"), Some(stored.as_str())));

    // a stale hash writes nothing
    let (st, _) = pc.call("PUT", "/main/mirror", json!({"changes": [{"key": "item/own", "expected": null, "value": null}]})).await;
    assert_eq!(st, StatusCode::CONFLICT);

    // the original outside the channel folder is never overwritten
    let linked = names(&a).into_iter().find(|n| n.as_str().unwrap().contains("Кино")).unwrap();
    let (st, _) = pc.upload("main", linked.as_str().unwrap(), b"other").await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    assert_eq!(std::fs::read(&film).unwrap(), b"film");
}

#[tokio::test(flavor = "multi_thread")]
async fn refuses_paths_outside_the_content_and_other_roles() {
    let s = side(|_, p| {
        p.app.api.tokens = vec![
            ApiToken { name: "op".into(), token: "op".into(), role: Role::Operator },
            ApiToken { name: "adm".into(), token: "adm".into(), role: Role::Admin },
        ];
    });
    for uri in ["/main/mirror", "/main/mirror/air", "/main/mirror/remote", "/main/mirror/file?path=media/a.mp4"] {
        assert_eq!(s.raw("GET", uri, Some("op"), Body::empty()).await.0, StatusCode::FORBIDDEN, "{uri}");
    }
    for bad in ["channel.toml", "../../liverix.toml", "state/x.png", "media/../../x.png"] {
        let uri = format!("/main/mirror/file?path={}", bad.replace('/', "%2F"));
        assert_eq!(s.raw("GET", &uri, Some("adm"), Body::empty()).await.0, StatusCode::BAD_REQUEST, "{bad}");
        let body = json!({"kind": "mirror", "name": bad, "size": 1}).to_string();
        assert_eq!(s.raw("POST", "/main/uploads", Some("adm"), Body::from(body)).await.0, StatusCode::BAD_REQUEST, "{bad}");
    }
    let body = json!({"kind": "mirror", "name": "media/a.mp4", "size": 1}).to_string();
    assert_eq!(s.raw("POST", "/main/uploads", Some("op"), Body::from(body)).await.0, StatusCode::FORBIDDEN);
    let evil = json!({"changes": [{"key": "item/x", "value": {"id": "x", "path": "channel://../../a.mp4"}}]}).to_string();
    assert_eq!(s.raw("PUT", "/main/mirror", Some("adm"), Body::from(evil)).await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_channel_airing_from_a_server_does_not_start_here() {
    let s = side(|_, _| {});
    let remote = json!({"url": "https://tv.example", "label": "Сервер", "channel": "main", "on_air": true, "base": {"x": 1}});
    s.ok("PUT", "/main/mirror/remote", remote).await;
    assert_eq!(s.ok("GET", "", Value::Null).await[0]["remote"]["label"], "Сервер");
    assert_eq!(s.ok("GET", "/main/mirror/remote", Value::Null).await["base"]["x"], 1);
    let (st, v) = s.call("POST", "/main/start", Value::Null).await;
    assert_ne!(st, StatusCode::OK);
    assert!(v["error"].as_str().unwrap().contains("Сервер"), "{v}");
    s.ok("DELETE", "/main/mirror/remote", Value::Null).await;
    assert!(s.ok("GET", "", Value::Null).await[0]["remote"].is_null());

    // the air is taken over while stopped, the log arrives with it
    let mut air = s.ok("GET", "/main/mirror/air", Value::Null).await;
    air["state"]["manual"] = json!(true);
    air["asrun"] = json!({"2026-01-01.jsonl": "{}\n"});
    s.ok("PUT", "/main/mirror/air", air.clone()).await;
    assert!(s.dir.path().join("channels/main/asrun/2026-01-01.jsonl").is_file());
    assert_eq!(s.ok("GET", "/main/mirror/air", Value::Null).await["state"]["manual"], true);
    air["asrun"] = json!({"../x.jsonl": ""});
    assert_eq!(s.call("PUT", "/main/mirror/air", air).await.0, StatusCode::BAD_REQUEST);
}
