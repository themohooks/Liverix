//! Video files made of the channel's material, faster than real time and
//! without touching the broadcast.
//!
//! * [`video`]: a saved video, a playlist with graphics over it
//! * [`air`]: a stretch of the air, from the recordings, the as-run log
//!   and the schedule
//! * [`render`]: puts the pieces of either together
//! * [`graphics`]: the screen graphics, frame by frame on the video's clock

pub mod air;
pub mod graphics;
pub mod render;
pub mod video;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::{Semaphore, SemaphorePermit};

use lvx_core::media::{MediaItem, MediaKind};
use lvx_core::project::{ChannelData, paths};
use lvx_core::rundown::RundownItem;
use lvx_core::video::{Container, ExportFormat};
use lvx_core::{Dur, WallTime};

use crate::channel::ChannelHandle;
use crate::jobs::JobCtl;
use crate::library::probe_item;

/// Finished videos, in the channel's folder.
pub const EXPORTS_DIR: &str = "exports";
/// Ending of a file that is still being written.
const PART: &str = ".part";
/// Left on the disk at any time: the broadcast records there too.
const MIN_FREE: u64 = 500 * 1024 * 1024;

/// Everything one file is made of.
#[derive(Clone)]
pub struct Assembly {
    /// The channel as it was when the export was asked for, with the frame
    /// and the graphics of the file.
    pub data: Arc<ChannelData>,
    pub root: PathBuf,
    pub format: ExportFormat,
    /// What airs, in order; the pieces take from it. Items around the
    /// pieces are here too: "next up" plates and programme clocks see them.
    pub items: Vec<RundownItem>,
    pub pieces: Vec<Piece>,
    pub warnings: Vec<String>,
}

/// One stretch of the file.
#[derive(Debug, Clone, PartialEq)]
pub struct Piece {
    pub source: Source,
    /// The clock at its first frame.
    pub start: WallTime,
    pub duration_ms: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    /// Part of `items[index]`, starting `offset_ms` into it; graphics are
    /// drawn over it.
    Item { index: usize, offset_ms: i64 },
    /// Part of a recording: the graphics are in the picture already.
    Recorded { file: PathBuf, seek_ms: i64, tracks: u32 },
}

impl Assembly {
    /// `data` with the frame, sound and graphics settings of a file.
    pub fn snapshot(data: &ChannelData, format: &ExportFormat) -> ChannelData {
        let mut d = data.clone();
        d.config.video = format.frame(&d.config.video);
        // one sound track, and nothing is ever inserted over it
        d.config.audio.second_lang = None;
        d.config.audio.duck = None;
        if !d.config.graphics.enabled {
            d.graphics = Default::default();
        }
        d
    }

    /// Length of every piece in frames; their sum is the length of the file.
    pub fn frames(&self) -> Vec<u64> {
        let fps = self.data.config.video.fps;
        self.pieces.iter().map(|p| (p.duration_ms as f64 * fps / 1000.0).round().max(1.0) as u64).collect()
    }

    pub fn duration_ms(&self) -> i64 {
        frames_ms(self.frames().iter().sum(), self.data.config.video.fps)
    }
}

pub(crate) fn frames_ms(frames: u64, fps: f64) -> i64 {
    (frames as f64 * 1000.0 / fps.max(1.0)).round() as i64
}

/// One export at a time: they take all the processor the broadcast leaves.
static SLOT: Semaphore = Semaphore::const_new(1);

/// Wait for the exports before this one.
async fn slot(ctl: &JobCtl) -> Result<SemaphorePermit<'static>, String> {
    loop {
        if let Ok(p) = SLOT.try_acquire() {
            return Ok(p);
        }
        ctl.check()?;
        ctl.progress(0.0, "ожидание очереди");
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

/// Enough room on the disk to go on.
fn check_space(dir: &Path) -> Result<(), String> {
    match crate::system::free_space(dir) {
        Some(free) if free < MIN_FREE => Err(format!("not enough disk space: {} MB left", free / 1024 / 1024)),
        _ => Ok(()),
    }
}

/// `title` as the beginning of a file name: without the characters file
/// systems reject and not too long. Empty when nothing is left of it.
fn file_stem(title: &str) -> String {
    let clean: String = title
        .chars()
        .map(|c| if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') { ' ' } else { c })
        .collect();
    let short: String = clean.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(80).collect();
    short.trim_matches(|c: char| c == '.' || c == ' ').to_string()
}

/// The file being written; removed unless [`Output::finish`]ed.
struct Output {
    part: PathBuf,
    path: PathBuf,
}

impl Output {
    fn new(dir: &Path, stem: &str, container: Container) -> Result<Self, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        check_space(dir)?;
        let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
        let ext = container.extension();
        let path = (1..)
            .map(|n| if n == 1 { format!("{stem}-{stamp}.{ext}") } else { format!("{stem}-{stamp}-{n}.{ext}") })
            .map(|name| dir.join(name))
            .find(|p| !p.exists())
            .ok_or("no free file name")?;
        let mut part = path.clone().into_os_string();
        part.push(PART);
        Ok(Output { part: part.into(), path })
    }

    fn finish(self) -> Result<PathBuf, String> {
        std::fs::rename(&self.part, &self.path).map_err(|e| format!("{}: {e}", self.path.display()))?;
        Ok(self.path.clone())
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.part);
    }
}

/// How the file is made.
enum Work {
    Render(Assembly),
    /// Recordings joined without encoding.
    Copy(Vec<lvx_media::args::offline::Cut>, Container),
}

struct Request {
    stem: String,
    title: String,
    to_library: bool,
    work: Work,
}

/// Job body common to all exports.
async fn run(h: ChannelHandle, req: Request, ctl: JobCtl) -> Result<Value, String> {
    let _slot = slot(&ctl).await?;
    let app = h.shared.app.clone();
    let root = h.shared.root.clone();
    let dir = h.read(|d| d.dir.join(EXPORTS_DIR));
    let (container, mut warnings) = match &req.work {
        Work::Render(a) => (a.format.container, a.warnings.clone()),
        Work::Copy(_, c) => (*c, vec![]),
    };
    let out = Output::new(&dir, &req.stem, container)?;
    let ff = &app.ffmpeg;
    match req.work {
        Work::Render(a) => warnings.extend(render::render(a, &ff.ffmpeg, &ff.loglevel, &out.part, &ctl).await?),
        Work::Copy(cuts, c) => render::copy(&cuts, c, &ff.ffmpeg, &ff.loglevel, &out.part, &ctl).await?,
    }
    let path = out.finish()?;
    let mut media = None;
    if req.to_library {
        ctl.progress(0.99, "добавление в медиатеку");
        match add_to_library(&h, &root, &path, &req.title, &ff.ffprobe).await {
            Ok(id) => media = Some(id),
            Err(e) => warnings.push(format!("not added to the library: {e}")),
        }
    }
    let file = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    Ok(json!({ "file": file, "path": path.to_string_lossy(), "media": media, "warnings": warnings }))
}

async fn add_to_library(h: &ChannelHandle, root: &Path, path: &Path, title: &str, ffprobe: &str) -> Result<String, String> {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let mut item = MediaItem::new(stem.clone(), paths::to_stored(root, path), MediaKind::Program, Dur(0));
    item.title = title.to_string();
    item.added_at = Some(chrono::Local::now().naive_local());
    probe_item(&mut item, root, ffprobe).await?;
    h.modify(move |d| {
        item.id = d.library.unique_id(&stem);
        let id = item.id.clone();
        d.library.upsert(item);
        Ok(id)
    })
    .await
    .map_err(|e| e.to_string())
}

/// A finished video.
#[derive(Debug, Clone, Serialize, serde::Deserialize, PartialEq)]
pub struct ExportFile {
    pub name: String,
    pub path: String,
    pub size: u64,
    /// Local time, `YYYY-MM-DD HH:MM:SS`.
    pub created: String,
}

/// Finished videos in the channel's folder, newest first.
pub fn list(channel_dir: &Path) -> Vec<ExportFile> {
    let Ok(rd) = std::fs::read_dir(channel_dir.join(EXPORTS_DIR)) else { return vec![] };
    let mut v: Vec<ExportFile> = rd
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| Container::ALL.iter().any(|c| x == c.extension())))
        .filter_map(|e| {
            let meta = e.metadata().ok().filter(|m| m.is_file())?;
            let modified = chrono::DateTime::<chrono::Local>::from(meta.modified().ok()?);
            Some(ExportFile {
                name: e.file_name().to_string_lossy().into_owned(),
                path: e.path().to_string_lossy().into_owned(),
                size: meta.len(),
                created: modified.format("%Y-%m-%d %H:%M:%S").to_string(),
            })
        })
        .collect();
    v.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| b.name.cmp(&a.name)));
    v
}

/// The path of a finished video by its name (a plain name from [`list`]).
pub fn file(channel_dir: &Path, name: &str) -> Option<PathBuf> {
    list(channel_dir).into_iter().find(|f| f.name == name).map(|f| f.path.into())
}

/// Delete a finished video. One that the library uses stays.
pub fn delete(data: &ChannelData, root: &Path, name: &str) -> Result<(), String> {
    let path = file(&data.dir, name).ok_or_else(|| format!("no such file: {name}"))?;
    if let Some(m) = data.library.items.iter().find(|m| !m.is_url() && !m.is_scene() && paths::resolve(root, &m.path) == path) {
        return Err(format!("the file is in the media library as '{}'; remove it there first", m.title));
    }
    std::fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_finished_videos_are_listed_and_found() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(EXPORTS_DIR);
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["a.mp4", "b.mp4.part", "notes.txt"] {
            std::fs::write(dir.join(f), "x").unwrap();
        }
        std::fs::write(tmp.path().join("secret.mp4"), "x").unwrap();
        assert_eq!(list(tmp.path()).iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["a.mp4"]);
        assert!(file(tmp.path(), "a.mp4").is_some());
        assert!(file(tmp.path(), "../secret.mp4").is_none());
    }

    #[test]
    fn a_title_names_the_file() {
        assert_eq!(file_stem("Новости: 21/10  «итоги»"), "Новости 21 10 «итоги»");
        assert_eq!(file_stem("..\\..\\x?"), "x");
        assert_eq!(file_stem(" .. "), "");
        assert_eq!(file_stem(&"я".repeat(200)).chars().count(), 80);
    }

    #[test]
    fn an_unfinished_file_does_not_stay() {
        let tmp = tempfile::tempdir().unwrap();
        let o = Output::new(tmp.path(), "v", Container::Mp4).unwrap();
        let part = o.part.clone();
        std::fs::write(&part, "x").unwrap();
        drop(o);
        assert!(!part.exists());
        let o = Output::new(tmp.path(), "v", Container::Mp4).unwrap();
        std::fs::write(&o.part, "x").unwrap();
        let done = o.finish().unwrap();
        assert!(done.exists() && done.extension().unwrap() == "mp4");
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod ffmpeg_tests;
