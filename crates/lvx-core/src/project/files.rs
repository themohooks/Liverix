//! Reading / writing TOML and JSON files with consistent errors and
//! atomic replacement (write to temp file, then rename).

use serde::Serialize;
use serde::de::DeserializeOwned;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::Path;

use super::protection;
use crate::error::{CoreError, Result};

pub fn read_toml<T: DeserializeOwned>(path: &Path) -> Result<T> {
    read(path, |data| parse_toml(path, data))
}

pub fn read_toml_or_default<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    default_if_missing(read_toml(path), path)
}

pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    read(path, |data| parse_json(path, data))
}

pub fn read_json_or_default<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    default_if_missing(read_json(path), path)
}

pub fn write_toml<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let text =
        toml::to_string_pretty(value).map_err(|e| CoreError::Serialize { what: path.display().to_string(), message: e.to_string() })?;
    replace_project_file(path, Some(text.as_bytes()))
}

pub fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|e| CoreError::Serialize { what: path.display().to_string(), message: e.to_string() })?;
    replace_project_file(path, Some(text.as_bytes()))
}

fn default_if_missing<T: Default>(value: Result<T>, file: &Path) -> Result<T> {
    match value {
        Err(CoreError::Io { path, source }) if path == file && source.kind() == ErrorKind::NotFound => Ok(T::default()),
        other => other,
    }
}

fn read<T>(path: &Path, parse: impl FnOnce(&[u8]) -> Result<T>) -> Result<T> {
    match protection::backup(path)? {
        Some(copy) => protection::read(path, &copy, parse),
        None => parse(&fs::read(path).map_err(|e| CoreError::io(path, e))?),
    }
}

fn text<'a>(path: &Path, data: &'a [u8]) -> Result<&'a str> {
    std::str::from_utf8(data).map_err(|e| CoreError::Parse { path: path.into(), message: e.to_string() })
}

fn parse_toml<T: DeserializeOwned>(path: &Path, data: &[u8]) -> Result<T> {
    toml::from_str(text(path, data)?).map_err(|e| CoreError::Parse { path: path.into(), message: e.to_string() })
}

fn parse_json<T: DeserializeOwned>(path: &Path, data: &[u8]) -> Result<T> {
    serde_json::from_slice(data).map_err(|e| CoreError::Parse { path: path.into(), message: e.to_string() })
}

fn validate_settings(path: &Path, data: &[u8]) -> Result<()> {
    match path.file_name().and_then(|s| s.to_str()) {
        Some(super::APP_FILE) => parse_toml::<crate::config::AppConfig>(path, data).map(drop),
        Some("channel.toml") => parse_toml::<crate::config::ChannelConfig>(path, data).map(drop),
        Some("schedule.toml") => parse_toml::<crate::schedule::ScheduleSet>(path, data).map(drop),
        Some("rules.toml") => parse_toml::<crate::rules::RuleSet>(path, data).map(drop),
        Some("graphics.toml") => parse_toml::<crate::graphics::GraphicsConfig>(path, data).map(drop),
        Some("automation.json") => parse_json::<crate::automation::Automation>(path, data).map(drop),
        Some("videos.json") => parse_json::<Vec<crate::video::VideoProject>>(path, data).map(drop),
        Some(super::LOCATION_FILE) if !Path::new(text(path, data)?.trim()).is_absolute() => {
            Err(CoreError::Invalid(format!("{} must specify an absolute channel directory", path.display())))
        }
        _ => Ok(()),
    }
}

/// Check for a settings file, including a protected copy of a missing project file.
pub fn exists(path: &Path) -> bool {
    protection::exists(path)
}

/// Read effective file contents for a project backup or journal snapshot.
pub fn read_project_file(path: &Path) -> Result<Vec<u8>> {
    read(path, |data| {
        validate_settings(path, data)?;
        Ok(data.to_vec())
    })
}

/// Apply an intentional file replacement or deletion from a backup or journal.
pub fn replace_project_file(path: &Path, data: Option<&[u8]>) -> Result<()> {
    if let Some(data) = data {
        validate_settings(path, data)?;
    }
    save(path, data)
}

fn save(path: &Path, data: Option<&[u8]>) -> Result<()> {
    if data.is_some()
        && let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty())
    {
        fs::create_dir_all(parent).map_err(|e| CoreError::io(parent, e))?;
    }
    match (protection::backup(path)?, data) {
        (Some(copy), data) => protection::save(path, &copy, data),
        (None, Some(data)) => write_atomic(path, data),
        (None, None) => protection::remove(path),
    }
}

/// Write via a temporary file and rename, so a crash never leaves a
/// half-written configuration.
pub fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    fs::create_dir_all(dir).map_err(|e| CoreError::io(dir, e))?;
    let mut tmp = tempfile::Builder::new().prefix(".liverix-").tempfile_in(dir).map_err(|e| CoreError::io(dir, e))?;
    tmp.write_all(data).and_then(|()| tmp.as_file().sync_all()).map_err(|e| CoreError::io(tmp.path(), e))?;
    tmp.persist(path).map_err(|e| CoreError::io(path, e.error))?;
    Ok(())
}
