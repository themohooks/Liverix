//! Service files on disk: how much space they take and how long they are
//! kept (`[retention]` in `liverix.toml`). As-run logs, program logs and
//! cached thumbnails grow without end on a 24/7 server; [`sweep`] removes
//! what is older than the retention, [`clear_cache`] empties the cache.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime};

use chrono::NaiveDate;
use serde::Serialize;

use lvx_core::config::RetentionConfig;

/// Cache folder of the project (thumbnails, made again when needed).
pub const CACHE_DIR: &str = "cache";

/// Size of one kind of files.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Usage {
    pub files: u64,
    pub bytes: u64,
}

impl Usage {
    fn add(&mut self, bytes: u64) {
        self.files += 1;
        self.bytes += bytes;
    }
}

/// Where the service files are.
#[derive(Debug, Clone)]
pub struct Places {
    /// `asrun/` of every channel.
    pub asrun: Vec<PathBuf>,
    pub logs: PathBuf,
    pub cache: PathBuf,
    pub backups: PathBuf,
}

/// Space taken by each kind of files.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Storage {
    pub asrun: Usage,
    pub logs: Usage,
    pub cache: Usage,
    pub backups: Usage,
}

/// Count the files under every place.
pub fn usage(p: &Places) -> Storage {
    let mut s = Storage::default();
    for d in &p.asrun {
        walk(d, &mut |_, m| s.asrun.add(m.len()));
    }
    walk(&p.logs, &mut |_, m| s.logs.add(m.len()));
    walk(&p.cache, &mut |_, m| s.cache.add(m.len()));
    walk(&p.backups, &mut |_, m| s.backups.add(m.len()));
    s
}

/// What was removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Removed {
    pub files: u64,
    pub bytes: u64,
}

impl Removed {
    fn remove(&mut self, path: &Path, bytes: u64) {
        match std::fs::remove_file(path) {
            Ok(()) => {
                self.files += 1;
                self.bytes += bytes;
            }
            Err(e) => tracing::debug!("{}: could not remove: {e}", path.display()),
        }
    }
}

/// Remove files older than the retention. As-run days are judged by the
/// date in the file name (`ГГГГ-ММ-ДД.jsonl`), the rest by modification
/// time. Today's files are never touched.
pub fn sweep(p: &Places, cfg: &RetentionConfig, now: SystemTime) -> Removed {
    let mut out = Removed::default();
    if cfg.asrun_days > 0 {
        let today = chrono::DateTime::<chrono::Local>::from(now).date_naive();
        let first_kept = today - chrono::Duration::days(i64::from(cfg.asrun_days));
        for d in &p.asrun {
            let Ok(rd) = std::fs::read_dir(d) else { continue };
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                let Some(day) = name.strip_suffix(".jsonl").and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()) else { continue };
                if day < first_kept {
                    out.remove(&e.path(), e.metadata().map(|m| m.len()).unwrap_or(0));
                }
            }
        }
    }
    let older = |days: u32| (days > 0).then(|| now.checked_sub(Duration::from_secs(u64::from(days) * 86_400))).flatten();
    if let Some(limit) = older(cfg.log_days) {
        walk(&p.logs, &mut |path, m| {
            if m.modified().is_ok_and(|t| t < limit) {
                out.remove(path, m.len());
            }
        });
    }
    if let Some(limit) = older(cfg.cache_days) {
        walk(&p.cache, &mut |path, m| {
            if m.modified().is_ok_and(|t| t < limit) {
                out.remove(path, m.len());
            }
        });
        // a folder just made is waiting for its first file
        remove_empty_dirs(&p.cache, now.checked_sub(FRESH_DIR));
    }
    out
}

/// Remove everything in the cache (thumbnails are made again when needed).
pub fn clear_cache(cache: &Path) -> Removed {
    let mut out = Removed::default();
    walk(cache, &mut |path, m| out.remove(path, m.len()));
    remove_empty_dirs(cache, None);
    out
}

/// Every file under `dir` (recursively).
fn walk(dir: &Path, f: &mut dyn FnMut(&Path, &std::fs::Metadata)) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let Ok(m) = e.metadata() else { continue };
        if m.is_dir() {
            walk(&e.path(), f);
        } else if m.is_file() {
            f(&e.path(), &m);
        }
    }
}

/// Empty folders changed later than this are left alone by the sweep.
const FRESH_DIR: Duration = Duration::from_secs(600);

/// Empty folders below `dir` (the folder itself stays), those last changed
/// before `limit` when given.
fn remove_empty_dirs(dir: &Path, limit: Option<SystemTime>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            let old = limit.is_none_or(|l| e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t < l));
            remove_empty_dirs(&e.path(), limit);
            if old {
                let _ = std::fs::remove_dir(e.path());
            }
        }
    }
}

/// Settings that the admin API can change while running.
pub type Shared = Arc<RwLock<RetentionConfig>>;

/// Clean up once an hour (and right after start). `places` is asked each
/// time: channels come and go. Must be called inside a tokio runtime.
pub fn spawn(cfg: Shared, places: impl Fn() -> Places + Send + 'static) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(3600));
        loop {
            tick.tick().await;
            let c = cfg.read().unwrap_or_else(|e| e.into_inner()).clone();
            let p = places();
            match tokio::task::spawn_blocking(move || sweep(&p, &c, SystemTime::now())).await {
                Ok(r) if r.files > 0 => tracing::info!("retention: removed {} old files ({} bytes)", r.files, r.bytes),
                Ok(_) => {}
                Err(e) => tracing::warn!("retention: {e}"),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn age(path: &Path, days: u64) {
        let f = std::fs::File::options().write(true).open(path).unwrap();
        f.set_modified(SystemTime::now() - Duration::from_secs(days * 86_400)).unwrap();
    }

    fn places(root: &Path) -> Places {
        Places { asrun: vec![root.join("ch/asrun")], logs: root.join("logs"), cache: root.join("cache"), backups: root.join("backups") }
    }

    fn put(path: PathBuf, days: u64) -> PathBuf {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"12345").unwrap();
        age(&path, days);
        path
    }

    #[test]
    fn old_files_go_recent_and_foreign_ones_stay() {
        let t = tempfile::tempdir().unwrap();
        let p = places(t.path());
        let today = chrono::Local::now().date_naive();
        let day = |n: i64| format!("{}.jsonl", today - chrono::Duration::days(n));
        let old_asrun = put(p.asrun[0].join(day(40)), 0);
        let new_asrun = put(p.asrun[0].join(day(10)), 0);
        let other = put(p.asrun[0].join("notes.txt"), 400);
        let old_log = put(p.logs.join("liverix.log.2020-01-01"), 100);
        let new_log = put(p.logs.join("liverix.log"), 0);
        let old_thumb = put(p.cache.join("thumbs/main/a-1-160.jpg"), 40);
        let new_thumb = put(p.cache.join("thumbs/main/b-1-160.jpg"), 1);
        let backup = put(p.backups.join("auto-1.zip"), 400);

        let before = usage(&p);
        assert_eq!(before.asrun.files, 3);
        assert_eq!(before.cache, Usage { files: 2, bytes: 10 });
        let cfg = RetentionConfig { asrun_days: 30, log_days: 90, cache_days: 30 };
        let r = sweep(&p, &cfg, SystemTime::now());
        assert_eq!(r, Removed { files: 3, bytes: 15 });
        for gone in [&old_asrun, &old_log, &old_thumb] {
            assert!(!gone.exists(), "{}", gone.display());
        }
        for kept in [&new_asrun, &other, &new_log, &new_thumb, &backup] {
            assert!(kept.exists(), "{}", kept.display());
        }
    }

    #[test]
    fn a_folder_just_made_stays_until_it_is_old() {
        let t = tempfile::tempdir().unwrap();
        let p = places(t.path());
        let dir = p.cache.join("thumbs/main");
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = RetentionConfig { cache_days: 1, ..Default::default() };
        sweep(&p, &cfg, SystemTime::now());
        assert!(dir.exists());
        sweep(&p, &cfg, SystemTime::now() + Duration::from_secs(3600));
        assert!(!dir.exists());
    }

    #[test]
    fn zero_keeps_forever() {
        let t = tempfile::tempdir().unwrap();
        let p = places(t.path());
        let f = put(p.logs.join("liverix.log.2000-01-01"), 3000);
        let a = put(p.asrun[0].join("2000-01-01.jsonl"), 0);
        let r = sweep(&p, &RetentionConfig { asrun_days: 0, log_days: 0, cache_days: 0 }, SystemTime::now());
        assert_eq!(r.files, 0);
        assert!(f.exists() && a.exists());
    }

    #[test]
    fn clearing_the_cache_empties_it() {
        let t = tempfile::tempdir().unwrap();
        let p = places(t.path());
        put(p.cache.join("thumbs/main/a.jpg"), 0);
        put(p.cache.join("thumbs/news/b.jpg"), 0);
        assert_eq!(clear_cache(&p.cache), Removed { files: 2, bytes: 10 });
        assert!(p.cache.exists());
        assert_eq!(std::fs::read_dir(&p.cache).unwrap().count(), 0);
        assert_eq!(usage(&p).cache, Usage::default());
    }
}
