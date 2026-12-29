//! Whole files made with a real ffmpeg (`cargo test -- --ignored`).

use std::path::Path;
use std::process::Command;

use lvx_core::Dur;
use lvx_core::config::ChannelConfig;
use lvx_core::media::{Library, MediaItem, MediaKind};
use lvx_core::playlist::Playlist;
use lvx_core::project::ChannelData;
use lvx_core::video::VideoProject;

use super::*;
use crate::jobs::{JobInfo, JobState, Jobs};

fn ffmpeg(args: &[&str]) {
    let o = Command::new("ffmpeg").args(["-v", "error", "-y"]).args(args).output().unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
}

/// `secs` of one colour with a tone.
fn clip(dir: &Path, name: &str, color: &str, secs: f64, sound: Option<f64>) {
    let (v, s) = (format!("color={color}:s=320x180:r=25:d={secs}"), sound.unwrap_or(0.1));
    let a = format!("sine=440:d={s}");
    let out = dir.join(name);
    let mut args = vec!["-f", "lavfi", "-i", &v];
    if sound.is_some() {
        args.extend(["-f", "lavfi", "-i", &a, "-c:a", "aac"]);
    }
    let out = out.to_string_lossy().into_owned();
    args.extend(["-c:v", "libx264", "-pix_fmt", "yuv420p", &out]);
    ffmpeg(&args);
}

fn media(id: &str, secs: i64, sound: bool) -> MediaItem {
    let mut m = MediaItem::new(id, format!("{id}.mp4"), MediaKind::Program, Dur::secs(secs));
    m.probe.has_audio = sound;
    m.probe.video = Some(Default::default());
    m
}

/// A plate-like box from the 2nd to the 5th second.
fn graphics() -> lvx_core::graphics::GraphicsConfig {
    serde_json::from_value(serde_json::json!({
        "elements": [{ "id": "box", "type": "rect", "width": 320, "height": 180, "color": "#ffffff",
                       "animation": { "in": "none", "out": "none" } }],
        "rules": [{ "id": "r", "element": "box", "timing": { "after_start": "2s", "duration": "3s" } }],
    }))
    .unwrap()
}

fn channel(root: &Path) -> ChannelData {
    let mut d = ChannelData::new(root.join("ch"), ChannelConfig::new("a"));
    d.config.video.width = 320;
    d.config.video.height = 180;
    d.config.video.fps = 25.0;
    d
}

async fn job(a: Assembly, out: std::path::PathBuf, cancel: bool) -> JobInfo {
    let jobs = Jobs::default();
    let id = jobs.spawn("t", "t", None, move |ctl| async move {
        let w = render::render(a, "ffmpeg", "error", &out, &ctl).await?;
        Ok(json!(w))
    });
    if cancel {
        tokio::time::sleep(Duration::from_millis(700)).await;
        jobs.cancel_or_dismiss(id);
    }
    loop {
        let j = jobs.get(id).unwrap();
        if j.state != JobState::Running {
            return j;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Mean colour of the frame at `at`.
fn color(file: &Path, at: f64) -> [u8; 3] {
    let o = Command::new("ffmpeg")
        .args(["-v", "error", "-ss", &at.to_string(), "-i", &file.to_string_lossy()])
        .args(["-frames:v", "1", "-vf", "scale=1:1", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"])
        .output()
        .unwrap();
    o.stdout[..3].try_into().unwrap()
}

fn close(a: [u8; 3], b: [u8; 3]) -> bool {
    a.iter().zip(b).all(|(x, y)| x.abs_diff(y) < 40)
}

/// (video, audio) length of the file, seconds.
fn lengths(file: &Path) -> (f64, f64) {
    let get = |s: &str| {
        let o = Command::new("ffprobe")
            .args(["-v", "error", "-select_streams", s, "-show_entries", "stream=duration", "-of", "csv=p=0"])
            .arg(file)
            .output()
            .unwrap();
        String::from_utf8_lossy(&o.stdout).trim().trim_end_matches(',').parse().unwrap()
    };
    (get("v:0"), get("a:0"))
}

const RED: [u8; 3] = [255, 0, 0];
const GREEN: [u8; 3] = [0, 128, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const WHITE: [u8; 3] = [255, 255, 255];

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs ffmpeg"]
async fn a_playlist_with_graphics_becomes_a_file() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    clip(root, "a.mp4", "red", 8.0, Some(8.0));
    clip(root, "b.mp4", "green", 3.0, None);
    // the picture ends a second before the sound
    clip(root, "c.mp4", "blue", 2.0, Some(3.0));
    let mut d = channel(root);
    d.library = Library::new(vec![media("a", 8, true), media("b", 3, false), media("c", 3, true)]);
    d.playlists = vec![Playlist::new("p").with_media(&["a", "b", "c"])];
    let mut v = VideoProject::new("v", "p");
    v.graphics = graphics();
    let a = video::assembly(&d, root, &v).unwrap();
    let out = root.join("out.mp4.part");
    let j = job(a, out.clone(), false).await;
    assert_eq!(j.state, JobState::Done, "{}", j.message);
    assert_eq!(j.result.unwrap(), json!([]));
    let (vl, al) = lengths(&out);
    assert!((vl - 14.0).abs() < 0.05 && (al - 14.0).abs() < 0.06, "{vl} {al}");
    for (at, want) in [(1.0, RED), (3.0, WHITE), (6.0, RED), (7.9, RED), (8.1, GREEN), (10.5, WHITE), (11.1, BLUE), (13.8, WHITE)] {
        assert!(close(color(&out, at), want), "at {at}: {:?}, not {want:?}", color(&out, at));
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs ffmpeg"]
async fn recordings_and_rebuilt_pieces_join_up() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    clip(root, "rec1.mkv", "red", 10.0, Some(10.0));
    clip(root, "a.mp4", "green", 10.0, Some(10.0));
    let mut d = channel(root);
    d.library = Library::new(vec![media("a", 10, true)]);
    d.playlists = vec![Playlist::new("p").with_media(&["a"])];
    let v = VideoProject::new("v", "p");
    let mut a = video::assembly(&d, root, &v).unwrap();
    let start = a.items[0].start;
    let rec = |seek_ms, tracks| Source::Recorded { file: root.join("rec1.mkv"), seek_ms, tracks };
    a.pieces = vec![
        Piece { source: rec(4000, 1), start, duration_ms: 3000 },
        Piece { source: Source::Item { index: 0, offset_ms: 5000 }, start, duration_ms: 2000 },
        Piece { source: Source::Item { index: 0, offset_ms: 0 }, start, duration_ms: 1000 },
        Piece { source: rec(1000, 1), start, duration_ms: 2000 },
    ];
    let mut gone = a.items[0].clone();
    gone.media = "gone".into();
    a.items.push(gone);
    a.pieces.push(Piece { source: Source::Item { index: 1, offset_ms: 0 }, start, duration_ms: 1000 });
    let out = root.join("out.mp4.part");
    let j = job(a, out.clone(), false).await;
    assert_eq!(j.state, JobState::Done, "{}", j.message);
    assert_eq!(j.result.unwrap().as_array().unwrap().len(), 1, "the deleted clip is reported");
    let (vl, al) = lengths(&out);
    assert!((vl - 9.0).abs() < 0.05 && (al - 9.0).abs() < 0.06, "{vl} {al}");
    for (at, want) in [(2.9, RED), (3.1, GREEN), (5.9, GREEN), (6.1, RED), (7.9, RED)] {
        assert!(close(color(&out, at), want), "at {at}: {:?}, not {want:?}", color(&out, at));
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs ffmpeg"]
async fn cancelling_stops_the_work() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    clip(root, "a.mp4", "red", 5.0, Some(5.0));
    let mut d = channel(root);
    // far more than can be done before the cancel
    d.library = Library::new(vec![media("a", 5, true)]);
    d.playlists = vec![Playlist::new("p").with_media(&["a"; 2000])];
    let mut v = VideoProject::new("v", "p");
    v.graphics = graphics();
    let a = video::assembly(&d, root, &v).unwrap();
    let o = Output::new(root, "x", Container::Mp4).unwrap();
    let part = o.part.clone();
    let started = std::time::Instant::now();
    let j = job(a, part.clone(), true).await;
    assert_eq!(j.state, JobState::Cancelled);
    assert!(started.elapsed() < Duration::from_secs(8), "{:?}", started.elapsed());
    drop(o);
    assert!(!part.exists());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs ffmpeg"]
async fn a_still_of_the_video() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    clip(root, "a.mp4", "red", 8.0, Some(8.0));
    let mut d = channel(root);
    d.library = Library::new(vec![media("a", 8, true)]);
    d.playlists = vec![Playlist::new("p").with_media(&["a"])];
    let mut v = VideoProject::new("v", "p");
    v.graphics = graphics();
    for (at, want) in [(1000, RED), (3000, WHITE), (7990, RED)] {
        let a = video::assembly(&d, root, &v).unwrap();
        let (piece, offset, png) = video::overlay(a.clone(), at).unwrap();
        let jpg = render::still(&a, piece, offset, &png, 160, "ffmpeg", "error").await.unwrap();
        let img = image::load_from_memory(&jpg).unwrap().to_rgb8();
        assert_eq!(img.dimensions(), (160, 90));
        assert!(close(img.get_pixel(80, 45).0, want), "at {at}: {:?}", img.get_pixel(80, 45));
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs ffmpeg"]
async fn recordings_are_joined_without_encoding() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    clip(root, "r1.mkv", "red", 10.0, Some(10.0));
    clip(root, "r2.mkv", "blue", 10.0, Some(10.0));
    let cut = |f: &str, a, b| lvx_media::args::offline::Cut { file: root.join(f), from_ms: a, to_ms: b };
    let cuts = vec![cut("r1.mkv", 0, 10_000), cut("r2.mkv", 0, 5000)];
    let out = root.join("out.mp4.part");
    let jobs = Jobs::default();
    let o = out.clone();
    let id = jobs.spawn("t", "t", None, move |ctl| async move {
        render::copy(&cuts, Container::Mp4, "ffmpeg", "error", &o, &ctl).await?;
        Ok(Value::Null)
    });
    while jobs.get(id).unwrap().state == JobState::Running {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(jobs.get(id).unwrap().state, JobState::Done, "{}", jobs.get(id).unwrap().message);
    let (vl, _) = lengths(&out);
    assert!((vl - 15.0).abs() < 0.3, "{vl}");
    assert!(close(color(&out, 3.0), RED) && close(color(&out, 12.0), BLUE));
    assert!(!root.join("out.mp4.ffconcat.part").exists());
}

#[test]
fn the_overlay_of_a_moment() {
    let tmp = tempfile::tempdir().unwrap();
    let mut d = channel(tmp.path());
    d.library = Library::new(vec![media("a", 8, true)]);
    d.playlists = vec![Playlist::new("p").with_media(&["a", "a"])];
    let mut v = VideoProject::new("v", "p");
    v.graphics = graphics();
    let at = |ms| {
        let a = video::assembly(&d, tmp.path(), &v).unwrap();
        let (piece, offset, png) = video::overlay(a, ms).unwrap();
        (piece, offset, png.len())
    };
    let (empty, full) = (at(1000), at(3000));
    assert_eq!((empty.0, empty.1), (0, 1000));
    assert_ne!(empty.2, full.2);
    let second = at(11_000);
    assert_eq!((second.0, second.1, second.2), (1, 3000, full.2));
}
