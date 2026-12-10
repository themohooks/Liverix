//! Smart playlists: library filters evaluated at every planning pass, so
//! new matching media joins the rotation without editing the playlist.

use serde::{Deserialize, Serialize};

use crate::history::PlayHistory;
use crate::media::{Library, MediaItem, MediaKind};
use crate::playlist::{Playlist, PlaylistEntry};
use crate::{Dur, WallTime, diff_ms};

/// Order of a smart playlist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SmartOrder {
    /// Shuffled every cycle (media weights are not used).
    #[default]
    Random,
    /// Recently added first.
    Newest,
    /// Oldest added first.
    Oldest,
    /// Longest not aired (never aired) first.
    LeastPlayed,
    /// By title.
    Title,
}

/// Which library media a smart playlist takes. Empty lists match anything.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SmartQuery {
    /// Media kinds; empty — programmes only.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<MediaKind>,
    /// Any of these categories.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
    /// At least one of these tags.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags_any: Vec<String>,
    /// All of these tags.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags_all: Vec<String>,
    /// Library folder, subfolders included.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// Words in the title (case ignored).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_duration: Option<Dur>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_duration: Option<Dur>,
    /// Added to the library within this period (unknown date — excluded).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub added_within: Option<Dur>,
    /// Not aired within this period.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclude_recent: Option<Dur>,
    pub order: SmartOrder,
    /// At most this many media (after ordering).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

fn same(a: &str, b: &str) -> bool {
    // Cyrillic too: «Кино» and «кино» are one category
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

fn in_folder(item: &str, folder: &str) -> bool {
    let f = folder.trim().trim_matches('/');
    f.is_empty() || item == f || item.strip_prefix(f).is_some_and(|rest| rest.starts_with('/'))
}

impl SmartQuery {
    /// Whether `m` passes the filters at `now`.
    pub fn matches(&self, m: &MediaItem, now: WallTime, hist: &dyn PlayHistory) -> bool {
        let kind_ok = if self.kinds.is_empty() { m.kind == MediaKind::Program } else { self.kinds.contains(&m.kind) };
        if !m.enabled || m.play_duration() <= 0 || !kind_ok {
            return false;
        }
        if !self.categories.is_empty() && !m.category.as_deref().is_some_and(|c| self.categories.iter().any(|x| same(x, c))) {
            return false;
        }
        let has = |t: &String| m.tags.iter().any(|x| same(x, t));
        if !self.tags_any.is_empty() && !self.tags_any.iter().any(has) {
            return false;
        }
        if !self.tags_all.iter().all(has) {
            return false;
        }
        if let Some(f) = &self.folder
            && !in_folder(&m.folder, f)
        {
            return false;
        }
        if let Some(text) = self.text.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            let title = m.title.to_lowercase();
            if !text.to_lowercase().split_whitespace().all(|w| title.contains(w)) {
                return false;
            }
        }
        let d = m.play_duration();
        if self.min_duration.is_some_and(|x| d < x.ms()) || self.max_duration.is_some_and(|x| d > x.ms()) {
            return false;
        }
        if let Some(w) = self.added_within
            && !m.added_at.is_some_and(|a| diff_ms(now, a) <= w.ms())
        {
            return false;
        }
        if let Some(w) = self.exclude_recent
            && hist.last_played(&m.id).is_some_and(|lp| diff_ms(now, lp) < w.ms())
        {
            return false;
        }
        true
    }

    /// Matching media in playlist order.
    pub fn select<'a>(&self, lib: &'a Library, now: WallTime, hist: &dyn PlayHistory) -> Vec<&'a MediaItem> {
        let mut out: Vec<&MediaItem> = lib.items.iter().filter(|m| self.matches(m, now, hist)).collect();
        // ids first: equal keys keep a stable, deterministic order
        out.sort_by(|a, b| a.id.cmp(&b.id));
        match self.order {
            SmartOrder::Random => {}
            SmartOrder::Newest => out.sort_by_key(|m| std::cmp::Reverse(m.added_at)),
            SmartOrder::Oldest => out.sort_by_key(|m| (m.added_at.is_none(), m.added_at)),
            SmartOrder::LeastPlayed => out.sort_by_key(|m| hist.last_played(&m.id)),
            SmartOrder::Title => out.sort_by_cached_key(|m| m.title.to_lowercase()),
        }
        if let Some(n) = self.limit.filter(|n| *n > 0) {
            out.truncate(n as usize);
        }
        out
    }
}

/// A smart playlist with its entries filled in; others are returned as is.
pub fn expand(pl: &Playlist, lib: &Library, now: WallTime, hist: &dyn PlayHistory) -> Playlist {
    let Some(q) = &pl.smart else { return pl.clone() };
    let mut out = pl.clone();
    out.entries = q.select(lib, now, hist).into_iter().map(|m| PlaylistEntry::new(m.id.clone())).collect();
    out.shuffle = q.order == SmartOrder::Random;
    out
}

/// All playlists with smart ones expanded.
pub fn expand_all(pls: &[Playlist], lib: &Library, now: WallTime, hist: &dyn PlayHistory) -> Vec<Playlist> {
    pls.iter().map(|p| expand(p, lib, now, hist)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::MemHistory;
    use crate::media::MediaItem;

    fn t(s: &str) -> WallTime {
        WallTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap()
    }

    fn lib() -> Library {
        let mut a = MediaItem::new("a", "a.mp4", MediaKind::Program, Dur::mins(30));
        a.category = Some("Кино".into());
        a.tags = vec!["комедия".into(), "семейное".into()];
        a.folder = "Фильмы/Комедии".into();
        a.added_at = Some(t("2026-12-01 10:00"));
        let mut b = MediaItem::new("b", "b.mp4", MediaKind::Program, Dur::mins(90));
        b.category = Some("кино".into());
        b.tags = vec!["драма".into()];
        b.folder = "Фильмы".into();
        b.added_at = Some(t("2026-11-01 10:00"));
        let mut c = MediaItem::new("c", "c.mp4", MediaKind::Program, Dur::mins(5));
        c.title = "Новости дня".into();
        let j = MediaItem::new("j", "j.mp4", MediaKind::Jingle, Dur::secs(10));
        Library::new(vec![a, b, c, j])
    }

    fn ids(v: &[&MediaItem]) -> Vec<String> {
        v.iter().map(|m| m.id.clone()).collect()
    }

    #[test]
    fn filters() {
        let lib = lib();
        let h = MemHistory::new();
        let now = t("2026-12-07 12:00");
        let q = |f: &dyn Fn(&mut SmartQuery)| {
            let mut q = SmartQuery { order: SmartOrder::Title, ..Default::default() };
            f(&mut q);
            ids(&q.select(&lib, now, &h))
        };
        assert_eq!(q(&|_| {}), ["a", "b", "c"], "programmes only by default");
        assert_eq!(q(&|q| q.kinds = vec![MediaKind::Jingle]), ["j"]);
        assert_eq!(q(&|q| q.categories = vec!["КИНО".into()]), ["a", "b"]);
        assert_eq!(q(&|q| q.tags_any = vec!["драма".into(), "комедия".into()]), ["a", "b"]);
        assert_eq!(q(&|q| q.tags_all = vec!["комедия".into(), "семейное".into()]), ["a"]);
        assert_eq!(q(&|q| q.folder = Some("Фильмы".into())), ["a", "b"]);
        assert_eq!(q(&|q| q.folder = Some("Фильмы/Комедии".into())), ["a"]);
        assert_eq!(q(&|q| q.text = Some("новости".into())), ["c"]);
        assert_eq!(q(&|q| q.min_duration = Some(Dur::mins(10))), ["a", "b"]);
        assert_eq!(q(&|q| q.max_duration = Some(Dur::mins(30))), ["a", "c"]);
        assert_eq!(q(&|q| q.added_within = Some(Dur::mins(60 * 24 * 10))), ["a"]);
    }

    #[test]
    fn ordering_limit_and_recent_plays() {
        let lib = lib();
        let mut h = MemHistory::new();
        h.record("a", t("2026-12-07 11:00"));
        h.record("b", t("2026-12-01 11:00"));
        let now = t("2026-12-07 12:00");
        let sel = |order, limit, recent| {
            let q = SmartQuery { order, limit, exclude_recent: recent, ..Default::default() };
            ids(&q.select(&lib, now, &h))
        };
        assert_eq!(sel(SmartOrder::Newest, None, None), ["a", "b", "c"]);
        assert_eq!(sel(SmartOrder::Oldest, None, None), ["b", "a", "c"], "unknown date last");
        assert_eq!(sel(SmartOrder::LeastPlayed, None, None), ["c", "b", "a"]);
        assert_eq!(sel(SmartOrder::LeastPlayed, Some(1), None), ["c"]);
        assert_eq!(sel(SmartOrder::Title, None, Some(Dur::mins(360))), ["b", "c"]);
    }

    #[test]
    fn expands_into_entries() {
        let lib = lib();
        let mut pl = Playlist::new("films").with_media(&["zzz"]);
        pl.smart = Some(SmartQuery { categories: vec!["кино".into()], order: SmartOrder::Newest, ..Default::default() });
        let out = expand(&pl, &lib, t("2026-12-07 12:00"), &MemHistory::new());
        assert_eq!(out.entries.iter().map(|e| e.media.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        assert!(!out.shuffle);
        let plain = Playlist::new("p").with_media(&["c"]);
        assert_eq!(expand(&plain, &lib, t("2026-12-07 12:00"), &MemHistory::new()), plain);
    }
}
