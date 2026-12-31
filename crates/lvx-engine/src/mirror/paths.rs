//! File paths in mirrored documents. A path is stored differently on every
//! machine (`channels/<id>/…`, `D:\Films\…`, `/srv/…`); in a mirrored
//! document it is `channel://<path inside the channel folder>`.
//!
//! A file kept outside the channel folder gets a made-up place in `media/linked/`.
//! `state/mirror.json` remembers which file it stands for, so the original
//! stays where it is and the name never changes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use lvx_core::media::is_url;
use lvx_core::project::{ChannelData, files, paths, rebase::channel_prefix};

use crate::error::{EngineError, Result};

/// Marks a portable path in a mirrored document.
pub const SCHEME: &str = "channel://";
/// Files from outside the channel folder.
const LINKED: &str = "media/linked";
/// Kept in the channel's `state/`.
const FILE: &str = "mirror.json";

/// Folders of a channel that are about this machine only.
const PRIVATE: &[&str] = &["state", "asrun", "runtime", "reports", "playlists"];

/// The only kinds of files a mirror hands out or takes.
const EXTENSIONS: &[&str] = &[
    "mp4", "mkv", "mov", "avi", "ts", "m2ts", "mts", "mxf", "webm", "flv", "mpg", "mpeg", "wmv", "m4v", "vob", "ogv", "3gp", "mp3", "wav",
    "flac", "aac", "m4a", "ogg", "opus", "wma", "aiff", "ac3", "mka", "png", "jpg", "jpeg", "bmp", "webp", "gif", "apng", "svg", "tif",
    "tiff", "tga", "ttf", "otf", "ttc", "woff", "woff2", "srt", "vtt", "ass", "ssa", "html", "htm", "css", "js", "cube", "lottie",
];

/// Names Windows keeps for devices.
fn reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end().to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit())
}

fn known_kind(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, ext)| EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
}

/// `rel` names a content file inside a channel folder on every system.
pub fn is_portable(rel: &str) -> bool {
    let part_ok = |p: &str| {
        !p.is_empty()
            && !p.starts_with('.')
            && !p.ends_with(['.', ' '])
            && !p.chars().any(|c| c.is_control() || matches!(c, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
            && !reserved(p)
    };
    rel.len() <= 1024
        && rel.split('/').all(part_ok)
        && !rel.split('/').next().is_some_and(|first| PRIVATE.iter().any(|p| p.eq_ignore_ascii_case(first)))
        && known_kind(rel)
}

/// [`is_portable`] as an error.
pub fn check(rel: &str) -> Result<()> {
    if is_portable(rel) {
        Ok(())
    } else {
        Err(EngineError::Other(format!("недопустимый путь файла канала: {rel}")))
    }
}

/// The map file is read and written by several requests.
pub(super) fn lock() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Links {
    /// Portable path → where the file is on this machine (stored form).
    #[serde(default)]
    links: BTreeMap<String, String>,
}

/// Translates the paths of one channel.
pub struct PathMap {
    root: PathBuf,
    dir: PathBuf,
    prefix: String,
    file: PathBuf,
    links: BTreeMap<String, String>,
    by_stored: BTreeMap<String, String>,
    dirty: bool,
    /// Portable paths met in the documents.
    pub used: std::collections::BTreeSet<String>,
}

impl PathMap {
    pub fn load(root: &Path, data: &ChannelData) -> Result<Self> {
        let file = data.state_dir().join(FILE);
        let Links { links } = files::read_json_or_default(&file)?;
        Ok(PathMap {
            root: root.to_path_buf(),
            dir: data.dir.clone(),
            prefix: channel_prefix(data.id()),
            by_stored: links.iter().map(|(p, s)| (s.clone(), p.clone())).collect(),
            links,
            file,
            dirty: false,
            used: Default::default(),
        })
    }

    pub fn save(&mut self) -> Result<()> {
        if self.dirty {
            files::write_json(&self.file, &Links { links: self.links.clone() })?;
            self.dirty = false;
        }
        Ok(())
    }

    /// Where a portable path is on this machine, and whether that is
    /// outside the channel's own files.
    pub fn locate(&self, rel: &str) -> (PathBuf, bool) {
        match self.links.get(rel) {
            Some(stored) => (paths::resolve(&self.root, stored), true),
            None => (self.dir.join(rel), false),
        }
    }

    /// The path inside the channel folder, for the channel's own files.
    fn own(&self, stored: &str) -> Option<String> {
        if let Some(rel) = stored.strip_prefix(&self.prefix) {
            return Some(rel.to_string());
        }
        let p = Path::new(stored);
        let rel = p.is_absolute().then(|| p.strip_prefix(&self.dir).ok()).flatten()?;
        Some(rel.to_string_lossy().replace('\\', "/"))
    }

    fn portable(&mut self, s: &str) -> Option<String> {
        if s.is_empty() || s.len() > 1024 || s.contains('\n') || !known_kind(s) || is_url(s) {
            return None;
        }
        let stored = s.replace('\\', "/");
        if let Some(rel) = self.own(&stored).filter(|rel| is_portable(rel)) {
            return Some(rel);
        }
        if let Some(rel) = self.by_stored.get(&stored) {
            return Some(rel.clone());
        }
        // a new file from outside: only when it is really there, so that
        // ordinary text is never taken for a path
        if !paths::resolve(&self.root, &stored).is_file() {
            return None;
        }
        let digest = Sha256::digest(stored.as_bytes());
        let hash: String = digest.iter().take(5).map(|b| format!("{b:02x}")).collect();
        let name: String = stored
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .chars()
            .map(|c| if c.is_control() || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|') { '_' } else { c })
            .collect();
        // the end of a long name keeps the extension
        let skip = name.chars().count().saturating_sub(100);
        let name: String = name.chars().skip(skip).collect();
        let rel = format!("{LINKED}/{hash}-{name}");
        if !is_portable(&rel) {
            return None;
        }
        self.links.insert(rel.clone(), stored.clone());
        self.by_stored.insert(stored, rel.clone());
        self.dirty = true;
        Some(rel)
    }

    /// Make every file path of a document portable.
    pub fn export(&mut self, v: &mut Value) {
        match v {
            Value::String(s) => {
                if let Some(rel) = self.portable(s) {
                    *s = format!("{SCHEME}{rel}");
                    self.used.insert(rel);
                }
            }
            Value::Array(a) => a.iter_mut().for_each(|v| self.export(v)),
            Value::Object(o) => {
                // the names a file once had are text, not paths
                for (_, v) in o.iter_mut().filter(|(k, _)| !matches!(k.as_str(), "original_name" | "title" | "name")) {
                    self.export(v);
                }
            }
            _ => {}
        }
    }

    /// Turn portable paths of a received document into this machine's.
    pub fn import(&self, v: &mut Value) -> Result<()> {
        match v {
            Value::String(s) => {
                if let Some(rel) = s.strip_prefix(SCHEME) {
                    check(rel)?;
                    *s = self.links.get(rel).cloned().unwrap_or_else(|| format!("{}{rel}", self.prefix));
                }
            }
            Value::Array(a) => {
                for v in a {
                    self.import(v)?;
                }
            }
            Value::Object(o) => {
                for (_, v) in o.iter_mut() {
                    self.import(v)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_content_paths_are_portable() {
        for ok in ["media/a.mp4", "avatar.png", "graphics/files/лого 1.png", "fonts/x/y.TTF"] {
            assert!(is_portable(ok), "{ok}");
        }
        for bad in [
            "",
            "../a.mp4",
            "media/../../a.mp4",
            "/etc/a.png",
            "C:/a.png",
            "media\\a.mp4",
            "media/a.mp4 ",
            "media//a.mp4",
            "state/a.png",
            "State/a.png",
            "channel.toml",
            "media/run.exe",
            "media/con.png",
            ".git/a.png",
            "media/a.png:x.png",
        ] {
            assert!(!is_portable(bad), "{bad}");
        }
    }
}
