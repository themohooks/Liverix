//! Where a downloaded video came from (site, video id, page) and its
//! SponsorBlock segments (<https://wiki.sponsor.ajay.app/w/API_Docs>):
//! parts of a YouTube video marked by viewers as sponsor reads, intros,
//! reminders to subscribe …, which can be cut out of the file.

use serde::{Deserialize, Serialize};

use crate::{Ms, WallTime};

/// SponsorBlock categories with their Russian names, in the order shown.
pub const SPONSOR_CATEGORIES: &[(&str, &str)] = &[
    ("sponsor", "Спонсорская реклама"),
    ("selfpromo", "Самореклама"),
    ("interaction", "Призыв подписаться"),
    ("intro", "Заставка в начале"),
    ("outro", "Титры в конце"),
    ("preview", "Анонс / пересказ"),
    ("hook", "Зацепка"),
    ("music_offtopic", "Не музыка в клипе"),
    ("filler", "Отступление"),
    ("poi_highlight", "Главный момент"),
    ("exclusive_access", "Эксклюзивный доступ"),
];

/// Categories offered for cutting by default (the obvious ones).
pub const SPONSOR_DEFAULT_CUT: &[&str] = &["sponsor", "selfpromo", "interaction"];

/// Russian name of a category (the id when unknown).
pub fn category_name(id: &str) -> &str {
    SPONSOR_CATEGORIES.iter().find(|(c, _)| *c == id).map(|(_, n)| *n).unwrap_or(id)
}

/// One marked part of the original video.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SponsorSegment {
    #[serde(default)]
    pub uuid: String,
    pub category: String,
    /// `skip`, `mute`, `full` (the whole video is about it), `poi`, `chapter`.
    #[serde(default = "skip")]
    pub action: String,
    /// Times of the original video (before anything was cut).
    pub start_ms: Ms,
    pub end_ms: Ms,
    /// Already cut out of the library file.
    #[serde(default, skip_serializing_if = "is_false")]
    pub removed: bool,
}

fn skip() -> String {
    "skip".into()
}
fn is_false(b: &bool) -> bool {
    !*b
}

impl SponsorSegment {
    /// A part of the video that can be removed (not a point or a label for
    /// the whole video).
    pub fn cuttable(&self) -> bool {
        matches!(self.action.as_str(), "skip" | "mute") && self.end_ms - self.start_ms >= 200
    }
}

/// What SponsorBlock knew about the video when asked.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sponsor {
    pub fetched_at: WallTime,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub segments: Vec<SponsorSegment>,
    /// Other parts of the original video no longer in the library file
    /// (trimmed or cut in the editor), `[start, end]` ms of the original.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gone: Vec<[Ms; 2]>,
}

impl Sponsor {
    pub fn new(fetched_at: WallTime, segments: Vec<SponsorSegment>) -> Self {
        Sponsor { fetched_at, segments, gone: Vec::new() }
    }

    /// Segments still in the file that can be cut.
    pub fn cuttable(&self) -> impl Iterator<Item = &SponsorSegment> {
        self.segments.iter().filter(|s| s.cuttable() && !s.removed)
    }

    /// Parts of the original video missing from the library file, merged.
    fn missing(&self) -> Vec<(Ms, Ms)> {
        let mut v: Vec<(Ms, Ms)> = self.segments.iter().filter(|s| s.removed).map(|s| (s.start_ms, s.end_ms)).collect();
        v.extend(self.gone.iter().map(|[a, b]| (*a, *b)));
        merged(&v, Ms::MAX)
    }

    /// Where time `t` of the original video is in the library file, after
    /// everything already removed.
    pub fn file_time(&self, t: Ms) -> Ms {
        let gone: Ms = self.missing().iter().map(|(a, b)| (t.min(*b) - *a).max(0)).sum();
        t - gone
    }

    /// Where time `f` of the library file was in the original video.
    pub fn original_time(&self, f: Ms) -> Ms {
        let mut t = f;
        for (a, b) in self.missing() {
            if a <= t {
                t += b - a;
            } else {
                break;
            }
        }
        t
    }

    /// Times in the library file of segment `s`; `None` when it is gone.
    pub fn file_range(&self, s: &SponsorSegment) -> Option<(Ms, Ms)> {
        let (a, b) = (self.file_time(s.start_ms), self.file_time(s.end_ms));
        (!s.removed && b - a >= 40).then_some((a, b))
    }

    /// The parts `cuts` (times of the library file as it was) were removed
    /// from it: remember them, and mark the segments now (nearly) all gone.
    pub fn removed_from_file(&mut self, cuts: &[(Ms, Ms)]) {
        let orig: Vec<(Ms, Ms)> = merged(cuts, Ms::MAX)
            .iter()
            // the end of a cut is the first kept frame
            .map(|(a, b)| (self.original_time(*a), self.original_time((*b - 1).max(*a)) + 1))
            .collect();
        let mut all: Vec<(Ms, Ms)> = self.gone.iter().map(|[a, b]| (*a, *b)).collect();
        all.extend(orig);
        let all = merged(&all, Ms::MAX);
        self.gone = all.iter().map(|(a, b)| [*a, *b]).collect();
        let all = self.missing();
        for s in &mut self.segments {
            let len = s.end_ms - s.start_ms;
            let covered: Ms = all.iter().map(|(a, b)| (s.end_ms.min(*b) - s.start_ms.max(*a)).max(0)).sum();
            if len > 0 && covered * 10 >= len * 9 {
                s.removed = true;
            }
        }
    }

    /// Take a fresh answer, keeping the marks of what was already cut.
    pub fn refreshed(&self, fetched_at: WallTime, mut segments: Vec<SponsorSegment>) -> Sponsor {
        for s in &mut segments {
            s.removed = self.segments.iter().any(|o| o.removed && (o.uuid == s.uuid || (o.start_ms, o.end_ms) == (s.start_ms, s.end_ms)));
        }
        // a cut segment the database no longer has is still gone from the file
        for o in self.segments.iter().filter(|o| o.removed) {
            if !segments.iter().any(|s| s.uuid == o.uuid || (s.start_ms, s.end_ms) == (o.start_ms, o.end_ms)) {
                segments.push(o.clone());
            }
        }
        segments.sort_by_key(|s| s.start_ms);
        Sponsor { fetched_at, segments, gone: self.gone.clone() }
    }
}

/// The page a library item was downloaded from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WebSource {
    /// yt-dlp's extractor (`Youtube`, `TikTok`, `Vimeo` …).
    #[serde(default)]
    pub site: String,
    /// The video's id on the site (YouTube: the 11 characters of `?v=`).
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    /// SponsorBlock segments; `None` = not asked yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sponsor: Option<Sponsor>,
}

impl WebSource {
    pub fn is_youtube(&self) -> bool {
        self.site.eq_ignore_ascii_case("youtube") && is_youtube_id(&self.id)
    }

    /// From a page address alone (items downloaded before ids were kept).
    pub fn from_url(url: &str) -> Option<WebSource> {
        youtube_id(url).map(|id| WebSource { site: "Youtube".into(), id, url: url.to_string(), sponsor: None })
    }
}

/// An 11-character YouTube video id.
pub fn is_youtube_id(id: &str) -> bool {
    id.len() == 11 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The video id of a YouTube address (`watch?v=`, `youtu.be/`, `shorts/`,
/// `embed/`, `live/`).
pub fn youtube_id(url: &str) -> Option<String> {
    let u = url.trim();
    let rest = u.split_once("://").map(|x| x.1).unwrap_or(u);
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.to_ascii_lowercase();
    let host = host.trim_start_matches("www.").trim_start_matches("m.").trim_start_matches("music.");
    let id = match host {
        "youtu.be" => path.split(['?', '#', '/']).next().map(str::to_string),
        "youtube.com" | "youtube-nocookie.com" => {
            let (p, query) = path.split_once('?').unwrap_or((path, ""));
            if p == "watch" || p.starts_with("watch") {
                query.split(['&', '#']).find_map(|kv| kv.strip_prefix("v=")).map(str::to_string)
            } else {
                ["shorts/", "embed/", "live/", "v/"]
                    .iter()
                    .find_map(|pre| p.strip_prefix(pre))
                    .and_then(|r| r.split(['?', '#', '/']).next())
                    .map(str::to_string)
            }
        }
        _ => None,
    }?;
    is_youtube_id(&id).then_some(id)
}

/// Kept time after removing `cuts` (sorted or not, may overlap) from a
/// file of `duration` ms.
pub fn kept_duration(duration: Ms, cuts: &[(Ms, Ms)]) -> Ms {
    duration - merged(cuts, duration).iter().map(|(a, b)| b - a).sum::<Ms>()
}

/// `cuts` clamped to `0…duration`, sorted and merged.
pub fn merged(cuts: &[(Ms, Ms)], duration: Ms) -> Vec<(Ms, Ms)> {
    let mut v: Vec<(Ms, Ms)> =
        cuts.iter().map(|(a, b)| ((*a).clamp(0, duration), (*b).clamp(0, duration))).filter(|(a, b)| b > a).collect();
    v.sort_unstable();
    let mut out: Vec<(Ms, Ms)> = Vec::new();
    for (a, b) in v {
        match out.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn youtube_addresses() {
        let id = Some("dQw4w9WgXcQ".to_string());
        assert_eq!(youtube_id("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=10"), id);
        assert_eq!(youtube_id("https://youtu.be/dQw4w9WgXcQ?si=x"), id);
        assert_eq!(youtube_id("https://m.youtube.com/shorts/dQw4w9WgXcQ"), id);
        assert_eq!(youtube_id("youtube.com/embed/dQw4w9WgXcQ"), id);
        assert_eq!(youtube_id("https://www.youtube.com/watch?feature=a&v=dQw4w9WgXcQ"), id);
        assert_eq!(youtube_id("https://vimeo.com/123"), None);
        assert_eq!(youtube_id("https://www.youtube.com/watch?v=short"), None);
        assert!(WebSource::from_url("https://youtu.be/dQw4w9WgXcQ").unwrap().is_youtube());
    }

    fn seg(uuid: &str, a: Ms, b: Ms) -> SponsorSegment {
        SponsorSegment { uuid: uuid.into(), category: "sponsor".into(), action: "skip".into(), start_ms: a, end_ms: b, removed: false }
    }

    #[test]
    fn refresh_keeps_cut_marks() {
        let t = WallTime::default();
        let mut old = seg("a", 1_000, 5_000);
        old.removed = true;
        let gone = SponsorSegment { removed: true, ..seg("z", 9_000, 9_500) };
        let s = Sponsor::new(t, vec![old, gone]);
        let r = s.refreshed(t, vec![seg("a", 1_000, 5_000), seg("b", 20_000, 30_000)]);
        assert_eq!(r.segments.len(), 3);
        assert!(r.segments[0].removed && r.segments[1].removed && !r.segments[2].removed);
        assert_eq!(r.cuttable().count(), 1);
    }

    #[test]
    fn times_after_earlier_cuts() {
        let t = WallTime::default();
        let done = SponsorSegment { removed: true, ..seg("a", 10_000, 20_000) };
        let mut s = Sponsor::new(t, vec![done, seg("b", 30_000, 40_000), seg("c", 90_000, 100_000)]);
        assert_eq!(s.file_time(5_000), 5_000);
        assert_eq!(s.file_time(15_000), 10_000);
        assert_eq!(s.file_time(30_000), 20_000);
        assert_eq!(s.original_time(20_000), 30_000);
        assert_eq!(s.file_range(&s.segments[1].clone()), Some((20_000, 30_000)));
        assert_eq!(s.file_range(&s.segments[0].clone()), None);
        // the editor trimmed the first 5 s of the file and cut "b"
        s.removed_from_file(&[(0, 5_000), (20_000, 30_000)]);
        assert!(s.segments[1].removed && !s.segments[2].removed);
        assert_eq!(s.gone, vec![[0, 5_000], [30_000, 40_000]]);
        // "c" now starts 25 s earlier in the file
        assert_eq!(s.file_range(&s.segments[2].clone()), Some((65_000, 75_000)));
    }

    #[test]
    fn merging_cuts() {
        assert_eq!(merged(&[(5, 10), (0, 2), (8, 12), (50, 60)], 55), vec![(0, 2), (5, 12), (50, 55)]);
        assert_eq!(kept_duration(100, &[(10, 20), (15, 30)]), 80);
    }
}
