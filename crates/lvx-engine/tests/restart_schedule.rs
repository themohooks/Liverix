//! The grid started over on a real channel with a null output.

use std::time::Duration;

use chrono::NaiveTime;
use lvx_core::{
    Dur,
    media::{MediaItem, MediaKind, Scene},
    playlist::Playlist,
    project::Project,
    schedule::{Block, BlockSource, DayTemplate, Schedule, WeekMap},
};
use lvx_engine::{
    Engine,
    channel::{Command, EventKind},
};

#[tokio::test]
#[ignore = "requires FFmpeg with libx264"]
async fn grid_starts_over_on_air_and_from_a_stopped_channel() {
    let dir = tempfile::tempdir().unwrap();
    let mut project = Project::init(dir.path(), "main").unwrap();
    let channel = project.channel_mut("main").unwrap();
    channel.config.autostart = false;
    channel.config.video.width = 160;
    channel.config.video.height = 90;
    channel.config.encoder.video_codec = "libx264".into();
    channel.config.encoder.preset = "ultrafast".into();
    channel.config.encoder.threads = 1;
    channel.config.preview.enabled = false;
    channel.config.graphics.enabled = false;
    for id in ["a", "b", "c"] {
        channel.library.upsert(MediaItem::scene(id, MediaKind::Program, Dur::secs(600), Scene::default()));
    }
    channel.playlists = vec![Playlist::new("first").with_media(&["a", "b"]), Playlist::new("second").with_media(&["c"])];
    // both blocks start before any time the test can run at
    let block = |id: &str, sec, playlist: &str| {
        Block::new(id, NaiveTime::from_hms_opt(0, 0, sec), BlockSource::Playlist { playlist: playlist.into(), restart: false })
    };
    let blocks = vec![block("one", 0, "first"), block("two", 1, "second")];
    channel.schedules.schedules = vec![Schedule {
        id: "main".into(),
        enabled: true,
        week: WeekMap { default: Some("day".into()), ..Default::default() },
        templates: vec![DayTemplate { id: "day".into(), blocks, ..Default::default() }],
        ..Default::default()
    }];
    channel.save().unwrap();

    let engine = Engine::start(dir.path()).unwrap();
    let channel = engine.channel("main").unwrap();
    let mut events = channel.subscribe();
    let result = tokio::time::timeout(Duration::from_secs(50), async {
        let mut started = async || loop {
            if let EventKind::ItemStarted { item } = events.recv().await.unwrap().kind {
                break item.media;
            }
        };
        channel.send(Command::Start).await.unwrap();
        assert_eq!(started().await, "c", "joined by the clock");
        channel.send(Command::RestartSchedule).await.unwrap();
        assert_eq!(started().await, "a");
        channel.send(Command::Skip).await.unwrap();
        assert_eq!(started().await, "b");
        // again inside the same block, out of manual mode
        channel.send(Command::Manual { enabled: true }).await.unwrap();
        channel.send(Command::RestartSchedule).await.unwrap();
        assert_eq!(started().await, "a");
        channel.send(Command::Skip).await.unwrap();
        assert_eq!(started().await, "b");
        // a stopped channel: "b" is not resumed
        channel.send(Command::Stop).await.unwrap();
        channel.send(Command::RestartSchedule).await.unwrap();
        assert_eq!(started().await, "a");
        assert!(channel.status().output.running);
    })
    .await;
    engine.shutdown().await;
    result.expect("timed out");
}
