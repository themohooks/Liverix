//! Watched folder: a new file joins the library and the end of a playlist.

use std::time::Duration;

use lvx_core::config::WatchFolder;
use lvx_core::playlist::Playlist;
use lvx_core::project::Project;
use lvx_engine::Engine;
use lvx_engine::channel::EventKind;

#[tokio::test]
async fn new_file_is_added_in_place_and_appended_to_the_playlist() {
    let dir = tempfile::tempdir().unwrap();
    let inbox = dir.path().join("inbox");
    std::fs::create_dir_all(inbox.join("sub")).unwrap();
    std::fs::write(inbox.join("sub").join("Утренний_анонс.png"), b"not really a png").unwrap();
    std::fs::write(inbox.join("notes.txt"), b"ignored").unwrap();

    let mut project = Project::init(dir.path(), "main").unwrap();
    let ch = project.channel_mut("main").unwrap();
    ch.config.autostart = false;
    ch.playlists.push(Playlist::new("news"));
    let mut wf = WatchFolder::new(&inbox.to_string_lossy());
    wf.folder = "Входящие".into();
    wf.category = Some("Анонсы".into());
    wf.playlist = Some("news".into());
    wf.settle = lvx_core::Dur::ZERO;
    ch.config.watch.push(wf);
    ch.save().unwrap();

    let engine = Engine::start(dir.path()).unwrap();
    let h = engine.channel("main").unwrap();
    let mut events = h.subscribe();
    let ev = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let EventKind::MediaWatched { media, playlist, .. } = events.recv().await.unwrap().kind {
                return (media, playlist);
            }
        }
    })
    .await
    .expect("file imported");
    assert_eq!(ev.0.len(), 1);
    assert_eq!(ev.1.as_deref(), Some("news"));
    let (item, entries) = h.read(|d| (d.library.get(&ev.0[0]).cloned().unwrap(), d.playlists[0].entries.clone()));
    assert_eq!(item.title, "Утренний анонс");
    assert_eq!(item.folder, "Входящие");
    assert_eq!(item.category.as_deref(), Some("Анонсы"));
    assert!(item.added_at.is_some());
    assert!(dir.path().join("inbox/sub/Утренний_анонс.png").exists(), "the file stays where it is");
    assert_eq!(entries.iter().map(|e| e.media.clone()).collect::<Vec<_>>(), ev.0);
    // saved to disk, so it survives a restart
    let saved = Project::load(dir.path()).unwrap();
    assert!(saved.channels[0].library.get(&ev.0[0]).is_some());
}
