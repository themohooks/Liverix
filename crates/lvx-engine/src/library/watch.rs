//! Watched folders: media files that appear there are added to the library
//! in place (and, if asked, to the end of a playlist).
//!
//! Folders are scanned on a timer rather than through file-system
//! notifications: this works the same on network drives and needs no
//! extra dependency. A file is taken once its size stops changing, so a
//! file still being copied is not probed half-written.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Weak;
use std::time::{Duration, Instant};

use tokio::sync::{broadcast, mpsc};

use lvx_core::config::WatchFolder;
use lvx_core::playlist::PlaylistEntry;
use lvx_core::project::paths;

use super::{ImportOptions, collect_files, import};
use crate::channel::{ChannelShared, Command, Event, EventKind, Level, Request};

/// How often the folders are scanned.
pub const SCAN_EVERY: Duration = Duration::from_secs(15);

/// Sizes of files waiting to settle, and files that failed to import.
#[derive(Default)]
pub struct Settle {
    pending: HashMap<PathBuf, (u64, Instant)>,
    /// Not media after all (or damaged): retried only when the size changes.
    failed: HashMap<PathBuf, u64>,
}

impl Settle {
    /// Whether `file` of `size` has kept that size for `settle` by `now`.
    pub fn ready(&mut self, file: &Path, size: u64, settle: Duration, now: Instant) -> bool {
        if self.failed.get(file) == Some(&size) {
            return false;
        }
        self.failed.remove(file);
        match self.pending.get(file) {
            Some((s, since)) if *s == size => now.duration_since(*since) >= settle,
            _ => {
                self.pending.insert(file.to_path_buf(), (size, now));
                settle.is_zero()
            }
        }
    }

    fn failed(&mut self, file: &Path) {
        if let Some((size, _)) = self.pending.remove(file) {
            self.failed.insert(file.to_path_buf(), size);
        }
    }

    fn done(&mut self, file: &Path) {
        self.pending.remove(file);
    }

    /// Forget files that are gone.
    fn keep_only(&mut self, present: &HashSet<PathBuf>) {
        self.pending.retain(|p, _| present.contains(p));
        self.failed.retain(|p, _| present.contains(p));
    }
}

/// Watch the folders of a channel until it is removed.
pub async fn run(shared: Weak<ChannelShared>, tx: mpsc::WeakSender<Request>, events: broadcast::Sender<Event>) {
    let mut settle = Settle::default();
    let mut tick = tokio::time::interval(SCAN_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let Some(sh) = shared.upgrade() else { return };
        let folders: Vec<WatchFolder> = {
            let d = sh.data.read().unwrap_or_else(|e| e.into_inner());
            d.config.watch.iter().filter(|w| w.enabled && !w.path.trim().is_empty()).cloned().collect()
        };
        if folders.is_empty() {
            settle = Settle::default();
            continue;
        }
        let mut present = HashSet::new();
        for wf in &folders {
            scan(&sh, &tx, &events, wf, &mut settle, &mut present).await;
        }
        settle.keep_only(&present);
    }
}

async fn scan(
    sh: &ChannelShared,
    tx: &mpsc::WeakSender<Request>,
    events: &broadcast::Sender<Event>,
    wf: &WatchFolder,
    settle: &mut Settle,
    present: &mut HashSet<PathBuf>,
) {
    let dir = paths::resolve(&sh.root, wf.path.trim());
    let recursive = wf.recursive;
    let files = {
        let dir = dir.clone();
        tokio::task::spawn_blocking(move || {
            if !dir.is_dir() {
                return None;
            }
            Some(collect_files(&[dir], recursive).into_iter().filter_map(|f| Some((f.metadata().ok()?.len(), f))).collect::<Vec<_>>())
        })
        .await
        .ok()
        .flatten()
    };
    let Some(files) = files else {
        tracing::debug!(channel = %sh.id, "watched folder not found: {}", dir.display());
        return;
    };
    let known: HashSet<String> = {
        let d = sh.data.read().unwrap_or_else(|e| e.into_inner());
        d.library.items.iter().map(|m| m.path.clone()).collect()
    };
    let now = Instant::now();
    let settle_for = Duration::from_millis(wf.settle.ms().max(0) as u64);
    let mut ready = Vec::new();
    for (size, f) in files {
        present.insert(f.clone());
        if known.contains(&paths::to_stored(&sh.root, &f)) {
            settle.done(&f);
        } else if size > 0 && settle.ready(&f, size, settle_for, now) {
            ready.push(f);
        }
    }
    if ready.is_empty() {
        return;
    }
    let inputs: Vec<String> = ready.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    let opt = ImportOptions {
        kind: wf.kind,
        category: wf.category.clone().filter(|c| !c.trim().is_empty()),
        recursive: false,
        image_duration: None,
        folder: wf.folder.clone(),
    };
    let mut data = sh.data.read().unwrap_or_else(|e| e.into_inner()).clone();
    let (added, errors) = import(&mut data, &sh.root, &sh.app.ffmpeg.ffprobe, &inputs, &opt).await;
    let new_items: Vec<_> = added.iter().filter_map(|id| data.library.get(id).cloned()).collect();
    let imported: HashSet<&str> = new_items.iter().map(|m| m.path.as_str()).collect();
    for f in &ready {
        if imported.contains(paths::to_stored(&sh.root, f).as_str()) {
            settle.done(f);
        } else {
            settle.failed(f);
        }
    }
    for e in &errors {
        tracing::warn!(channel = %sh.id, "watched folder: {e}");
    }
    if new_items.is_empty() {
        return;
    }
    // merge into the live data: it may have changed while files were probed
    let applied = {
        let mut d = sh.data.write().unwrap_or_else(|e| e.into_inner());
        let mut ids = Vec::new();
        for mut item in new_items {
            if d.library.items.iter().any(|m| m.path == item.path) {
                continue;
            }
            if d.library.get(&item.id).is_some() {
                item.id = d.library.unique_id(&item.id);
            }
            ids.push(item.id.clone());
            d.library.upsert(item);
        }
        let mut appended = None;
        if let Some(pl) = wf.playlist.as_deref().filter(|p| !p.is_empty())
            && let Some(p) = d.playlists.iter_mut().find(|p| p.id == pl)
            && p.smart.is_none()
        {
            p.entries.extend(ids.iter().map(|id| PlaylistEntry::new(id.clone())));
            appended = Some(pl.to_string());
        }
        match d.save() {
            Ok(()) => Some((ids, appended)),
            Err(e) => {
                tracing::error!(channel = %sh.id, "watched folder: library not saved: {e}");
                None
            }
        }
    };
    let Some((ids, playlist)) = applied.filter(|(ids, _)| !ids.is_empty()) else { return };
    tracing::info!(channel = %sh.id, "watched folder {}: added {}", wf.path, ids.join(", "));
    let ev = Event {
        channel: sh.id.clone(),
        at: chrono::Local::now().naive_local(),
        level: Level::Info,
        kind: EventKind::MediaWatched { media: ids, folder: wf.path.clone(), playlist },
    };
    let _ = events.send(ev);
    if let Some(tx) = tx.upgrade() {
        let _ = tx.send(Request { cmd: Command::Reload, reply: None }).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_is_taken_once_its_size_settles() {
        let mut s = Settle::default();
        let f = Path::new("a.mp4");
        let t0 = Instant::now();
        let settle = Duration::from_secs(10);
        assert!(!s.ready(f, 100, settle, t0), "first sight");
        assert!(!s.ready(f, 200, settle, t0 + Duration::from_secs(11)), "still growing");
        assert!(!s.ready(f, 200, settle, t0 + Duration::from_secs(15)));
        assert!(s.ready(f, 200, settle, t0 + Duration::from_secs(22)));
    }

    #[test]
    fn failed_file_waits_for_a_change() {
        let mut s = Settle::default();
        let f = Path::new("bad.mp4");
        let t0 = Instant::now();
        let z = Duration::ZERO;
        assert!(s.ready(f, 5, z, t0), "no settling time");
        s.failed(f);
        assert!(!s.ready(f, 5, z, t0), "not retried while unchanged");
        assert!(s.ready(f, 6, z, t0), "changed: taken again");
    }
}
