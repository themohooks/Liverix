//! Files of a mirrored channel.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

use lvx_core::project::ChannelData;

use super::paths::{self, PathMap};
use crate::error::{EngineError, Result};

/// Folders taken whole: their files are used by name, not by path.
const WHOLE: &[&str] = &["fonts", crate::channel::assets::FILES_DIR];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileEntry {
    /// Portable path.
    pub path: String,
    pub size: u64,
    /// Modification time, ms.
    pub modified: u64,
    /// Kept outside the channel folder: never written to.
    #[serde(default)]
    pub linked: bool,
    /// The documents name it, but it is not on the disk.
    #[serde(default)]
    pub missing: bool,
}

pub fn list(d: &ChannelData, map: &PathMap) -> Vec<FileEntry> {
    let mut names: BTreeSet<String> = map.used.clone();
    for dir in WHOLE {
        collect(&d.dir, &d.dir.join(dir), &mut names);
    }
    names.into_iter().map(|path| entry(map, path)).collect()
}

pub fn entry(map: &PathMap, path: String) -> FileEntry {
    let (file, linked) = map.locate(&path);
    let meta = std::fs::metadata(&file).ok().filter(|m| m.is_file());
    let modified =
        meta.as_ref().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |t| t.as_millis() as u64);
    FileEntry { path, size: meta.as_ref().map_or(0, |m| m.len()), modified, linked, missing: meta.is_none() }
}

fn collect(base: &Path, dir: &Path, out: &mut BTreeSet<String>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            collect(base, &p, out);
        } else if let Ok(rel) = p.strip_prefix(base) {
            let rel = rel.to_string_lossy().replace('\\', "/");
            if paths::is_portable(&rel) {
                out.insert(rel);
            }
        }
    }
}

/// The file behind a portable path the channel uses.
pub fn find(root: &Path, d: &ChannelData, rel: &str) -> Result<PathBuf> {
    paths::check(rel)?;
    let _guard = paths::lock();
    let (file, _) = PathMap::load(root, d)?.locate(rel);
    if file.is_file() { Ok(file) } else { Err(EngineError::Other(format!("файла {rel} нет на диске"))) }
}

/// Where a received file goes; refused for files kept outside the channel.
pub fn target(root: &Path, d: &ChannelData, rel: &str) -> Result<PathBuf> {
    paths::check(rel)?;
    let _guard = paths::lock();
    match PathMap::load(root, d)?.locate(rel) {
        (_, true) => Err(EngineError::Other(format!("{rel}: исходный файл лежит вне папки канала и не изменяется"))),
        (file, false) => Ok(file),
    }
}

/// Put a completely received file in its place.
pub fn receive(from: &Path, to: &Path) -> Result<()> {
    if let Some(dir) = to.parent() {
        std::fs::create_dir_all(dir)?;
    }
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    // another disk (or the old file is being read): copy beside, then swap
    let mut part = to.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    let done = std::fs::copy(from, &part).and_then(|_| std::fs::rename(&part, to));
    if done.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    Ok(done?)
}
