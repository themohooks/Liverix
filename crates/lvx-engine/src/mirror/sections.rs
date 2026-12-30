//! A channel's documents as sections: the smallest pieces compared and
//! merged on their own. Settings of the machine itself stay out of them.

use std::collections::{BTreeMap, HashMap};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use lvx_core::graphics::{GUESTS_FILE, Guest};
use lvx_core::media::{Library, MediaItem, shared};
use lvx_core::playlist::Playlist;
use lvx_core::project::{ChannelData, files};
use lvx_core::validate::{Severity, validate_channel};
use lvx_core::video::VideoProject;

use super::paths::PathMap;
use crate::channel::ChannelHandle;
use crate::error::{EngineError, Result};

pub const CONFIG: &str = "config";
pub const LIBRARY: &str = "library";
pub const AVATAR: &str = "avatar";
const GUESTS: &str = "guests";
const ITEM: &str = "item/";
const PLAYLIST: &str = "playlist/";
const VIDEO: &str = "video/";

/// Channel settings that belong to the machine it runs on.
const MACHINE: &[&str] = &["id", "enabled", "autostart", "local_hls", "watch"];
/// The same inside a settings group: the encoder depends on the video
/// card, the recording folder on the disks.
const MACHINE_IN: &[(&str, &str)] = &[("record", "dir"), ("encoder", "video_codec"), ("encoder", "preset")];

fn to_value(v: &impl Serialize) -> Result<Value> {
    serde_json::to_value(v).map_err(|e| EngineError::Other(e.to_string()))
}

fn from_value<T: DeserializeOwned>(key: &str, v: Value) -> Result<T> {
    serde_json::from_value(v).map_err(|e| EngineError::InvalidConfig(format!("{key}: {e}")))
}

/// Read the channel's documents, with portable paths.
pub fn export(d: &ChannelData, map: &mut PathMap) -> Result<BTreeMap<String, Value>> {
    let mut out = BTreeMap::new();
    let mut config = to_value(&d.config)?;
    if let Some(o) = config.as_object_mut() {
        for k in MACHINE {
            o.remove(*k);
        }
        for (group, k) in MACHINE_IN {
            if let Some(g) = o.get_mut(*group).and_then(Value::as_object_mut) {
                g.remove(*k);
            }
        }
    }
    out.insert(CONFIG.to_string(), config);
    let own_folders: Vec<&String> = d.library.folders.iter().filter(|f| shared::shared_folder(f).is_none()).collect();
    out.insert(
        LIBRARY.to_string(),
        json!({
            "folders": own_folders,
            "folder_icons": d.library.folder_icons,
            "categories": d.library.categories,
            // only to put new entries in the same order
            "order": d.library.items.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            "videos": d.videos.iter().map(|v| v.id.as_str()).collect::<Vec<_>>(),
        }),
    );
    for m in &d.library.items {
        let mut v = to_value(m)?;
        // a clip of the project's shared library is an ordinary one elsewhere
        if let Some(inner) = shared::shared_folder(&m.folder) {
            v["folder"] = Value::String(inner);
        }
        if let Some(o) = v.as_object_mut() {
            o.remove("shared");
        }
        out.insert(format!("{ITEM}{}", m.id), v);
    }
    for p in &d.playlists {
        out.insert(format!("{PLAYLIST}{}", p.id), to_value(p)?);
    }
    for v in &d.videos {
        out.insert(format!("{VIDEO}{}", v.id), to_value(v)?);
    }
    out.insert("schedules".into(), to_value(&d.schedules)?);
    out.insert("rules".into(), to_value(&d.rules)?);
    out.insert("graphics".into(), to_value(&d.graphics)?);
    out.insert("automation".into(), to_value(&d.automation)?);
    let guests: Vec<Guest> = files::read_json_or_default(&d.dir.join(GUESTS_FILE))?;
    if !guests.is_empty() {
        out.insert(GUESTS.into(), to_value(&guests)?);
    }
    if let Ok(png) = std::fs::read(crate::channel::avatar::path(&d.dir)) {
        out.insert(AVATAR.into(), Value::String(png.iter().map(|b| format!("{b:02x}")).collect()));
    }
    for (k, v) in &mut out {
        if k != AVATAR {
            map.export(v);
        }
    }
    Ok(out)
}

/// Hash of a section's content. What every machine works out by itself (the
/// measured properties of a file) is not a change.
pub fn hash(key: &str, v: &Value) -> String {
    fn feed(h: &mut Sha256, v: &Value, skip: &[&str]) {
        match v {
            Value::Object(o) => {
                let mut keys: Vec<&String> = o.keys().filter(|k| !skip.contains(&k.as_str())).collect();
                keys.sort_unstable();
                h.update(b"{");
                for k in keys {
                    h.update(Value::String(k.clone()).to_string());
                    h.update(b":");
                    feed(h, &o[k], &[]);
                }
                h.update(b"}");
            }
            Value::Array(a) => {
                h.update(b"[");
                for v in a {
                    feed(h, v, &[]);
                    h.update(b",");
                }
                h.update(b"]");
            }
            v => h.update(v.to_string()),
        }
    }
    let skip: &[&str] = if key == LIBRARY {
        &["order", "videos"]
    } else if key.starts_with(ITEM) {
        &["probe"]
    } else {
        &[]
    };
    let mut h = Sha256::new();
    feed(&mut h, v, skip);
    h.finalize().iter().take(12).map(|b| format!("{b:02x}")).collect()
}

/// One section to write.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Change {
    pub key: String,
    /// Hash of the section being replaced; none: it does not exist yet.
    #[serde(default)]
    pub expected: Option<String>,
    /// The new content; none: remove the section.
    #[serde(default)]
    pub value: Option<Value>,
}

/// What came of [`apply`].
#[derive(Debug, Default, Serialize)]
pub struct Applied {
    /// Sections left as they are: clips of the project's shared library are
    /// used by other channels too.
    pub kept: Vec<String>,
    /// Hash of every section written, as it is stored here (none: removed).
    pub hashes: BTreeMap<String, Option<String>>,
}

/// The document changed since it was read.
pub const CHANGED: &str = "канал изменился во время синхронизации";

/// Write all changes or none. Blocks: call it off the async threads.
pub fn apply(h: &ChannelHandle, d: &mut ChannelData, changes: Vec<Change>) -> Result<Applied> {
    let _guard = super::paths::lock();
    let mut map = PathMap::load(&h.shared.root, d)?;
    let current = export(d, &mut map)?;
    for c in &changes {
        if current.get(&c.key).map(|v| hash(&c.key, v)) != c.expected {
            return Err(EngineError::Conflict(format!("{CHANGED} ({})", c.key)));
        }
    }
    let keys: Vec<String> = changes.iter().map(|c| c.key.clone()).collect();
    let mut next = d.clone();
    let mut done = Applied::default();
    let (mut avatar, mut guests) = (None, None);
    let mut order: Option<(Vec<String>, Vec<String>)> = None;
    for Change { key, value, .. } in changes {
        let value = match value {
            Some(mut v) => {
                if key != AVATAR {
                    map.import(&mut v)?;
                }
                Some(v)
            }
            None => None,
        };
        if let Some(id) = key.strip_prefix(ITEM) {
            if next.library.items.iter().any(|m| m.id == id && shared::shared_folder(&m.folder).is_some()) {
                done.kept.push(key);
                continue;
            }
            put(&mut next.library.items, id, &key, value, |m: &MediaItem| &m.id)?;
        } else if let Some(id) = key.strip_prefix(PLAYLIST) {
            put(&mut next.playlists, id, &key, value, |p: &Playlist| &p.id)?;
        } else if let Some(id) = key.strip_prefix(VIDEO) {
            put(&mut next.videos, id, &key, value, |v: &VideoProject| &v.id)?;
        } else if key == AVATAR {
            avatar = Some(value);
        } else if key == GUESTS {
            guests = Some(value.map(|v| from_value::<Vec<Guest>>(&key, v)).transpose()?.unwrap_or_default());
        } else {
            let v = value.ok_or_else(|| EngineError::InvalidConfig(format!("{key}: раздел нельзя удалить")))?;
            match key.as_str() {
                CONFIG => next.config = config(&next, v)?,
                LIBRARY => {
                    let ids = |k: &str| v[k].as_array().into_iter().flatten().filter_map(|s| s.as_str().map(str::to_string)).collect();
                    order = Some((ids("order"), ids("videos")));
                    let l: Library = from_value(&key, v)?;
                    next.library.folders.retain(|f| shared::shared_folder(f).is_some());
                    next.library.folders.extend(l.folders);
                    next.library.folder_icons = l.folder_icons;
                    next.library.categories = l.categories;
                }
                "schedules" => next.schedules = from_value(&key, v)?,
                "rules" => next.rules = from_value(&key, v)?,
                "graphics" => next.graphics = from_value(&key, v)?,
                "automation" => next.automation = from_value(&key, v)?,
                _ => return Err(EngineError::InvalidConfig(format!("неизвестный раздел «{key}»"))),
            }
        }
    }
    if let Some((items, videos)) = order {
        sort_as(&mut next.library.items, &items, |m| &m.id);
        sort_as(&mut next.videos, &videos, |v| &v.id);
    }
    next.playlists.sort_by(|a, b| a.id.cmp(&b.id));
    next.library.reindex();
    let before = validate_channel(d);
    let after = validate_channel(&next);
    let new: Vec<String> = after
        .issues
        .iter()
        .filter(|i| i.severity == Severity::Error && !before.issues.contains(i))
        .map(|i| format!("{}: {}", i.location, i.message))
        .collect();
    if !new.is_empty() {
        return Err(EngineError::InvalidConfig(new.join("; ")));
    }
    let png = match avatar {
        Some(Some(v)) => Some(Some(unhex(v.as_str().unwrap_or_default())?)),
        Some(None) => Some(None),
        None => None,
    };
    if let Some(list) = guests {
        files::write_json(&d.dir.join(GUESTS_FILE), &list)?;
    }
    let avatar_file = crate::channel::avatar::path(&d.dir);
    match png {
        Some(Some(png)) => files::write_atomic(&avatar_file, &png)?,
        Some(None) if avatar_file.exists() => std::fs::remove_file(&avatar_file)?,
        _ => {}
    }
    let mut now = export(&next, &mut map)?;
    done.hashes = keys.into_iter().map(|k| (now.remove(&k).map(|v| hash(&k, &v)), k)).map(|(h, k)| (k, h)).collect();
    map.save()?;
    *d = next;
    Ok(done)
}

/// Replace, add or remove the entry `id`.
fn put<T: DeserializeOwned>(list: &mut Vec<T>, id: &str, key: &str, value: Option<Value>, id_of: fn(&T) -> &String) -> Result<()> {
    let at = list.iter().position(|x| id_of(x) == id);
    let Some(v) = value else {
        if let Some(i) = at {
            list.remove(i);
        }
        return Ok(());
    };
    let new: T = from_value(key, v)?;
    if id_of(&new) != id {
        return Err(EngineError::InvalidConfig(format!("{key}: внутри другой id")));
    }
    match at {
        Some(i) => list[i] = new,
        None => list.push(new),
    }
    Ok(())
}

/// Entries of `order` first, the others after them as they were.
fn sort_as<T>(list: &mut [T], order: &[String], id_of: fn(&T) -> &String) {
    let at: HashMap<&str, usize> = order.iter().enumerate().map(|(i, id)| (id.as_str(), i)).collect();
    list.sort_by_key(|x| at.get(id_of(x).as_str()).copied().unwrap_or(usize::MAX));
}

/// The received settings with this machine's own ones put back.
fn config(d: &ChannelData, mut v: Value) -> Result<lvx_core::config::ChannelConfig> {
    let own = to_value(&d.config)?;
    let o = v.as_object_mut().ok_or_else(|| EngineError::InvalidConfig("config: ожидается объект".into()))?;
    for k in MACHINE {
        match own.get(*k) {
            Some(x) => o.insert(k.to_string(), x.clone()),
            None => o.remove(*k),
        };
    }
    for (group, k) in MACHINE_IN {
        let Some(g) = o.get_mut(*group).and_then(Value::as_object_mut) else { continue };
        match own.get(*group).and_then(|x| x.get(*k)) {
            Some(x) => g.insert(k.to_string(), x.clone()),
            None => g.remove(*k),
        };
    }
    from_value(CONFIG, v)
}

fn unhex(s: &str) -> Result<Vec<u8>> {
    let bad = || EngineError::InvalidConfig("avatar: повреждённые данные".into());
    let b = s.as_bytes();
    if !b.len().is_multiple_of(2) || b.len() / 2 > crate::channel::avatar::MAX_BYTES {
        return Err(bad());
    }
    b.chunks(2).map(|p| std::str::from_utf8(p).ok().and_then(|p| u8::from_str_radix(p, 16).ok()).ok_or_else(bad)).collect()
}
