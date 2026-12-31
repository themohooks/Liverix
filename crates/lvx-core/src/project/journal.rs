//! Journal of a channel: who changed what and when, with the channel files
//! as they were before each change, so the channel can be put back as it
//! was before any of them. Notes (shift handovers) go in the same log.
//!
//! Layout inside the channel directory:
//! `.journal/log.jsonl` (one [`Entry`] per line, oldest first) and
//! `.journal/before/<id>.json` (the files a change touched, before it).

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::files;
use crate::error::{CoreError, Result};

pub const DIR: &str = ".journal";
/// Changes older than this are forgotten (their notes too).
pub const KEEP_DAYS: i64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum EntryKind {
    /// A request that changed something (or an operator command).
    #[default]
    Action,
    /// The channel was put back as it was before an earlier entry.
    Undo,
    /// A note: shift handover, remark for the next operator.
    Note,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Unique, growing: milliseconds since the epoch (bumped when equal).
    pub id: i64,
    pub at: crate::WallTime,
    pub who: String,
    #[serde(default)]
    pub kind: EntryKind,
    /// What was done, for people ("Расписание", "Пропуск ролика").
    pub action: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// Channel files the change touched (relative paths): it can be rolled back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
}

/// The channel files a journal follows, with their contents (`None`: no file).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot(pub BTreeMap<String, Option<Vec<u8>>>);

const FILES: [&str; 7] = ["channel.toml", "library.json", "schedule.toml", "rules.toml", "graphics.toml", "automation.json", "videos.json"];

impl Snapshot {
    /// Read the followed files of channel directory `dir`.
    pub fn take(dir: &Path) -> Snapshot {
        let mut m = BTreeMap::new();
        for f in FILES {
            m.insert(f.to_string(), files::read_project_file(&dir.join(f)).ok());
        }
        if let Ok(rd) = fs::read_dir(dir.join("playlists")) {
            for e in rd.flatten() {
                let p = e.path();
                if p.extension().is_some_and(|x| x == "json")
                    && let Some(name) = p.file_name().and_then(|n| n.to_str())
                {
                    m.insert(format!("playlists/{name}"), fs::read(&p).ok());
                }
            }
        }
        Snapshot(m)
    }

    /// The files that differ in `after`, with their contents here.
    pub fn changed(&self, after: &Snapshot) -> BTreeMap<String, Option<Vec<u8>>> {
        let mut out = BTreeMap::new();
        for (k, before) in &self.0 {
            if after.0.get(k).cloned().flatten() != *before {
                out.insert(k.clone(), before.clone());
            }
        }
        for k in after.0.keys() {
            if !self.0.contains_key(k) {
                out.insert(k.clone(), None);
            }
        }
        out
    }
}

fn log_path(dir: &Path) -> PathBuf {
    dir.join(DIR).join("log.jsonl")
}

fn before_path(dir: &Path, id: i64) -> PathBuf {
    dir.join(DIR).join("before").join(format!("{id}.json"))
}

/// All entries, oldest first.
pub fn entries(dir: &Path) -> Vec<Entry> {
    fs::read_to_string(log_path(dir)).map(|s| s.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()).unwrap_or_default()
}

/// Add an entry (its `id` is assigned here) with the files as they were
/// before it. Returns the entry as written.
pub fn record(dir: &Path, mut e: Entry, before: &BTreeMap<String, Option<Vec<u8>>>) -> Result<Entry> {
    let all = entries(dir);
    let last = all.last().map_or(0, |l| l.id);
    if all.first().is_some_and(|f| f.at < e.at - chrono::Duration::days(KEEP_DAYS)) {
        prune(dir, e.at)?;
    }
    e.id = chrono::Utc::now().timestamp_millis().max(last + 1);
    e.files = before.keys().cloned().collect();
    if !before.is_empty() {
        // text files: kept as strings, readable in the journal folder
        let text: BTreeMap<&String, Option<String>> =
            before.iter().map(|(k, v)| (k, v.as_ref().map(|b| String::from_utf8_lossy(b).into_owned()))).collect();
        let p = before_path(dir, e.id);
        fs::create_dir_all(p.parent().expect("has parent")).map_err(|err| CoreError::io(&p, err))?;
        files::write_json(&p, &text)?;
    }
    let p = log_path(dir);
    // a note can be the channel's first entry
    fs::create_dir_all(p.parent().expect("has parent")).map_err(|err| CoreError::io(&p, err))?;
    let mut f = fs::OpenOptions::new().create(true).append(true).open(&p).map_err(|err| CoreError::io(&p, err))?;
    let line = serde_json::to_string(&e).map_err(|err| CoreError::Invalid(err.to_string()))?;
    writeln!(f, "{line}").map_err(|err| CoreError::io(&p, err))?;
    Ok(e)
}

/// The files as they were before entry `id`: the earliest saved state of
/// every file touched from that entry on.
pub fn state_before(dir: &Path, id: i64) -> Result<BTreeMap<String, Option<String>>> {
    let all = entries(dir);
    if !all.iter().any(|e| e.id == id) {
        return Err(CoreError::NotFound(format!("journal entry {id}")));
    }
    let mut state = BTreeMap::new();
    for e in all.iter().rev().filter(|e| e.id >= id && !e.files.is_empty()) {
        let p = before_path(dir, e.id);
        let saved: BTreeMap<String, Option<String>> = files::read_json(&p)?;
        // older entries overwrite: the earliest state wins
        state.extend(saved);
    }
    Ok(state)
}

/// Write `state` (from [`state_before`]) into the channel directory.
pub fn apply(dir: &Path, state: &BTreeMap<String, Option<String>>) -> Result<()> {
    for (name, content) in state {
        if name.contains("..") || Path::new(name).is_absolute() {
            continue;
        }
        let p = dir.join(name);
        files::replace_project_file(&p, content.as_deref().map(str::as_bytes))?;
    }
    Ok(())
}

/// Forget entries older than [`KEEP_DAYS`].
pub fn prune(dir: &Path, now: crate::WallTime) -> Result<usize> {
    let all = entries(dir);
    let cut = now - chrono::Duration::days(KEEP_DAYS);
    let (old, keep): (Vec<Entry>, Vec<Entry>) = all.into_iter().partition(|e| e.at < cut);
    if old.is_empty() {
        return Ok(0);
    }
    for e in &old {
        let _ = fs::remove_file(before_path(dir, e.id));
    }
    let text: String = keep.iter().filter_map(|e| serde_json::to_string(e).ok()).map(|l| l + "\n").collect();
    files::write_atomic(&log_path(dir), text.as_bytes())?;
    Ok(old.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(action: &str) -> Entry {
        Entry {
            id: 0,
            at: chrono::Local::now().naive_local(),
            who: "op".into(),
            kind: EntryKind::Action,
            action: action.into(),
            detail: String::new(),
            files: vec![],
        }
    }

    fn change(dir: &Path, action: &str, f: impl FnOnce()) -> Entry {
        let before = Snapshot::take(dir);
        f();
        let changed = before.changed(&Snapshot::take(dir));
        record(dir, entry(action), &changed).unwrap()
    }

    #[test]
    fn rolls_back_to_before_an_entry() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        files::replace_project_file(&d.join("channel.toml"), Some(b"id = 'a'")).unwrap();
        files::replace_project_file(&d.join("schedule.toml"), Some(b"# s1")).unwrap();
        let e1 = change(d, "first", || files::replace_project_file(&d.join("channel.toml"), Some(b"id = 'b'")).unwrap());
        assert_eq!(e1.files, vec!["channel.toml"]);
        let e2 = change(d, "second", || {
            files::replace_project_file(&d.join("channel.toml"), Some(b"id = 'c'")).unwrap();
            fs::create_dir_all(d.join("playlists")).unwrap();
            fs::write(d.join("playlists/new.json"), "{}").unwrap();
        });
        assert_eq!(e2.files, vec!["channel.toml", "playlists/new.json"]);
        // a command changes nothing: logged, nothing to roll back
        let e3 = change(d, "skip", || {});
        assert!(e3.files.is_empty() && e3.id > e2.id);

        let st = state_before(d, e2.id).unwrap();
        assert_eq!(st.get("channel.toml"), Some(&Some("id = 'b'".to_string())));
        let st = state_before(d, e1.id).unwrap();
        assert_eq!(st.get("channel.toml"), Some(&Some("id = 'a'".to_string())));
        assert_eq!(st.get("playlists/new.json"), Some(&None));
        apply(d, &st).unwrap();
        assert_eq!(fs::read_to_string(d.join("channel.toml")).unwrap(), "id = 'a'");
        assert!(!d.join("playlists/new.json").exists());
        assert_eq!(fs::read_to_string(d.join("schedule.toml")).unwrap(), "# s1");
        assert_eq!(entries(d).len(), 3);
        assert!(state_before(d, 42).is_err());
    }

    fn old_again() -> Entry {
        let mut e = entry("old");
        e.at -= chrono::Duration::days(KEEP_DAYS + 1);
        e
    }

    #[test]
    fn prunes_old_entries() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        fs::write(d.join("rules.toml"), "x").unwrap();
        let mut old = entry("old");
        old.at -= chrono::Duration::days(KEEP_DAYS + 1);
        let before = BTreeMap::from([("rules.toml".to_string(), Some(b"w".to_vec()))]);
        let o = record(d, old, &before).unwrap();
        assert_eq!(prune(d, chrono::Local::now().naive_local()).unwrap(), 1);
        record(d, old_again(), &before).unwrap();
        // recording prunes too
        record(d, entry("new"), &BTreeMap::new()).unwrap();
        assert_eq!(entries(d).len(), 1);
        assert!(!before_path(d, o.id).exists());
    }
}
