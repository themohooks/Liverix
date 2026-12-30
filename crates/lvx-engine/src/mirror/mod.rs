//! Mirror of a channel: its content in a form another Liverix can take over,
//! so a channel moves from a computer to a server and changes made on either
//! side reach the other one.
//!
//! * [`sections`] — the documents, cut into sections that are compared and
//!   merged on their own (one library item, one playlist, the rules…)
//! * [`paths`] — file paths that mean the same on both machines
//! * [`content`] — which files the channel needs, receiving one
//! * [`air`] — handing the broadcast over (runtime state, as-run log)
//! * [`remote`] — «this channel airs from a server» on the computer's side
//!
//! The two sides never talk to each other: the application asks both and
//! carries the differences (see `lvx-gui`, `net/mirror`).

pub mod air;
pub mod content;
pub mod paths;
pub mod remote;
pub mod sections;

use std::collections::BTreeMap;

use serde::Serialize;

use lvx_core::project::ChannelData;

pub use content::FileEntry;
pub use sections::{Applied, Change};

use crate::channel::ChannelHandle;
use crate::error::Result;

/// What a channel consists of: enough to see what differs from the other side.
#[derive(Debug, Clone, Serialize)]
pub struct Manifest {
    /// Both sides must run the same version: an older one would drop
    /// settings it does not know.
    pub version: &'static str,
    /// Section → hash of its content.
    pub sections: BTreeMap<String, String>,
    pub files: Vec<FileEntry>,
    /// Local time of this machine (the schedule goes by it).
    pub now: lvx_core::WallTime,
    /// Free space where the channel is stored, bytes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free: Option<u64>,
}

fn snapshot(h: &ChannelHandle) -> ChannelData {
    h.read(|d| d.clone())
}

/// Reads the disk: call from a blocking task.
pub fn manifest(h: &ChannelHandle) -> Result<Manifest> {
    let data = snapshot(h);
    let _guard = paths::lock();
    let mut map = paths::PathMap::load(&h.shared.root, &data)?;
    let docs = sections::export(&data, &mut map)?;
    map.save()?;
    Ok(Manifest {
        version: env!("CARGO_PKG_VERSION"),
        sections: docs.iter().map(|(k, v)| (k.clone(), sections::hash(k, v))).collect(),
        files: content::list(&data, &map),
        now: chrono::Local::now().naive_local(),
        free: crate::system::free_space(&data.dir),
    })
}

/// The files behind portable paths, whether or not a document names them.
pub fn files(h: &ChannelHandle, names: Vec<String>) -> Result<Vec<FileEntry>> {
    names.iter().try_for_each(|n| paths::check(n))?;
    let data = snapshot(h);
    let _guard = paths::lock();
    let map = paths::PathMap::load(&h.shared.root, &data)?;
    Ok(names.into_iter().map(|n| content::entry(&map, n)).collect())
}

/// Sections as they are now.
#[derive(Debug, Default, Serialize)]
pub struct Documents {
    pub sections: BTreeMap<String, serde_json::Value>,
    pub hashes: BTreeMap<String, String>,
}

/// The content of the wanted sections (those that exist).
pub fn read(h: &ChannelHandle, keys: &[String]) -> Result<Documents> {
    let data = snapshot(h);
    let _guard = paths::lock();
    let mut map = paths::PathMap::load(&h.shared.root, &data)?;
    let mut docs = sections::export(&data, &mut map)?;
    map.save()?;
    let sections: BTreeMap<_, _> = keys.iter().filter_map(|k| docs.remove_entry(k)).collect();
    Ok(Documents { hashes: sections.iter().map(|(k, v)| (k.clone(), sections::hash(k, v))).collect(), sections })
}
