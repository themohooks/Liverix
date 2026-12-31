//! The Windows profile holds the source of truth for managed settings.
//! The portable files in the project are repaired when Liverix reads them.

use std::collections::BTreeMap;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use flate2::{Compression, bufread::GzDecoder, write::GzEncoder};

use super::files::write_atomic;
use crate::error::{CoreError, Result};

/// A null entry records an intentionally absent file.
type Settings = BTreeMap<String, Option<String>>;
const HEADER: &[u8] = b"LVXBACKUP\0\x01";

struct CachedArchive {
    file: Vec<u8>,
    settings: Arc<Settings>,
}

// Compare the complete ciphertext so updates by another Liverix process
// and changes to the archive on disk always invalidate the cache.
static CACHE: Mutex<Option<CachedArchive>> = Mutex::new(None);

pub(super) struct Backup {
    archive: PathBuf,
    key: String,
}

fn managed_name(path: &Path) -> Option<&str> {
    let name = path.file_name()?.to_str()?;
    matches!(
        name,
        super::APP_FILE
            | "channel.toml"
            | "schedule.toml"
            | "rules.toml"
            | "graphics.toml"
            | "automation.json"
            | "videos.json"
            | super::LOCATION_FILE
    )
    .then_some(name)
}

pub(super) fn backup(path: &Path) -> Result<Option<Backup>> {
    let Some(name) = managed_name(path) else { return Ok(None) };
    profile_copy(path, name)
}

#[cfg(not(windows))]
fn profile_copy(_path: &Path, _name: &str) -> Result<Option<Backup>> {
    Ok(None)
}

#[cfg(windows)]
fn profile_copy(path: &Path, name: &str) -> Result<Option<Backup>> {
    use std::fmt::Write as _;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx};

    let Some(base) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).filter(|p| p.is_absolute()) else { return Ok(None) };
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    // Archive staging and export scratch directories have no live settings.
    if dir.file_name().and_then(|s| s.to_str()).is_some_and(|s| s.starts_with(".import-") || s.starts_with(".export-")) {
        return Ok(None);
    }
    let handle = match fs::OpenOptions::new().read(true).access_mode(0).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(dir) {
        Ok(handle) => handle,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(CoreError::io(dir, e)),
    };
    let mut info = FILE_ID_INFO::default();
    // SAFETY: a live directory handle and an initialized output buffer of the size required for FileIdInfo.
    if unsafe {
        GetFileInformationByHandleEx(
            handle.as_raw_handle(),
            FileIdInfo,
            (&mut info as *mut FILE_ID_INFO).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    } == 0
    {
        return Err(CoreError::io(dir, std::io::Error::last_os_error()));
    }
    // The directory ID survives rename. Its creation time distinguishes reused IDs.
    let created = handle.metadata().map_err(|e| CoreError::io(dir, e))?.creation_time();
    let mut key = format!("{:016x}-{created:016x}-", info.VolumeSerialNumber);
    for byte in info.FileId.Identifier {
        let _ = write!(key, "{byte:02x}");
    }
    Ok(Some(Backup { archive: base.join("Liverix").join("config-backups.lvxbackup"), key: format!("{key}/{name}") }))
}

fn lock(archive: &Path) -> Result<fs::File> {
    let path = archive.with_file_name("config-backups.lock");
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| CoreError::io(dir, e))?;
    }
    let file =
        fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path).map_err(|e| CoreError::io(&path, e))?;
    file.lock().map_err(|e| CoreError::io(&path, e))?;
    Ok(file)
}

pub(super) fn exists(path: &Path) -> bool {
    if let Ok(Some(backup)) = backup(path)
        && let Ok(settings) = load_archive(&backup.archive)
        && let Some(data) = settings.get(&backup.key)
    {
        return data.is_some();
    }
    path.is_file()
}

pub(super) fn read<T>(path: &Path, backup: &Backup, parse: impl FnOnce(&[u8]) -> Result<T>) -> Result<T> {
    let _lock = lock(&backup.archive)?;
    let mut settings = load_archive(&backup.archive)?;
    if let Some(saved) = settings.get(&backup.key) {
        let Some(saved) = saved else {
            sync_mirror(path, None);
            return Err(CoreError::io(path, std::io::Error::from(ErrorKind::NotFound)));
        };
        let value = parse(saved.as_bytes())?;
        if sync_mirror(path, Some(saved.as_bytes())) {
            tracing::warn!(path = %path.display(), backup = %backup.archive.display(), "project settings restored from profile");
        }
        return Ok(value);
    }
    let Some(data) = read_optional(path)? else {
        // Record absence only for optional settings. A new project or channel
        // can still be created or copied into a directory with no main config.
        if !matches!(managed_name(path), Some(super::APP_FILE | "channel.toml")) {
            Arc::make_mut(&mut settings).insert(backup.key.clone(), None);
            store_archive(&backup.archive, settings)?;
        }
        return Err(CoreError::io(path, std::io::Error::from(ErrorKind::NotFound)));
    };
    let data = String::from_utf8(data).map_err(|e| CoreError::Parse { path: path.into(), message: e.to_string() })?;
    let value = parse(data.as_bytes())?;
    Arc::make_mut(&mut settings).insert(backup.key.clone(), Some(data));
    store_archive(&backup.archive, settings)?;
    Ok(value)
}

pub(super) fn save(path: &Path, backup: &Backup, data: Option<&[u8]>) -> Result<()> {
    let _lock = lock(&backup.archive)?;
    let mut settings = load_archive(&backup.archive)?;
    let text = data.map(std::str::from_utf8).transpose().map_err(|e| CoreError::Parse { path: path.into(), message: e.to_string() })?;
    if settings.get(&backup.key).map(Option::as_deref) != Some(text) {
        Arc::make_mut(&mut settings).insert(backup.key.clone(), text.map(str::to_owned));
        store_archive(&backup.archive, settings)?;
    }
    sync_mirror(path, data);
    Ok(())
}

fn load_archive(path: &Path) -> Result<Arc<Settings>> {
    let Some(file) = read_optional(path)? else { return Ok(Arc::default()) };
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(cached) = cache.as_ref()
        && cached.file == file
    {
        return Ok(Arc::clone(&cached.settings));
    }
    let encrypted =
        file.strip_prefix(HEADER).ok_or_else(|| CoreError::Parse { path: path.into(), message: "unsupported .lvxbackup header".into() })?;
    let compressed = crypt(encrypted, Crypt::Decrypt).map_err(|e| CoreError::io(path, e))?;
    let mut json = Vec::new();
    GzDecoder::new(compressed.as_slice()).read_to_end(&mut json).map_err(|e| CoreError::io(path, e))?;
    let settings = Arc::new(serde_json::from_slice(&json).map_err(|e| CoreError::Parse { path: path.into(), message: e.to_string() })?);
    *cache = Some(CachedArchive { file, settings: Arc::clone(&settings) });
    Ok(settings)
}

fn store_archive(path: &Path, settings: Arc<Settings>) -> Result<()> {
    let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
    serde_json::to_writer(&mut gzip, settings.as_ref())
        .map_err(|e| CoreError::Serialize { what: path.display().to_string(), message: e.to_string() })?;
    let compressed = gzip.finish().map_err(|e| CoreError::io(path, e))?;
    let encrypted = crypt(&compressed, Crypt::Encrypt).map_err(|e| CoreError::io(path, e))?;
    let mut file = HEADER.to_vec();
    file.extend(encrypted);
    write_atomic(path, &file)?;
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some(CachedArchive { file, settings });
    Ok(())
}

enum Crypt {
    Encrypt,
    Decrypt,
}

#[cfg(not(windows))]
fn crypt(_data: &[u8], _mode: Crypt) -> std::io::Result<Vec<u8>> {
    Err(std::io::Error::from(ErrorKind::Unsupported))
}

#[cfg(windows)]
fn crypt(data: &[u8], mode: Crypt) -> std::io::Result<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData};

    let size = u32::try_from(data.len()).map_err(|e| std::io::Error::new(ErrorKind::InvalidInput, e))?;
    let input = CRYPT_INTEGER_BLOB { cbData: size, pbData: data.as_ptr().cast_mut() };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: DPAPI reads the input slice, writes the output blob, and allocates its buffer.
    unsafe {
        let success = match mode {
            Crypt::Encrypt => CryptProtectData(&input, null(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut output),
            Crypt::Decrypt => CryptUnprotectData(&input, null_mut(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut output),
        };
        if success == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let bytes =
            if output.cbData == 0 { Vec::new() } else { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
        LocalFree(output.pbData.cast());
        Ok(bytes)
    }
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(data) => Ok(Some(data)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(CoreError::io(path, e)),
    }
}

pub(super) fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result.map_err(|e| CoreError::io(path, e)),
    }
}

fn sync_mirror(path: &Path, data: Option<&[u8]>) -> bool {
    // The profile save is already committed. A locked mirror can be repaired on the next read.
    let current = read_optional(path);
    if current.as_ref().is_ok_and(|bytes| bytes.as_deref() == data) {
        return false;
    }
    let result = match data {
        Some(data) => write_atomic(path, data),
        None => remove(path),
    };
    if let Err(e) = result {
        tracing::warn!("failed to update project settings mirror: {e}");
        return false;
    }
    true
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::project::{Project, files};

    #[test]
    fn project_load_repairs_deleted_and_edited_workspace_settings() {
        let dir = tempfile::tempdir().unwrap();
        let project = Project::init(dir.path(), "main").unwrap();
        let app = dir.path().join(super::super::APP_FILE);
        let channel = project.channels[0].dir.join("channel.toml");
        let schedule = channel.with_file_name("schedule.toml");
        let expected = fs::read(&channel).unwrap();
        let original_schedule = fs::read(&schedule).unwrap();
        let mut edited = project.channels[0].config.clone();
        edited.name = "External edit".into();
        fs::write(&channel, toml::to_string(&edited).unwrap()).unwrap();
        fs::write(&schedule, "garbled = [").unwrap();
        fs::remove_file(&app).unwrap();

        assert!(Project::exists(dir.path()));
        assert!(Project::init(dir.path(), "other").is_err());
        Project::load(dir.path()).unwrap();
        assert!(app.is_file());
        assert_eq!(fs::read(&channel).unwrap(), expected);
        assert_eq!(fs::read(&schedule).unwrap(), original_schedule);

        fs::remove_file(&channel).unwrap();
        assert_eq!(Project::load(dir.path()).unwrap().channels.len(), 1);
        assert_eq!(fs::read(&channel).unwrap(), expected);
    }

    #[test]
    fn archive_is_compact_encrypted_and_rejects_tampering() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("config-backups.lvxbackup");
        let secret = "output-secret-that-should-stay-private";
        let initial = Settings::from([("one".into(), Some(secret.repeat(4096))), ("two".into(), None)]);
        store_archive(&archive, Arc::new(initial.clone())).unwrap();
        let mut bytes = fs::read(&archive).unwrap();
        assert!(bytes.starts_with(HEADER));
        assert!(bytes.len() < 4096);
        assert!(!bytes.windows(secret.len()).any(|window| window == secret.as_bytes()));
        *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
        assert_eq!(*load_archive(&archive).unwrap(), initial);
        let middle = bytes.len() / 2;
        bytes[middle] ^= 0x80;
        fs::write(&archive, &bytes).unwrap();
        assert!(load_archive(&archive).is_err());
    }

    #[test]
    fn invalid_legacy_file_is_never_adopted() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join(super::super::APP_FILE);
        fs::write(&app, "broken = [").unwrap();
        assert!(files::read_toml::<AppConfig>(&app).is_err());
        fs::write(&app, "[log]\ndir = 'legacy-logs'").unwrap();
        assert_eq!(files::read_toml::<AppConfig>(&app).unwrap().log.dir, "legacy-logs");
        fs::write(&app, "broken = [").unwrap();
        assert_eq!(files::read_toml::<AppConfig>(&app).unwrap().log.dir, "legacy-logs");
    }
}
