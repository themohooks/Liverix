//! Configuration backups: a zip of the project's settings, schedules,
//! rules, graphics, playlists and libraries (media files excluded).
//! Used by `liverix backup` / `restore`, the admin API and the automatic
//! backups ([`spawn`], `[backup]` in `liverix.toml`).

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime};

use serde::Serialize;
use zip::write::SimpleFileOptions;

use lvx_core::config::BackupConfig;
use lvx_core::project::{APP_FILE, CHANNELS_DIR, files};

use crate::error::{EngineError, Result};

/// Prefix of automatic backups: only these are rotated (`keep`).
pub const AUTO_PREFIX: &str = "auto-";

/// Files included in backups, relative to the project root.
pub fn config_files(root: &Path) -> Vec<PathBuf> {
    let mut out = vec![PathBuf::from(APP_FILE)];
    let ch_root = root.join(CHANNELS_DIR);
    let Ok(rd) = std::fs::read_dir(&ch_root) else { return out };
    let mut dirs: Vec<_> = rd.flatten().filter(|e| e.path().is_dir()).collect();
    dirs.sort_by_key(|e| e.file_name());
    for e in dirs {
        let rel = PathBuf::from(CHANNELS_DIR).join(e.file_name());
        for f in [
            "channel.toml",
            "library.json",
            "schedule.toml",
            "rules.toml",
            "graphics.toml",
            "automation.json",
            "videos.json",
            "state/state.json",
        ] {
            if files::exists(&root.join(&rel).join(f)) {
                out.push(rel.join(f));
            }
        }
        if let Ok(pl) = std::fs::read_dir(e.path().join("playlists")) {
            let mut names: Vec<_> =
                pl.flatten().filter(|p| p.path().extension().is_some_and(|x| x == "json")).map(|p| p.file_name()).collect();
            names.sort();
            out.extend(names.into_iter().map(|n| rel.join("playlists").join(n)));
        }
    }
    out
}

/// Write a backup of the project at `root` to `out`; returns the number
/// of files. Written to a temporary name first: a half-written archive
/// never looks like a backup.
pub fn write(root: &Path, out: &Path) -> Result<usize> {
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = out.with_extension("zip.part");
    let files = config_files(root);
    let result = (|| -> std::result::Result<(), Box<dyn std::error::Error>> {
        let mut zip = zip::ZipWriter::new(File::create(&tmp)?);
        let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for rel in &files {
            zip.start_file(rel.to_string_lossy().replace('\\', "/"), opts)?;
            zip.write_all(&files::read_project_file(&root.join(rel))?)?;
        }
        zip.finish()?;
        Ok(())
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(EngineError::InvalidConfig(format!("backup {}: {e}", out.display())));
    }
    std::fs::rename(&tmp, out)?;
    Ok(files.len())
}

/// Unpack a backup into `root`. Without `force`, an existing file stops
/// the restore before anything is written.
pub fn restore(root: &Path, file: &Path, force: bool) -> Result<usize> {
    let bad = |e: zip::result::ZipError| EngineError::InvalidConfig(format!("{}: {e}", file.display()));
    let mut zip = zip::ZipArchive::new(File::open(file)?).map_err(bad)?;
    if !force {
        for i in 0..zip.len() {
            let f = zip.by_index(i).map_err(bad)?;
            if let Some(rel) = f.enclosed_name() {
                let target = root.join(rel);
                if target.exists() || files::exists(&target) {
                    return Err(EngineError::InvalidConfig(format!("{} exists (use --force to overwrite)", target.display())));
                }
            }
        }
    }
    let mut written = 0;
    for i in 0..zip.len() {
        let mut f = zip.by_index(i).map_err(bad)?;
        let Some(rel) = f.enclosed_name() else { continue };
        let target = root.join(rel);
        let mut buf = Vec::new();
        f.read_to_end(&mut buf)?;
        files::replace_project_file(&target, Some(&buf))?;
        written += 1;
    }
    Ok(written)
}

/// A backup file in the backup folder.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BackupFile {
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
    /// Local time, `YYYY-MM-DD HH:MM:SS`.
    pub created: String,
    /// Made by the timer (rotated by `keep`).
    pub auto: bool,
    #[serde(skip)]
    modified: SystemTime,
}

/// Backup folder (`dir` relative to the project root).
pub fn dir(root: &Path, cfg: &BackupConfig) -> PathBuf {
    let d = Path::new(&cfg.dir);
    if d.is_absolute() { d.to_path_buf() } else { root.join(d) }
}

/// Backups in the folder, newest first.
pub fn list(dir: &Path) -> Vec<BackupFile> {
    let Ok(rd) = std::fs::read_dir(dir) else { return vec![] };
    let mut out: Vec<BackupFile> = rd
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "zip"))
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            let modified = meta.modified().ok()?;
            let name = e.file_name().to_string_lossy().into_owned();
            Some(BackupFile {
                auto: name.starts_with(AUTO_PREFIX),
                created: chrono::DateTime::<chrono::Local>::from(modified).format("%Y-%m-%d %H:%M:%S").to_string(),
                path: e.path(),
                size: meta.len(),
                modified,
                name,
            })
        })
        .collect();
    out.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| b.name.cmp(&a.name)));
    out
}

/// Make a backup now in the backup folder. `auto`: name it as an
/// automatic one and rotate the automatic ones afterwards.
pub fn run(root: &Path, cfg: &BackupConfig, auto: bool) -> Result<BackupFile> {
    let dir = dir(root, cfg);
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let name = if auto { format!("{AUTO_PREFIX}{stamp}.zip") } else { format!("backup-{stamp}.zip") };
    let path = dir.join(&name);
    write(root, &path)?;
    if auto {
        prune(&dir, cfg.keep);
    }
    list(&dir).into_iter().find(|b| b.name == name).ok_or_else(|| EngineError::InvalidConfig(format!("{} disappeared", path.display())))
}

/// Keep the newest `keep` automatic backups (manual ones are never removed).
pub fn prune(dir: &Path, keep: u32) {
    for old in list(dir).into_iter().filter(|b| b.auto).skip(keep.max(1) as usize) {
        if let Err(e) = std::fs::remove_file(&old.path) {
            tracing::warn!("backup {}: could not remove: {e}", old.path.display());
        }
    }
}

/// Is an automatic backup due? `last`: when the newest automatic backup was made.
pub fn due(cfg: &BackupConfig, last: Option<SystemTime>, now: SystemTime) -> bool {
    cfg.enabled
        && match last {
            None => true,
            Some(t) => now.duration_since(t).unwrap_or_default() >= Duration::from_secs(u64::from(cfg.interval_hours.max(1)) * 3600),
        }
}

/// Settings that the admin API can change while running.
pub type Shared = Arc<RwLock<BackupConfig>>;

/// Automatic backups: checks once a minute (and right after start) whether
/// the newest automatic backup is older than the interval. Must be called
/// inside a tokio runtime.
pub fn spawn(root: PathBuf, cfg: Shared) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        loop {
            tick.tick().await;
            let c = cfg.read().unwrap_or_else(|e| e.into_inner()).clone();
            let dir = dir(&root, &c);
            let last = list(&dir).into_iter().find(|b| b.auto).map(|b| b.modified);
            if !due(&c, last, SystemTime::now()) {
                continue;
            }
            let root = root.clone();
            match tokio::task::spawn_blocking(move || run(&root, &c, true)).await {
                Ok(Ok(b)) => tracing::info!("automatic backup {} ({} bytes)", b.path.display(), b.size),
                Ok(Err(e)) => tracing::warn!("automatic backup failed: {e}"),
                Err(e) => tracing::warn!("automatic backup failed: {e}"),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_and_restore_roundtrip() {
        let src = tempfile::tempdir().unwrap();
        lvx_core::project::Project::init(src.path(), "main").unwrap();
        let zipf = src.path().join("b.zip");
        assert!(write(src.path(), &zipf).unwrap() >= 2);
        assert!(!src.path().join("b.zip.part").exists());
        let dst = tempfile::tempdir().unwrap();
        assert!(restore(dst.path(), &zipf, false).unwrap() >= 2);
        assert!(lvx_core::project::Project::load(dst.path()).is_ok());
        // existing files: nothing is written without force
        assert!(restore(dst.path(), &zipf, false).is_err());
        assert!(restore(dst.path(), &zipf, true).is_ok());
    }

    #[test]
    fn automatic_backups_rotate_and_keep_manual_ones() {
        let root = tempfile::tempdir().unwrap();
        lvx_core::project::Project::init(root.path(), "main").unwrap();
        let cfg = BackupConfig { enabled: true, interval_hours: 24, keep: 2, dir: "backups".into() };
        let d = dir(root.path(), &cfg);
        std::fs::create_dir_all(&d).unwrap();
        // older automatic backups and one manual
        for n in ["auto-20200101-000000.zip", "auto-20200102-000000.zip", "auto-20200103-000000.zip", "backup-20200101-000000.zip"] {
            write(root.path(), &d.join(n)).unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
        let made = run(root.path(), &cfg, true).unwrap();
        assert!(made.auto && made.name.starts_with(AUTO_PREFIX));
        let names: Vec<String> = list(&d).into_iter().map(|b| b.name).collect();
        assert_eq!(names.iter().filter(|n| n.starts_with(AUTO_PREFIX)).count(), 2, "{names:?}");
        assert!(names.contains(&made.name));
        assert!(names.contains(&"auto-20200103-000000.zip".to_string()));
        assert!(names.contains(&"backup-20200101-000000.zip".to_string()));
    }

    #[test]
    fn due_after_the_interval_only_when_enabled() {
        let now = SystemTime::now();
        let mut cfg = BackupConfig { enabled: true, interval_hours: 6, keep: 7, dir: "backups".into() };
        assert!(due(&cfg, None, now));
        assert!(!due(&cfg, Some(now - Duration::from_secs(5 * 3600)), now));
        assert!(due(&cfg, Some(now - Duration::from_secs(6 * 3600)), now));
        cfg.enabled = false;
        assert!(!due(&cfg, None, now));
    }
}
