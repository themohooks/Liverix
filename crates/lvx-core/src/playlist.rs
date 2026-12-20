//! Playlists and deterministic playback order.

use serde::{Deserialize, Serialize};

use crate::Ms;
use crate::media::Library;
use crate::rng::Rng;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PlaylistEntry {
    pub media: String,
    /// Keep this entry at its index when the playlist is shuffled.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    /// Entry disabled without removing it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
}

impl PlaylistEntry {
    pub fn new(media: impl Into<String>) -> Self {
        PlaylistEntry { media: media.into(), pinned: false, disabled: false }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Playlist {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub entries: Vec<PlaylistEntry>,
    /// Restart from the beginning after the last entry.
    #[serde(default = "yes", rename = "loop")]
    pub looped: bool,
    /// Random order (reshuffled every cycle, pinned entries stay in place).
    #[serde(default)]
    pub shuffle: bool,
    /// Default category for entries when the media has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// Smart playlist: entries are taken from the library by these filters
    /// at every planning pass (stored entries are ignored).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smart: Option<crate::smart::SmartQuery>,
}

fn yes() -> bool {
    true
}

/// A playlist id is also its file name (`playlists/<id>.json`): latin
/// letters, digits, `-` and `_` only, so it can never leave that folder.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// [`valid_id`] as an error naming the id.
pub fn check_id(id: &str) -> crate::Result<()> {
    if valid_id(id) {
        Ok(())
    } else {
        Err(crate::CoreError::Invalid(format!("playlist id '{id}': use latin letters, digits, '-' and '_'")))
    }
}

impl Playlist {
    pub fn new(id: impl Into<String>) -> Self {
        let id = id.into();
        Playlist { name: id.clone(), id, entries: vec![], looped: true, shuffle: false, category: None, smart: None }
    }

    pub fn with_media(mut self, ids: &[&str]) -> Self {
        self.entries.extend(ids.iter().map(|m| PlaylistEntry::new(*m)));
        self
    }

    /// Playback order of entry indexes for a given cycle. A reshuffled cycle
    /// never starts with the entry that ended the previous one.
    pub fn order(&self, seed: u64, cycle: u64) -> Vec<usize> {
        let mut out = self.raw_order(seed, cycle);
        if self.shuffle && cycle > 0 && out.len() > 1 {
            let prev_last = self.raw_order(seed, cycle - 1).last().copied();
            if prev_last == Some(out[0]) && !self.entries[out[0]].pinned && !self.entries[out[1]].pinned {
                out.swap(0, 1);
            }
        }
        out
    }

    fn raw_order(&self, seed: u64, cycle: u64) -> Vec<usize> {
        let active: Vec<usize> = (0..self.entries.len()).filter(|i| !self.entries[*i].disabled).collect();
        if !self.shuffle {
            return active;
        }
        let pinned: Vec<(usize, usize)> =
            active.iter().enumerate().filter(|(_, i)| self.entries[**i].pinned).map(|(pos, i)| (pos, *i)).collect();
        let mut free: Vec<usize> = active.iter().copied().filter(|i| !self.entries[*i].pinned).collect();
        let mut rng = Rng::derive(seed, &[&self.id, &cycle.to_string()]);
        rng.shuffle(&mut free);
        let mut out = Vec::with_capacity(active.len());
        let mut free_it = free.into_iter();
        let mut pin_it = pinned.into_iter().peekable();
        for pos in 0..active.len() {
            if pin_it.peek().is_some_and(|(p, _)| *p == pos) {
                out.push(pin_it.next().unwrap().1);
            } else if let Some(f) = free_it.next() {
                out.push(f);
            }
        }
        out
    }

    /// Total duration of enabled entries.
    pub fn total_duration(&self, lib: &Library) -> Ms {
        self.entries.iter().filter(|e| !e.disabled).filter_map(|e| lib.get(&e.media)).map(|m| m.play_duration()).sum()
    }

    pub fn move_entry(&mut self, from: usize, to: usize) -> bool {
        if from >= self.entries.len() || to >= self.entries.len() {
            return false;
        }
        let e = self.entries.remove(from);
        self.entries.insert(to, e);
        true
    }
}

/// Position inside a playlist; persisted by the engine so series continue
/// where they stopped.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct Cursor {
    /// Position within the cycle order.
    pub pos: usize,
    /// How many full cycles were completed (drives reshuffling).
    pub cycle: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<u64>,
}

fn media_key(media: &str) -> u64 {
    media.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01B3))
}

impl Cursor {
    /// Return the next entry index and advance; `None` when a non-looping
    /// playlist is exhausted.
    pub fn next(&mut self, pl: &Playlist, seed: u64) -> Option<usize> {
        let order = pl.order(seed, self.cycle);
        if order.is_empty() {
            return None;
        }
        self.realign(pl, &order);
        if self.pos >= order.len() {
            if !pl.looped {
                return None;
            }
            self.pos = 0;
            self.cycle += 1;
            return self.next(pl, seed);
        }
        let idx = order[self.pos];
        self.pos += 1;
        self.last = Some(media_key(&pl.entries[idx].media));
        Some(idx)
    }

    fn realign(&mut self, pl: &Playlist, order: &[usize]) {
        let (Some(last), Some(prev)) = (self.last, self.pos.checked_sub(1)) else { return };
        let is_last = |i: usize| media_key(&pl.entries[i].media) == last;
        if order.get(prev).is_some_and(|&i| is_last(i)) {
            return;
        }
        if let Some((p, _)) = order.iter().enumerate().filter(|(_, i)| is_last(**i)).min_by_key(|(p, _)| p.abs_diff(prev)) {
            self.pos = p + 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_plain_file_names() {
        assert!(valid_id("main"));
        assert!(valid_id("news-2_b"));
        for bad in ["", "..", "../x", "..\\..\\test", "a/b", "a b", "c:x", "новости"] {
            assert!(!valid_id(bad), "{bad}");
            assert!(check_id(bad).is_err());
        }
    }

    #[test]
    fn sequential_and_loop() {
        let pl = Playlist::new("p").with_media(&["a", "b", "c"]);
        let mut c = Cursor::default();
        let got: Vec<_> = (0..5).map(|_| pl.entries[c.next(&pl, 1).unwrap()].media.clone()).collect();
        assert_eq!(got, ["a", "b", "c", "a", "b"]);
        assert_eq!(c.cycle, 1);
    }

    #[test]
    fn goes_on_after_the_last_item_when_entries_shift() {
        let take = |pl: &Playlist, c: &mut Cursor| pl.entries[c.next(pl, 1).unwrap()].media.clone();
        let mut pl = Playlist::new("p").with_media(&["e1", "e2", "e3", "e4", "e5", "e6"]);
        let mut c = Cursor::default();
        for _ in 0..3 {
            take(&pl, &mut c);
        }
        pl.entries.drain(..2);
        assert_eq!(take(&pl, &mut c), "e4");
        let mut pl = Playlist::new("p").with_media(&["a", "b", "c"]);
        let mut c = Cursor::default();
        take(&pl, &mut c);
        take(&pl, &mut c);
        pl.entries.insert(0, PlaylistEntry::new("new"));
        assert_eq!(take(&pl, &mut c), "c");
        assert_eq!(take(&pl, &mut c), "new");
    }

    #[test]
    fn no_loop_exhausts() {
        let mut pl = Playlist::new("p").with_media(&["a"]);
        pl.looped = false;
        let mut c = Cursor::default();
        assert!(c.next(&pl, 1).is_some());
        assert!(c.next(&pl, 1).is_none());
    }

    #[test]
    fn shuffle_keeps_pins_and_is_deterministic() {
        let mut pl = Playlist::new("p").with_media(&["a", "b", "c", "d", "e", "f"]);
        pl.shuffle = true;
        pl.entries[0].pinned = true;
        pl.entries[3].pinned = true;
        for cycle in 0..10 {
            let o = pl.order(42, cycle);
            assert_eq!(o.len(), 6);
            assert_eq!(o[0], 0);
            assert_eq!(o[3], 3);
            assert_eq!(o, pl.order(42, cycle));
        }
        let distinct: std::collections::HashSet<_> = (0..10).map(|c| pl.order(42, c)).collect();
        assert!(distinct.len() > 1, "cycles should reshuffle");
    }

    #[test]
    fn move_entries() {
        let mut pl = Playlist::new("p").with_media(&["a", "b", "c"]);
        assert!(pl.move_entry(0, 2));
        let ids: Vec<_> = pl.entries.iter().map(|e| e.media.as_str()).collect();
        assert_eq!(ids, ["b", "c", "a"]);
    }
}
