//! Two real servers in one process, each with its own project.

use std::sync::Arc;

use lvx_core::Dur;
use lvx_core::media::{MediaItem, MediaKind, Scene};
use lvx_core::project::Project;
use lvx_engine::Engine;
use serde_json::{Value, json};

use super::plan::{Choice, Side};
use super::run::{Link, Remote};
use crate::net::api::Api;

struct Place {
    dir: tempfile::TempDir,
    api: Api,
    rt: Option<tokio::runtime::Runtime>,
}

impl Place {
    /// Drop the server the way a lost connection looks from outside.
    fn cut(&mut self) {
        if let Some(rt) = self.rt.take() {
            rt.shutdown_background();
        }
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.cut();
    }
}

fn place(edit: impl FnOnce(&std::path::Path, &mut Project)) -> Place {
    let dir = tempfile::tempdir().unwrap();
    let mut p = Project::init(dir.path(), "main").unwrap();
    let ch = p.channel_mut("main").unwrap();
    ch.config.autostart = false;
    // something small enough to go on air in a test
    ch.config.video.width = 160;
    ch.config.video.height = 90;
    ch.config.encoder.video_codec = "libx264".into();
    ch.config.encoder.preset = "ultrafast".into();
    ch.config.encoder.threads = 1;
    ch.config.preview.enabled = false;
    ch.config.graphics.enabled = false;
    edit(dir.path(), &mut p);
    p.save_app().unwrap();
    p.channel_mut("main").unwrap().save().unwrap();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let addr = rt.block_on(async {
        let engine = Arc::new(Engine::start(dir.path()).unwrap());
        let app = lvx_api::router(lvx_api::AppState::new(engine)).into_make_service_with_connect_info::<std::net::SocketAddr>();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        addr
    });
    // as long as the program itself waits: a busy machine is slow to answer
    let api = Api::aside(&format!("http://{addr}"), None).patient(60);
    Place { dir, api, rt: Some(rt) }
}

fn linked(pc: &Place, server: &Place) -> Link {
    server.api.post("/channels", &json!({ "id": "tv", "name": "tv", "empty": true })).unwrap();
    let link = Link { local: pc.api.clone(), local_id: "main".into(), server: server.api.clone(), server_id: "tv".into() };
    link.save_remote(&Remote { url: server.api.base.clone(), label: "Тест".into(), channel: "tv".into(), ..Default::default() }).unwrap();
    link
}

const GO: &dyn Fn(u64, u64) -> bool = &|_, _| true;

fn first() -> Choice {
    Choice { all: Some(Side::Local), ..Default::default() }
}

fn title(api: &Api, channel: &str, id: &str) -> Option<String> {
    api.get::<Value>(&format!("/channels/{channel}/media/{id}")).ok()?["title"].as_str().map(str::to_string)
}

fn rename(api: &Api, channel: &str, id: &str, title: &str) {
    let path = format!("/channels/{channel}/media/{id}");
    let mut item: Value = api.get(&path).unwrap();
    item["title"] = json!(title);
    api.put(&path, &item).unwrap();
}

#[test]
fn changes_go_both_ways() {
    // over one part, so the copy takes several requests
    let film: Vec<u8> = (0..9_000_000u32).map(|i| (i * 7 % 251) as u8).collect();
    let pc = place(|_, p| {
        let ch = p.channel_mut("main").unwrap();
        std::fs::create_dir_all(ch.dir.join("media")).unwrap();
        std::fs::write(ch.dir.join("media/film.mp4"), &film).unwrap();
        ch.library.upsert(MediaItem::new("film", "channels/main/media/film.mp4", MediaKind::Program, Dur::secs(60)));
        for id in ["a", "b", "c"] {
            ch.library.upsert(MediaItem::scene(id, MediaKind::Program, Dur::secs(60), Scene::default()));
        }
    });
    let mut server = place(|_, _| {});
    let link = linked(&pc, &server);

    let r = link.sync(&first(), GO).unwrap();
    assert!(r.to_server > 0 && r.files == 1 && r.to_local == 0 && r.conflicts.is_empty(), "{r:?}");
    assert_eq!(std::fs::read(server.dir.path().join("channels/tv/media/film.mp4")).unwrap(), film);
    // nothing left to do, and nothing is carried back
    assert!(!link.sync(&Choice::default(), GO).unwrap().changed());

    // one change on each side, one removal
    rename(&pc.api, "main", "a", "Здесь");
    rename(&server.api, "tv", "b", "Там");
    server.api.delete("/channels/tv/media/film").unwrap();
    let r = link.sync(&Choice::default(), GO).unwrap();
    assert!(r.conflicts.is_empty(), "{r:?}");
    assert_eq!(title(&server.api, "tv", "a").as_deref(), Some("Здесь"));
    assert_eq!(title(&pc.api, "main", "b").as_deref(), Some("Там"));
    assert_eq!(title(&pc.api, "main", "film"), None);
    assert!(!link.sync(&Choice::default(), GO).unwrap().changed());

    // the same item on both sides: it waits, the rest does not
    rename(&pc.api, "main", "c", "Моё");
    rename(&server.api, "tv", "c", "Чужое");
    rename(&pc.api, "main", "a", "Ещё раз");
    let r = link.sync(&Choice::default(), GO).unwrap();
    let labels: Vec<_> = r.conflicts.iter().map(|c| c.label.as_str()).collect();
    assert_eq!(labels, ["Материал «Моё»"]);
    assert_eq!(title(&server.api, "tv", "a").as_deref(), Some("Ещё раз"));
    assert_eq!(title(&server.api, "tv", "c").as_deref(), Some("Чужое"));
    let pick = Choice { all: None, keys: [(r.conflicts[0].key.clone(), Side::Server)].into() };
    assert!(link.sync(&pick, GO).unwrap().conflicts.is_empty());
    assert_eq!(title(&pc.api, "main", "c").as_deref(), Some("Чужое"));

    // no server: an error, and the channel here is untouched
    server.cut();
    assert!(link.sync(&Choice::default(), GO).unwrap_err().starts_with("Сервер:"));
    assert_eq!(title(&pc.api, "main", "c").as_deref(), Some("Чужое"));
}

fn state(api: &Api, channel: &str) -> String {
    api.get::<Value>(&format!("/channels/{channel}/status")).unwrap()["state"].as_str().unwrap().to_string()
}

#[test]
#[ignore = "requires FFmpeg with libx264"]
fn the_air_moves_to_the_server_and_back() {
    let scene = |p: &mut Project| {
        p.channel_mut("main").unwrap().library.upsert(MediaItem::scene("a", MediaKind::Program, Dur::secs(600), Scene::default()));
    };
    let pc = place(|_, p| scene(p));
    let server = place(|_, _| {});
    let link = linked(&pc, &server);
    link.sync(&first(), GO).unwrap();
    pc.api.post("/channels/main/start", &json!({})).unwrap();

    link.hand_over(Side::Server, Some(true), GO).unwrap();
    assert_eq!((state(&pc.api, "main"), state(&server.api, "tv")), ("stopped".into(), "on_air".into()));
    assert!(link.remote().unwrap().unwrap().on_air);
    let refused = pc.api.post("/channels/main/start", &json!({})).unwrap_err();
    assert!(refused.contains("вещает с сервера"), "{refused}");

    link.hand_over(Side::Local, None, GO).unwrap();
    assert_eq!((state(&pc.api, "main"), state(&server.api, "tv")), ("on_air".into(), "stopped".into()));
    assert!(!link.remote().unwrap().unwrap().on_air);
    pc.api.post("/channels/main/stop", &json!({})).unwrap();
}
