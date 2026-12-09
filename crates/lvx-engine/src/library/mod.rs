//! Media library operations needing IO: importing files (with probing),
//! re-probing and availability scans.
//!
//! * [`storage`] — copying media into the channel's own folder
//! * [`backgrounds`] — ready-made backgrounds and video loops of a channel
//! * [`watch`] — folders whose new files are added automatically
//! * [`sponsor`] — SponsorBlock segments of downloaded videos, cutting them out

pub mod backgrounds;
pub mod smart;
pub mod sponsor;
pub mod storage;
pub mod watch;

use std::path::{Path, PathBuf};

use lvx_core::Dur;
use lvx_core::media::{MediaItem, MediaKind};
use lvx_core::project::{ChannelData, paths};

const MEDIA_EXT: &[&str] = &[
    "mp4", "mkv", "mov", "avi", "ts", "m2ts", "mxf", "webm", "flv", "mpg", "mpeg", "wmv", "m4v", "mp3", "wav", "flac", "aac", "m4a", "ogg",
];
pub(crate) const IMAGE_EXT: &[&str] = &["png", "jpg", "jpeg", "bmp", "webp"];

/// Options for importing media.
#[derive(Debug, Clone, Default)]
pub struct ImportOptions {
    pub kind: Option<MediaKind>,
    pub category: Option<String>,
    pub recursive: bool,
    /// Duration for still images.
    pub image_duration: Option<Dur>,
    /// Library folder for the new items.
    pub folder: String,
}

/// Collect media files from paths (files or directories).
pub fn collect_files(inputs: &[PathBuf], recursive: bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for p in inputs {
        if p.is_dir() {
            walk(p, recursive, &mut out);
        } else {
            out.push(p.clone());
        }
    }
    out.sort();
    out
}

fn walk(dir: &Path, recursive: bool, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            if recursive {
                walk(&p, recursive, out);
            }
        } else if is_media(&p) {
            out.push(p);
        }
    }
}

pub(crate) fn ext(p: &Path) -> String {
    p.extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase()
}

pub fn is_media(p: &Path) -> bool {
    let e = ext(p);
    MEDIA_EXT.contains(&e.as_str()) || IMAGE_EXT.contains(&e.as_str())
}

/// URLs as given, directories expanded to their media files.
pub fn expand_inputs(inputs: &[String], recursive: bool) -> Vec<String> {
    let mut files: Vec<String> = Vec::new();
    for i in inputs {
        if lvx_core::media::is_url(i) {
            files.push(i.clone());
        } else {
            files.extend(collect_files(&[PathBuf::from(i)], recursive).into_iter().map(|p| p.to_string_lossy().into_owned()));
        }
    }
    files
}

/// Import files or URLs into the library, probing each. Returns ids added
/// and errors per input.
pub async fn import(
    data: &mut ChannelData,
    root: &Path,
    ffprobe: &str,
    inputs: &[String],
    opt: &ImportOptions,
) -> (Vec<String>, Vec<String>) {
    let mut added = Vec::new();
    let mut errors = Vec::new();
    for f in expand_inputs(inputs, opt.recursive) {
        let is_url = lvx_core::media::is_url(&f);
        let stored = if is_url { f.clone() } else { paths::to_stored(root, Path::new(&f)) };
        if data.library.items.iter().any(|m| m.path == stored) {
            errors.push(format!("{f}: already in library"));
            continue;
        }
        let stem = if is_url {
            f.rsplit('/').next().unwrap_or("stream").to_string()
        } else {
            Path::new(&f).file_stem().and_then(|s| s.to_str()).unwrap_or("item").to_string()
        };
        let mut item = new_item(&data.library, &stored, &stem, is_url, IMAGE_EXT.contains(&ext(Path::new(&f)).as_str()), opt);
        if let Err(e) = probe_item(&mut item, root, ffprobe).await {
            errors.push(format!("{f}: {e}"));
            continue;
        }
        added.push(item.id.clone());
        data.library.upsert(item);
    }
    (added, errors)
}

/// A library item for `stored` (not probed yet).
pub fn new_item(lib: &lvx_core::media::Library, stored: &str, stem: &str, is_url: bool, is_image: bool, opt: &ImportOptions) -> MediaItem {
    let is_image = is_image && !is_url;
    let kind = opt.kind.unwrap_or(if is_image {
        MediaKind::Image
    } else if is_url {
        MediaKind::Stream
    } else {
        MediaKind::Program
    });
    let mut item = MediaItem::new(lib.unique_id(stem), stored, kind, Dur::ZERO);
    item.title = stem.replace(['_', '.'], " ");
    item.category = opt.category.clone();
    item.folder = lvx_core::media::folders::normalize(&opt.folder);
    item.added_at = Some(chrono::Local::now().naive_local());
    if is_image {
        item.duration = opt.image_duration.unwrap_or(Dur::secs(10));
    }
    item
}

/// Fill duration and stream info. Images need no probing; a stream that
/// cannot be probed now is still accepted (it may be offline).
pub async fn probe_item(item: &mut MediaItem, root: &Path, ffprobe: &str) -> Result<(), String> {
    if (item.kind == MediaKind::Image && !item.is_url()) || item.is_scene() {
        return Ok(());
    }
    match lvx_media::probe::probe(ffprobe, &paths::resolve_str(root, &item.path)).await {
        Ok(p) => {
            item.duration = Dur(p.duration_ms);
            item.probe = p.info;
            attach_subtitles(item, root);
            Ok(())
        }
        Err(_) if item.is_url() => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// Subtitle files next to `media`: `film.srt`, `film.rus.srt`, `film.en.ass`
/// (path, language from the name).
pub fn sibling_subtitles(media: &Path) -> Vec<(PathBuf, String)> {
    use lvx_core::media::subtitles::{SUBTITLE_EXT, lang_from_name};
    let (Some(dir), Some(stem)) = (media.parent(), media.file_stem().and_then(|s| s.to_str())) else {
        return vec![];
    };
    let Ok(rd) = std::fs::read_dir(dir) else { return vec![] };
    let mut found: Vec<(PathBuf, String)> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && SUBTITLE_EXT.contains(&ext(p).as_str()))
        .filter_map(|p| {
            let fstem = p.file_stem()?.to_str()?.to_string();
            let same = fstem == stem || fstem.strip_prefix(stem).is_some_and(|r| r.starts_with('.'));
            same.then(|| {
                let lang = lang_from_name(stem, &fstem);
                (p, lang)
            })
        })
        .collect();
    found.sort();
    found
}

/// Refresh `item.subtitles`: files found next to the media are added,
/// listed files that are gone are dropped (and an aired choice of one).
pub fn attach_subtitles(item: &mut MediaItem, root: &Path) {
    use lvx_core::media::{SubtitleFile, SubtitleSource};
    if item.is_url() || item.is_scene() {
        return;
    }
    item.subtitles.retain(|f| paths::resolve(root, &f.path).is_file());
    for (p, lang) in sibling_subtitles(&paths::resolve(root, &item.path)) {
        let stored = paths::to_stored(root, &p);
        if !item.subtitles.iter().any(|f| f.path == stored) {
            item.subtitles.push(SubtitleFile { path: stored, lang });
        }
    }
    if let Some(SubtitleSource::File(p)) = &item.subtitle
        && !item.subtitles.iter().any(|f| &f.path == p)
    {
        item.subtitle = None;
    }
}

/// Re-probe all library items (detects deleted / damaged files).
pub async fn reprobe_all(data: &mut ChannelData, root: &Path, ffprobe: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let ids: Vec<(String, String, bool)> = data
        .library
        .items
        .iter()
        .map(|m| (m.id.clone(), m.path.clone(), m.kind == MediaKind::Image || m.is_url() || m.is_scene()))
        .collect();
    for (id, path, skip) in ids {
        if skip {
            continue;
        }
        let res = lvx_media::probe::probe(ffprobe, &paths::resolve_str(root, &path)).await;
        if let Some(m) = data.library.get_mut(&id) {
            match res {
                Ok(p) => {
                    m.duration = Dur(p.duration_ms);
                    m.probe = p.info;
                    attach_subtitles(m, root);
                }
                Err(e) => {
                    m.probe.error = Some(e.to_string());
                    problems.push(format!("{id}: {e}"));
                }
            }
        }
    }
    problems
}
