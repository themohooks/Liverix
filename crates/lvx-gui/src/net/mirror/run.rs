//! Synchronisation of the two copies of a channel.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use lvx_core::WallTime;

use super::plan::{self, Base, Choice, FILE_KEY, File, Pair, Side};
use crate::net::api::{Api, enc};
use crate::net::upload::CANCELLED;

/// One request carries this much of a file.
const PART: usize = 4 * 1024 * 1024;
/// Failed parts in a row before giving up.
const RETRIES: u32 = 6;
/// Tries when someone edits the channel meanwhile.
const ATTEMPTS: usize = 4;
/// Clocks further apart than this are worth a warning.
const CLOCK_SECS: i64 = 120;
/// Left free on the receiving disk.
const RESERVE: u64 = 1024 * 1024 * 1024;

/// Reports `(done, total)` bytes; false stops the work.
pub type Progress<'a> = &'a dyn Fn(u64, u64) -> bool;

/// The server a channel of this computer is tied to (`…/mirror/remote`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Remote {
    pub url: String,
    #[serde(default)]
    pub label: String,
    pub channel: String,
    #[serde(default)]
    pub on_air: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synced_at: Option<WallTime>,
    #[serde(default)]
    pub base: Option<Base>,
}

/// Both copies of one channel.
#[derive(Clone)]
pub struct Link {
    pub local: Api,
    pub local_id: String,
    pub server: Api,
    pub server_id: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Manifest {
    pub version: String,
    pub sections: BTreeMap<String, String>,
    pub files: Vec<File>,
    pub now: WallTime,
    #[serde(default)]
    pub free: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
struct Documents {
    sections: BTreeMap<String, Value>,
    hashes: BTreeMap<String, String>,
}

/// A change made on both sides.
#[derive(Debug, Clone, PartialEq)]
pub struct Conflict {
    pub key: String,
    /// What it is, for the user.
    pub label: String,
}

/// What a synchronisation did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Report {
    /// Documents written to a side.
    pub to_server: usize,
    pub to_local: usize,
    pub files: usize,
    pub conflicts: Vec<Conflict>,
    /// Files the channel names that are on neither side.
    pub missing: Vec<String>,
    /// The server's clock is ahead of this computer's by so many seconds
    /// (only when it matters).
    pub clock: Option<i64>,
}

impl Report {
    pub fn changed(&self) -> bool {
        self.to_server + self.to_local + self.files > 0
    }
}

impl Link {
    pub fn api(&self, side: Side) -> &Api {
        match side {
            Side::Local => &self.local,
            Side::Server => &self.server,
        }
    }

    /// Path of a request about this channel on `side`.
    pub fn path(&self, side: Side, rest: &str) -> String {
        let id = match side {
            Side::Local => &self.local_id,
            Side::Server => &self.server_id,
        };
        format!("/channels/{}{rest}", enc(id))
    }

    fn slow(&self, side: Side) -> Api {
        self.api(side).patient(300)
    }

    pub fn manifest(&self, side: Side) -> Result<Manifest, String> {
        self.slow(side).get(&self.path(side, "/mirror")).map_err(|e| at(side, e))
    }

    fn read(&self, side: Side, keys: &[String]) -> Result<Documents, String> {
        if keys.is_empty() {
            return Ok(Documents::default());
        }
        let v = self.slow(side).post(&self.path(side, "/mirror/read"), &json!({ "keys": keys })).map_err(|e| at(side, e))?;
        serde_json::from_value(v).map_err(|e| at(side, e.to_string()))
    }

    fn lookup(&self, side: Side, paths: &[&String]) -> Result<Vec<File>, String> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        let v = self.slow(side).post(&self.path(side, "/mirror/files"), &json!({ "paths": paths })).map_err(|e| at(side, e))?;
        serde_json::from_value(v).map_err(|e| at(side, e.to_string()))
    }

    pub fn remote(&self) -> Result<Option<Remote>, String> {
        self.local.get(&self.path(Side::Local, "/mirror/remote")).map_err(|e| at(Side::Local, e))
    }

    pub fn save_remote(&self, r: &Remote) -> Result<(), String> {
        self.slow(Side::Local).put(&self.path(Side::Local, "/mirror/remote"), r).map(|_| ()).map_err(|e| at(Side::Local, e))
    }

    /// Bring both copies to the same state. What was settled is remembered
    /// even when the work stops half-way.
    pub fn sync(&self, choice: &Choice, progress: Progress) -> Result<Report, String> {
        let mut remote = self.remote()?.ok_or("Канал не связан с сервером")?;
        let mut base = remote.base.take().unwrap_or_default();
        let before = base.clone();
        let result = self.sync_from(&mut base, choice, progress);
        if result.is_ok() || base != before {
            // read again: the air may have been handed over meanwhile
            let mut now = self.remote()?.ok_or("Канал больше не связан с сервером")?;
            if (&now.url, &now.channel) != (&remote.url, &remote.channel) {
                return Err("Канал связан уже с другим сервером".into());
            }
            now.base = Some(base);
            if result.is_ok() {
                now.synced_at = Some(chrono::Local::now().naive_local());
            }
            self.save_remote(&now)?;
        }
        result
    }

    fn sync_from(&self, base: &mut Base, choice: &Choice, progress: Progress) -> Result<Report, String> {
        let mut report = Report::default();
        let mut attempt = 1;
        loop {
            match self.pass(base, choice, progress, &mut report)? {
                None => return Ok(report),
                Some(e) if attempt == ATTEMPTS => return Err(e),
                Some(_) => attempt += 1,
            }
        }
    }

    /// One comparison and copy. `Some(error)`: a side changed meanwhile,
    /// compare again.
    fn pass(&self, base: &mut Base, choice: &Choice, progress: Progress, report: &mut Report) -> Result<Option<String>, String> {
        if !progress(0, 0) {
            return Err(CANCELLED.into());
        }
        let m = Pair { local: self.manifest(Side::Local)?, server: self.manifest(Side::Server)? };
        same_version(&m.local.version, &m.server.version)?;
        let ahead = (m.server.now - m.local.now).num_seconds();
        report.clock = (ahead.abs() > CLOCK_SECS).then_some(ahead);

        let hashes = Pair { local: m.local.sections.clone(), server: m.server.sections.clone() };
        let docs_plan = plan::sections(&hashes, base, choice);
        // what is written to a side is read from the other one
        let docs = Pair { local: self.read(Side::Server, &docs_plan.to.local)?, server: self.read(Side::Local, &docs_plan.to.server)? };
        let needed = Pair { local: named(&docs.local), server: named(&docs.server) };
        let files = Pair { local: self.files(Side::Local, &m)?, server: self.files(Side::Server, &m)? };
        let files_plan = plan::files(&files, &needed, base, choice);
        for side in [Side::Local, Side::Server] {
            enough_space(side, m.get(side).free, files_plan.to.get(side))?;
        }

        // the files first: a document never names a file that is not there yet
        let total = files_plan.to.local.iter().chain(&files_plan.to.server).map(|f| f.size).sum();
        let (mut done, mut carried, mut failed) = (0, BTreeMap::new(), None);
        'copy: for to in [Side::Server, Side::Local] {
            for f in files_plan.to.get(to) {
                match self.copy_file(f, to, &|n| progress(done + n, total)) {
                    Ok(stamps) => {
                        carried.insert(f.path.clone(), stamps);
                        done += f.size;
                        report.files += 1;
                    }
                    Err(e) => {
                        failed = Some(e);
                        break 'copy;
                    }
                }
            }
        }
        plan::settle_files(&files, &files_plan, base, &carried);
        if let Some(e) = failed {
            return Err(e);
        }

        // sections already equal on both sides
        let open: BTreeSet<&String> = docs_plan.conflicts.iter().chain(&docs_plan.to.local).chain(&docs_plan.to.server).collect();
        base.sections.retain(|k, _| open.contains(k) || hashes.local.contains_key(k) || hashes.server.contains_key(k));
        for k in hashes.local.keys().chain(hashes.server.keys()).filter(|k| !open.contains(k)) {
            let pair = Pair { local: hashes.local.get(k).cloned(), server: hashes.server.get(k).cloned() };
            base.sections.insert(k.clone(), pair);
        }
        for to in [Side::Server, Side::Local] {
            let keys = docs_plan.to.get(to);
            if keys.is_empty() {
                continue;
            }
            if let Err(e) = self.write(to, keys, docs.get(to), hashes.get(to), base) {
                let now = self.manifest(to)?.sections;
                let moved = keys.iter().any(|k| now.get(k) != hashes.get(to).get(k));
                return if moved { Ok(Some(e)) } else { Err(e) };
            }
            match to {
                Side::Server => report.to_server += keys.len(),
                Side::Local => report.to_local += keys.len(),
            }
        }
        report.conflicts = self.describe(docs_plan.conflicts, files_plan.conflicts)?;
        report.missing = files_plan.missing;
        Ok(None)
    }

    fn write(
        &self,
        to: Side,
        keys: &[String],
        docs: &Documents,
        expected: &BTreeMap<String, String>,
        base: &mut Base,
    ) -> Result<(), String> {
        let changes: Vec<Value> =
            keys.iter().map(|k| json!({ "key": k, "expected": expected.get(k), "value": docs.sections.get(k) })).collect();
        let done = self.slow(to).put(&self.path(to, "/mirror"), &json!({ "changes": changes })).map_err(|e| at(to, e))?;
        for k in keys {
            let mut pair = Pair::default();
            *pair.get_mut(to.other()) = docs.hashes.get(k).cloned();
            *pair.get_mut(to) = done["hashes"][k].as_str().map(str::to_string);
            if pair == Pair::default() {
                base.sections.remove(k);
            } else {
                base.sections.insert(k.clone(), pair);
            }
        }
        Ok(())
    }

    /// Files `side` lists, and how the ones only the other side lists look here.
    fn files(&self, side: Side, m: &Pair<Manifest>) -> Result<BTreeMap<String, File>, String> {
        let mut out: BTreeMap<String, File> = m.get(side).files.iter().map(|f| (f.path.clone(), f.clone())).collect();
        let others: Vec<&String> = m.get(side.other()).files.iter().map(|f| &f.path).filter(|p| !out.contains_key(*p)).collect();
        let found = self.lookup(side, &others)?;
        out.extend(found.into_iter().map(|f| (f.path.clone(), File { unlisted: true, ..f })));
        Ok(out)
    }

    /// Copy a file to `to`; a dropped connection resumes where the copy ends.
    fn copy_file(&self, f: &File, to: Side, progress: &dyn Fn(u64) -> bool) -> Result<Pair<Option<String>>, String> {
        let from = to.other();
        let source = |offset: u64| {
            let path = self.path(from, &format!("/mirror/file?path={}&offset={offset}", enc(&f.path)));
            self.api(from).stream(&path, Duration::from_secs(60)).map_err(|e| at(from, e))
        };
        let dst = self.api(to).patient(600);
        let up =
            dst.post(&self.path(to, "/uploads"), &json!({ "kind": "mirror", "name": f.path, "size": f.size })).map_err(|e| at(to, e))?;
        let id = up["id"].as_str().ok_or("сервер не принял загрузку")?.to_string();
        let send = || -> Result<(), String> {
            let (mut offset, mut failures, mut body) = (0u64, 0u32, None);
            let mut buf = vec![0u8; PART.min(f.size as usize)];
            while offset < f.size {
                if !progress(offset) {
                    return Err(CANCELLED.into());
                }
                let want = buf.len().min((f.size - offset) as usize);
                let step = (|| {
                    let mut r = match body.take() {
                        Some(r) => r,
                        None => source(offset)?,
                    };
                    r.read_exact(&mut buf[..want]).map_err(|e| at(from, format!("{}: {e}", f.path)))?;
                    let v = dst
                        .put_bytes(&format!("/uploads/{id}?offset={offset}"), "application/octet-stream", &buf[..want])
                        .map_err(|e| at(to, e))?;
                    let next = v["offset"].as_u64().unwrap_or(offset + want as u64);
                    if next == offset + want as u64 {
                        body = Some(r);
                    }
                    Ok::<u64, String>(next)
                })();
                match step {
                    Ok(next) => (offset, failures) = (next, 0),
                    Err(e) => {
                        failures += 1;
                        if failures >= RETRIES {
                            return Err(e);
                        }
                        for _ in 0..failures * 8 {
                            std::thread::sleep(Duration::from_millis(250));
                            if !progress(offset) {
                                return Err(CANCELLED.into());
                            }
                        }
                        // continue from what actually arrived
                        if let Ok(v) = self.api(to).get::<Value>(&format!("/uploads/{id}")) {
                            offset = v["offset"].as_u64().unwrap_or(offset);
                        }
                    }
                }
            }
            Ok(())
        };
        if let Err(e) = send() {
            let _ = self.api(to).delete(&format!("/uploads/{id}"));
            return Err(e);
        }
        dst.post(&format!("/uploads/{id}/finish"), &json!({})).map_err(|e| at(to, e))?;
        progress(f.size);
        let arrived = self.lookup(to, &[&f.path])?;
        let mut stamps = Pair::default();
        *stamps.get_mut(from) = plan::stamp(f);
        *stamps.get_mut(to) = arrived.first().and_then(plan::stamp);
        Ok(stamps)
    }

    /// Names of what was changed on both sides.
    fn describe(&self, sections: Vec<String>, files: Vec<String>) -> Result<Vec<Conflict>, String> {
        if sections.is_empty() && files.is_empty() {
            return Ok(Vec::new());
        }
        let here = self.read(Side::Local, &sections)?.sections;
        let gone: Vec<String> = sections.iter().filter(|k| !here.contains_key(*k)).cloned().collect();
        let there = self.read(Side::Server, &gone)?.sections;
        let named = |k: &String| {
            let label = label(k, here.get(k).or_else(|| there.get(k)));
            let note = if !here.contains_key(k) { " — удалено на компьютере" } else { "" };
            Conflict { key: k.clone(), label: format!("{label}{note}") }
        };
        let of_file = |k: String| Conflict { label: format!("Файл «{}»", k.trim_start_matches(FILE_KEY)), key: k };
        Ok(sections.iter().map(named).chain(files.into_iter().map(of_file)).collect())
    }
}

/// A failed request names the side it failed on.
fn at(side: Side, e: String) -> String {
    match side {
        Side::Local => format!("Этот компьютер: {e}"),
        Side::Server => format!("Сервер: {e}"),
    }
}

pub fn same_version(local: &str, server: &str) -> Result<(), String> {
    if local == server {
        return Ok(());
    }
    let older = |a: &str, b: &str| {
        let parts = |v: &str| v.split(['.', '-']).map(|p| p.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
        parts(a) < parts(b)
    };
    let what = if older(server, local) { "Обновите сервер" } else { "Обновите приложение" };
    Err(format!("{what}: на компьютере версия {local}, на сервере {server}. Для синхронизации они должны совпадать"))
}

fn enough_space(side: Side, free: Option<u64>, files: &[File]) -> Result<(), String> {
    let need: u64 = files.iter().map(|f| f.size).sum();
    match free {
        Some(free) if need > 0 && free < need.saturating_add(RESERVE) => {
            let need = crate::fmt::bytes(need.saturating_add(RESERVE));
            Err(at(side, format!("не хватает места на диске: нужно {need}, свободно {}", crate::fmt::bytes(free))))
        }
        _ => Ok(()),
    }
}

fn named(d: &Documents) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    d.sections.values().for_each(|v| plan::named_files(v, &mut out));
    out
}

/// A section in the user's words.
fn label(key: &str, doc: Option<&Value>) -> String {
    let (kind, id) = key.split_once('/').unwrap_or((key, ""));
    let name = doc.and_then(|d| ["title", "name"].iter().find_map(|f| d[*f].as_str())).filter(|s| !s.trim().is_empty()).unwrap_or(id);
    match kind {
        "config" => "Настройки канала".into(),
        "library" => "Папки и категории медиатеки".into(),
        "item" => format!("Материал «{name}»"),
        "playlist" => format!("Плейлист «{name}»"),
        "video" => format!("Видео «{name}»"),
        "schedules" => "Расписание".into(),
        "rules" => "Правила".into(),
        "graphics" => "Графика".into(),
        "automation" => "Автоматизация".into(),
        "guests" => "Гости".into(),
        "avatar" => "Аватар канала".into(),
        _ => key.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_older_side_is_named() {
        assert!(same_version("0.5.1", "0.5.1").is_ok());
        assert!(same_version("0.5.10", "0.5.9").unwrap_err().starts_with("Обновите сервер"));
        assert!(same_version("0.5.1", "0.6.0").unwrap_err().starts_with("Обновите приложение"));
    }

    #[test]
    fn conflicts_are_told_in_words() {
        assert_eq!(label("item/x1", Some(&json!({ "title": "Кино" }))), "Материал «Кино»");
        assert_eq!(label("playlist/p", None), "Плейлист «p»");
    }
}
