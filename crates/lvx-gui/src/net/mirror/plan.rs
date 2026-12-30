//! What to carry where: a three-way comparison of the two sides with what
//! they agreed on last. Nothing here touches the network.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// One of the two copies of a channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    /// This computer.
    Local,
    Server,
}

impl Side {
    pub fn other(self) -> Side {
        match self {
            Side::Local => Side::Server,
            Side::Server => Side::Local,
        }
    }
}

/// Something kept for each side.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pair<T> {
    pub local: T,
    pub server: T,
}

impl<T> Pair<T> {
    pub fn get(&self, side: Side) -> &T {
        match side {
            Side::Local => &self.local,
            Side::Server => &self.server,
        }
    }

    pub fn get_mut(&mut self, side: Side) -> &mut T {
        match side {
            Side::Local => &mut self.local,
            Side::Server => &mut self.server,
        }
    }
}

/// State of each side after the last synchronisation. The sides store the
/// same content with small differences, so each is compared with itself.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Base {
    /// Section → its hash (none: the section is not there).
    #[serde(default)]
    pub sections: BTreeMap<String, Pair<Option<String>>>,
    /// File → its stamp.
    #[serde(default)]
    pub files: BTreeMap<String, Pair<Option<String>>>,
}

/// A file as one side sees it.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct File {
    pub path: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub modified: u64,
    /// Kept outside the channel folder: never written to.
    #[serde(default)]
    pub linked: bool,
    #[serde(default)]
    pub missing: bool,
    /// This side does not name it (looked up because the other one does).
    #[serde(skip)]
    pub unlisted: bool,
}

impl File {
    fn stamp(&self) -> Option<String> {
        // an empty file is one that is still being made
        (!self.missing && self.size > 0).then(|| format!("{}:{}", self.size, self.modified))
    }
}

/// How changes made on both sides are settled.
#[derive(Debug, Clone, Default)]
pub struct Choice {
    /// For everything (the first copy: the side the channel comes from).
    pub all: Option<Side>,
    /// For one key.
    pub keys: BTreeMap<String, Side>,
}

impl Choice {
    fn of(&self, key: &str) -> Option<Side> {
        self.keys.get(key).copied().or(self.all)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    /// Nothing to carry.
    Same,
    /// Carry the version of this side to the other one.
    From(Side),
    Conflict,
}

fn judge(now: &Pair<Option<String>>, base: Option<&Pair<Option<String>>>, choice: Option<Side>) -> Verdict {
    let nothing = Pair::default();
    let base = base.unwrap_or(&nothing);
    match (now.local != base.local, now.server != base.server) {
        (false, false) => Verdict::Same,
        (true, false) => Verdict::From(Side::Local),
        (false, true) => Verdict::From(Side::Server),
        (true, true) if now.local == now.server => Verdict::Same,
        (true, true) => choice.map_or(Verdict::Conflict, Verdict::From),
    }
}

/// Sections to write to each side; the others stay as they are.
#[derive(Debug, Default, PartialEq)]
pub struct Sections {
    /// Written to that side.
    pub to: Pair<Vec<String>>,
    pub conflicts: Vec<String>,
}

pub fn sections(now: &Pair<BTreeMap<String, String>>, base: &Base, choice: &Choice) -> Sections {
    let mut out = Sections::default();
    let keys: BTreeSet<&String> = now.local.keys().chain(now.server.keys()).chain(base.sections.keys()).collect();
    for key in keys {
        let pair = Pair { local: now.local.get(key).cloned(), server: now.server.get(key).cloned() };
        match judge(&pair, base.sections.get(key), choice.of(key)) {
            Verdict::Same => {}
            Verdict::From(side) => out.to.get_mut(side.other()).push(key.clone()),
            Verdict::Conflict => out.conflicts.push(key.clone()),
        }
    }
    out
}

/// Prefix of a file's key among the conflicts.
pub const FILE_KEY: &str = "file/";

#[derive(Debug, Default, PartialEq)]
pub struct Files {
    /// Copied to that side.
    pub to: Pair<Vec<File>>,
    pub conflicts: Vec<String>,
    /// Named by the channel but on neither side.
    pub missing: Vec<String>,
}

/// `now`: the files each side lists, plus how the ones only the other side
/// lists look there. `needed`: files named by the sections written to a side.
pub fn files(now: &Pair<BTreeMap<String, File>>, needed: &Pair<BTreeSet<String>>, base: &Base, choice: &Choice) -> Files {
    let mut out = Files::default();
    let names: BTreeSet<&String> = now.local.keys().chain(now.server.keys()).collect();
    for name in names {
        let at = |side: Side| now.get(side).get(name);
        let stamp = |side: Side| at(side).and_then(File::stamp);
        let pair = Pair { local: stamp(Side::Local), server: stamp(Side::Server) };
        let known = base.files.get(name);
        let from = match (&pair.local, &pair.server) {
            (None, None) => {
                out.missing.push(name.clone());
                continue;
            }
            (Some(_), None) | (None, Some(_)) => {
                let from = if pair.local.is_some() { Side::Local } else { Side::Server };
                let to = from.other();
                // agreed on before and gone since: removed there on purpose,
                // unless the channel still names it
                let wanted = known.is_none() || needed.get(to).contains(name) || at(to).is_some_and(|f| f.missing && !f.unlisted);
                if !wanted {
                    continue;
                }
                from
            }
            (Some(_), Some(_)) => {
                let size = |side: Side| at(side).map(|f| f.size);
                if known.is_none() && size(Side::Local) == size(Side::Server) {
                    continue;
                }
                match judge(&pair, known, choice.of(&format!("{FILE_KEY}{name}"))) {
                    Verdict::Same => continue,
                    Verdict::From(side) => side,
                    Verdict::Conflict if size(Side::Local) == size(Side::Server) => continue,
                    Verdict::Conflict => {
                        out.conflicts.push(format!("{FILE_KEY}{name}"));
                        continue;
                    }
                }
            }
        };
        let to = from.other();
        // the original outside the channel folder belongs to its owner
        if at(to).is_some_and(|f| f.linked) {
            continue;
        }
        if let Some(f) = at(from) {
            out.to.get_mut(to).push(f.clone());
        }
    }
    out
}

/// Both sides after a synchronisation: what was carried has the stamps in
/// `carried`, conflicts keep what was agreed before.
pub fn settle_files(now: &Pair<BTreeMap<String, File>>, plan: &Files, base: &mut Base, carried: &BTreeMap<String, Pair<Option<String>>>) {
    let names: BTreeSet<&String> = now.local.keys().chain(now.server.keys()).collect();
    let open: BTreeSet<&str> = plan.conflicts.iter().filter_map(|k| k.strip_prefix(FILE_KEY)).collect();
    let mut next = BTreeMap::new();
    for name in names {
        let was = base.files.get(name).cloned();
        let waiting = [Side::Local, Side::Server].iter().any(|s| plan.to.get(*s).iter().any(|f| f.path == *name));
        let entry = if let Some(done) = carried.get(name) {
            Some(done.clone())
        } else if open.contains(name.as_str()) || waiting {
            was // not settled yet
        } else {
            let stamp = |side: Side| now.get(side).get(name).and_then(File::stamp);
            let pair = Pair { local: stamp(Side::Local), server: stamp(Side::Server) };
            (pair != Pair::default()).then_some(pair)
        };
        if let Some(e) = entry {
            next.insert(name.clone(), e);
        }
    }
    base.files = next;
}

pub fn stamp(f: &File) -> Option<String> {
    f.stamp()
}

/// Files named in a mirrored document.
pub fn named_files(v: &serde_json::Value, out: &mut BTreeSet<String>) {
    use serde_json::Value;
    match v {
        Value::String(s) => {
            if let Some(p) = s.strip_prefix("channel://") {
                out.insert(p.to_string());
            }
        }
        Value::Array(a) => a.iter().for_each(|v| named_files(v, out)),
        Value::Object(o) => o.values().for_each(|v| named_files(v, out)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hashes(list: &[(&str, &str)]) -> BTreeMap<String, String> {
        list.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn agreed(list: &[(&str, &str, &str)]) -> Base {
        let sections =
            list.iter().map(|(k, l, s)| (k.to_string(), Pair { local: Some(l.to_string()), server: Some(s.to_string()) })).collect();
        Base { sections, files: BTreeMap::new() }
    }

    #[test]
    fn each_change_goes_to_the_other_side() {
        // "a": untouched though the sides store it differently; "b": edited
        // here; "c": edited there; "d": removed here; "e", "f": new
        let base = agreed(&[("a", "1", "one"), ("b", "2", "2"), ("c", "3", "3"), ("d", "4", "4")]);
        let now = Pair {
            local: hashes(&[("a", "1"), ("b", "2x"), ("c", "3"), ("e", "5")]),
            server: hashes(&[("a", "one"), ("b", "2"), ("c", "3x"), ("d", "4"), ("f", "6")]),
        };
        let p = sections(&now, &base, &Choice::default());
        assert_eq!(p.to.server, ["b", "d", "e"]);
        assert_eq!(p.to.local, ["c", "f"]);
        assert!(p.conflicts.is_empty());
    }

    #[test]
    fn a_change_on_both_sides_waits_for_a_choice() {
        let base = agreed(&[("a", "1", "1"), ("b", "2", "2"), ("c", "3", "3")]);
        let now = Pair { local: hashes(&[("a", "x"), ("b", "same")]), server: hashes(&[("a", "y"), ("b", "same"), ("c", "z")]) };
        let p = sections(&now, &base, &Choice::default());
        assert_eq!(p.conflicts, ["a", "c"]);
        assert_eq!(p.to, Pair::default());

        let choice = Choice { all: None, keys: [("a".to_string(), Side::Server), ("c".to_string(), Side::Local)].into() };
        let p = sections(&now, &base, &choice);
        assert!(p.conflicts.is_empty());
        // "c" was removed here, and that is the version chosen
        assert_eq!((p.to.local, p.to.server), (vec!["a".to_string()], vec!["c".to_string()]));
    }

    #[test]
    fn the_first_copy_replaces_what_the_new_channel_came_with() {
        let now = Pair { local: hashes(&[("config", "mine"), ("rules", "r")]), server: hashes(&[("config", "new"), ("rules", "r")]) };
        let p = sections(&now, &Base::default(), &Choice { all: Some(Side::Local), ..Default::default() });
        assert_eq!(p, Sections { to: Pair { local: vec![], server: vec!["config".into()] }, conflicts: vec![] });
    }

    fn file(path: &str, size: u64, modified: u64) -> (String, File) {
        (path.to_string(), File { path: path.into(), size, modified, ..Default::default() })
    }

    fn agreed_file(path: &str, l: &str, s: &str) -> (String, Pair<Option<String>>) {
        (path.to_string(), Pair { local: Some(l.into()), server: Some(s.into()) })
    }

    fn names(l: &[File]) -> Vec<&str> {
        l.iter().map(|f| f.path.as_str()).collect()
    }

    #[test]
    fn files_are_copied_once_and_again_when_they_change() {
        let base = Base { files: [agreed_file("b", "5:1", "5:9"), agreed_file("c", "5:1", "5:9")].into(), ..Default::default() };
        let now = Pair {
            local: [file("a", 7, 1), file("b", 5, 1), file("c", 6, 2), file("same", 3, 1)].into(),
            server: [file("b", 5, 9), file("c", 5, 9), file("same", 3, 8), file("new", 4, 1)].into(),
        };
        let p = files(&now, &Pair::default(), &base, &Choice::default());
        assert_eq!((names(&p.to.server), names(&p.to.local)), (vec!["a", "c"], vec!["new"]));
        assert!(p.conflicts.is_empty());
    }

    #[test]
    fn a_file_removed_on_one_side_stays_removed_unless_it_is_needed() {
        let base = Base { files: [agreed_file("fonts/a.ttf", "5:1", "5:9")].into(), ..Default::default() };
        let gone = File { missing: true, ..Default::default() };
        let now = |f: File| Pair { local: [file("fonts/a.ttf", 5, 1)].into(), server: [("fonts/a.ttf".to_string(), f)].into() };
        let none = Pair::default();
        assert!(files(&now(File { unlisted: true, ..gone.clone() }), &none, &base, &Choice::default()).to.server.is_empty());
        // a document written there names it, or one already there does
        let needed = Pair { local: BTreeSet::new(), server: ["fonts/a.ttf".to_string()].into() };
        assert_eq!(files(&now(File { unlisted: true, ..gone.clone() }), &needed, &base, &Choice::default()).to.server.len(), 1);
        let listed = File { path: "fonts/a.ttf".into(), ..gone };
        assert_eq!(files(&now(listed), &none, &base, &Choice::default()).to.server.len(), 1);
    }

    #[test]
    fn originals_outside_the_channel_are_never_replaced() {
        let base = Base { files: [agreed_file("media/linked/x.mp4", "5:1", "5:9")].into(), ..Default::default() };
        let (name, mut here) = file("media/linked/x.mp4", 5, 1);
        here.linked = true;
        let now = Pair { local: [(name, here)].into(), server: [file("media/linked/x.mp4", 6, 10)].into() };
        assert_eq!(files(&now, &Pair::default(), &base, &Choice::default()), Files::default());
    }

    #[test]
    fn files_changed_on_both_sides_are_a_conflict_and_missing_ones_are_told() {
        let base = Base { files: [agreed_file("a", "5:1", "5:9")].into(), ..Default::default() };
        let lost = File { path: "lost".into(), missing: true, ..Default::default() };
        let now = Pair { local: [file("a", 6, 2), ("lost".into(), lost)].into(), server: [file("a", 7, 10)].into() };
        let p = files(&now, &Pair::default(), &base, &Choice::default());
        assert_eq!((p.conflicts.clone(), p.missing.clone()), (vec!["file/a".to_string()], vec!["lost".to_string()]));

        let mut next = base.clone();
        settle_files(&now, &p, &mut next, &BTreeMap::new());
        assert_eq!(next, base, "an open conflict keeps what was agreed");
    }
}
