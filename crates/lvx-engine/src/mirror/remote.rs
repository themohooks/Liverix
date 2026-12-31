//! «This channel airs from a server»: kept with the channel on the computer
//! it came from. While it is there the channel does not start here, or two
//! machines would send to the same stream key.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use lvx_core::WallTime;
use lvx_core::project::files;

use crate::error::Result;

const FILE: &str = "remote.json";
/// Kept apart: it is large, and the channel list reads the other one often.
const BASE_FILE: &str = "remote-base.json";

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Remote {
    /// Address of the server and its name in the application.
    pub url: String,
    #[serde(default)]
    pub label: String,
    /// Id of the channel there.
    pub channel: String,
    /// The server has the air (false: the move is not finished or was given up).
    #[serde(default)]
    pub on_air: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synced_at: Option<WallTime>,
    /// What both sides agreed on last (kept for the application; only
    /// [`load_full`] fills it in).
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub base: Value,
}

fn path(state_dir: &Path) -> PathBuf {
    state_dir.join(FILE)
}

pub fn load(state_dir: &Path) -> Option<Remote> {
    let p = path(state_dir);
    if !p.exists() {
        return None;
    }
    match files::read_json(&p) {
        Ok(r) => Some(r),
        Err(e) => {
            // better not on air than on air twice
            tracing::warn!("{}: {e}", p.display());
            Some(Remote { on_air: true, ..Default::default() })
        }
    }
}

/// With [`Remote::base`].
pub fn load_full(state_dir: &Path) -> Option<Remote> {
    let mut r = load(state_dir)?;
    r.base = files::read_json_or_default(&state_dir.join(BASE_FILE)).unwrap_or_default();
    Some(r)
}

pub fn save(state_dir: &Path, remote: Option<&Remote>) -> Result<()> {
    match remote {
        Some(r) => {
            files::write_json(&state_dir.join(BASE_FILE), &r.base)?;
            files::write_json(&path(state_dir), &Remote { base: Value::Null, ..r.clone() })?;
        }
        None => {
            for f in [path(state_dir), state_dir.join(BASE_FILE)] {
                if f.exists() {
                    std::fs::remove_file(f)?;
                }
            }
        }
    }
    Ok(())
}

/// Why the channel must not start here.
pub fn blocks_start(state_dir: &Path) -> Option<String> {
    let r = load(state_dir).filter(|r| r.on_air)?;
    let name = if r.label.is_empty() { &r.url } else { &r.label };
    Some(format!("канал вещает с сервера «{name}»: сначала верните эфир на этот компьютер"))
}
