//! Standalone videos of a channel (`videos.json`): a playlist put together
//! into one file with the screen graphics drawn over it. A video plays the
//! playlist once; the channel's rules (jingles, ads, promos, scenes…)
//! insert into it as they do on air when the video asks for them.

use std::borrow::Cow;
use std::collections::HashSet;

use chrono::NaiveTime;
use serde::{Deserialize, Serialize};

use crate::config::VideoFormat;
use crate::graphics::GraphicsConfig;
use crate::history::MemHistory;
use crate::media::MediaKind;
use crate::planner::{PlanInput, PlanMode, plan_video};
use crate::project::ChannelData;
use crate::rules::RuleSet;
use crate::rundown::{Origin, PlanWarning, Rundown, WarningKind};
use crate::schedule::{Block, BlockSource};
use crate::{CoreError, Result, WallTime};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Container {
    #[default]
    Mp4,
    Mkv,
    Mov,
}

impl Container {
    pub const ALL: [Container; 3] = [Container::Mp4, Container::Mkv, Container::Mov];

    pub fn extension(self) -> &'static str {
        match self {
            Container::Mp4 => "mp4",
            Container::Mkv => "mkv",
            Container::Mov => "mov",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoCodec {
    #[default]
    H264,
    H265,
}

impl VideoCodec {
    pub const ALL: [VideoCodec; 2] = [VideoCodec::H264, VideoCodec::H265];
}

/// What encodes the picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Device {
    #[default]
    Cpu,
    /// Whatever graphics card there is; the processor when none can.
    Gpu,
}

impl Device {
    pub const ALL: [Device; 2] = [Device::Cpu, Device::Gpu];
}

/// File format of an exported video.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportFormat {
    pub container: Container,
    pub codec: VideoCodec,
    pub device: Device,
    /// Frame size and rate; 0: as the channel's.
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    /// Quality: less is better (and bigger), 0-51.
    pub crf: u32,
    /// x264/x265 preset (`veryfast`, `medium`…); a graphics card takes the
    /// nearest of its own.
    pub preset: String,
    pub audio_bitrate: String,
}

impl Default for ExportFormat {
    fn default() -> Self {
        ExportFormat {
            container: Container::Mp4,
            codec: VideoCodec::H264,
            device: Device::Cpu,
            width: 0,
            height: 0,
            fps: 0.0,
            crf: 20,
            preset: "veryfast".into(),
            audio_bitrate: "192k".into(),
        }
    }
}

pub const PRESETS: [&str; 9] = ["ultrafast", "superfast", "veryfast", "faster", "fast", "medium", "slow", "slower", "veryslow"];

impl ExportFormat {
    /// The channel's frame with this format's size and rate.
    pub fn frame(&self, channel: &VideoFormat) -> VideoFormat {
        let mut v = channel.clone();
        if self.width > 0 && self.height > 0 {
            (v.width, v.height) = (self.width, self.height);
        }
        if self.fps > 0.0 {
            v.fps = self.fps;
        }
        // yuv420p takes even sizes only
        v.width &= !1;
        v.height &= !1;
        v
    }

    pub fn check(&self) -> Result<()> {
        let bad = |m: String| Err(CoreError::Invalid(m));
        if (self.width == 0) != (self.height == 0) {
            return bad("video format: set both width and height, or neither".into());
        }
        if self.width != 0 && (!(16..=7680).contains(&self.width) || !(16..=7680).contains(&self.height)) {
            return bad(format!("video format: frame size {}x{} is out of range (16-7680)", self.width, self.height));
        }
        if !self.fps.is_finite() || self.fps != 0.0 && !(1.0..=120.0).contains(&self.fps) {
            return bad(format!("video format: frame rate {} is out of range (1-120)", self.fps));
        }
        if self.crf > 51 {
            return bad(format!("video format: quality {} is out of range (0-51)", self.crf));
        }
        if !PRESETS.contains(&self.preset.as_str()) {
            return bad(format!("video format: unknown preset '{}'", self.preset));
        }
        let digits = self.audio_bitrate.strip_suffix('k').unwrap_or(&self.audio_bitrate);
        if digits.is_empty() || digits.len() > 6 || !digits.chars().all(|c| c.is_ascii_digit()) {
            return bad(format!("video format: bad audio bitrate '{}'", self.audio_bitrate));
        }
        Ok(())
    }
}

/// A saved video of a channel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VideoProject {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub playlist: String,
    /// Time of day the video begins at, for clocks and rules by time;
    /// none: the moment it is rendered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<NaiveTime>,
    /// Insert by the channel's rules, as on air: jingles, ad breaks,
    /// promos, clips and scenes. Off: only what the playlist lists.
    #[serde(default)]
    pub channel_rules: bool,
    /// Channel insertion rules switched off in this video.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_rules: Vec<String>,
    /// Block of the grid the video airs as: rules (of graphics too) bound
    /// to it work, its category, intro and outro apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block: Option<String>,
    /// Draw the channel's graphics by the channel's rules.
    #[serde(default = "yes")]
    pub channel_graphics: bool,
    /// Channel graphics rules switched off in this video.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hidden_rules: Vec<String>,
    /// Graphics profile the rules see; none: the channel's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// The video's own elements and rules, over the channel's.
    #[serde(default)]
    pub graphics: GraphicsConfig,
    #[serde(default)]
    pub format: ExportFormat,
    /// Add the finished file to the media library.
    #[serde(default)]
    pub to_library: bool,
}

fn yes() -> bool {
    true
}

impl VideoProject {
    pub fn new(id: impl Into<String>, playlist: impl Into<String>) -> Self {
        let id = id.into();
        VideoProject {
            name: id.clone(),
            id,
            playlist: playlist.into(),
            start: None,
            channel_rules: false,
            skipped_rules: vec![],
            block: None,
            channel_graphics: true,
            hidden_rules: vec![],
            profile: None,
            graphics: GraphicsConfig::default(),
            format: ExportFormat::default(),
            to_library: false,
        }
    }

    pub fn check(&self) -> Result<()> {
        if !crate::playlist::valid_id(&self.id) {
            return Err(CoreError::Invalid(format!("video id '{}': use latin letters, digits, '-' and '_'", self.id)));
        }
        self.format.check()
    }

    /// When the video begins on its own clock.
    pub fn start_at(&self, now: WallTime) -> WallTime {
        self.start.map_or(now, |t| now.date().and_time(t))
    }

    /// What to draw: the channel's graphics as this video takes them, with
    /// its own on top.
    pub fn graphics(&self, channel: &GraphicsConfig) -> GraphicsConfig {
        channel.with_video(&self.id, &self.graphics, self.channel_graphics, &self.hidden_rules)
    }

    /// The rules this video goes by: the channel's without those switched
    /// off here, or only the fades.
    fn rules(&self, channel: &RuleSet) -> RuleSet {
        if !self.channel_rules {
            return RuleSet { transitions: channel.transitions.clone(), ..Default::default() };
        }
        let mut rules = channel.clone();
        rules.rules.retain(|r| !self.skipped_rules.contains(&r.id));
        rules
    }

    /// What the playlist airs as: the chosen programme of the grid with the
    /// playlist in place of its contents, or just the playlist.
    fn as_block(&self, data: &ChannelData) -> Option<Block> {
        let source = BlockSource::Playlist { playlist: self.playlist.clone(), restart: true };
        let Some(id) = &self.block else { return Some(Block::new("main", None, source)) };
        let of_grid = data.schedules.find_block(id)?;
        let edge = |id: &Option<String>| id.clone().filter(|_| self.channel_rules);
        Some(Block {
            title: of_grid.title.clone(),
            category: of_grid.category.clone(),
            meta: of_grid.meta.clone(),
            intro: edge(&of_grid.intro),
            outro: edge(&of_grid.outro),
            ..Block::new(id, None, source)
        })
    }

    /// The items of the video, back to back from `start`: the playlist once
    /// and, when the video takes them, the insertions by the channel's
    /// rules, as if the channel went on air with it and off air after it.
    /// The history of the air neither matters nor changes.
    pub fn plan(&self, data: &ChannelData, start: WallTime) -> Result<Rundown> {
        let source = data.playlist(&self.playlist).ok_or_else(|| CoreError::NotFound(format!("playlist '{}'", self.playlist)))?;
        let mut playlist = source.clone();
        playlist.looped = false;
        let rules = self.rules(&data.rules);
        let mut warnings = Vec::new();
        let mut warn = |kind, message| warnings.push(PlanWarning { kind, at: None, message });
        let block = self.as_block(data).unwrap_or_else(|| {
            let id = self.block.as_deref().unwrap_or_default();
            warn(WarningKind::Config, format!("the grid has no block '{id}': the video goes without it"));
            Block::new("main", None, BlockSource::Playlist { playlist: self.playlist.clone(), restart: true })
        });
        // a live stream cannot be played into a file: planned as if it were
        // not there, so that rules by the clock count without it
        let mut library = Cow::Borrowed(&data.library);
        if data.library.items.iter().any(|m| m.kind == MediaKind::Stream) {
            let listed = playlist.entries.iter().filter(|e| !e.disabled).map(|e| e.media.as_str());
            let mut seen = HashSet::new();
            for m in listed.chain(rules.media()).filter(|id| seen.insert(*id)).filter_map(|id| data.library.get(id)) {
                if m.kind == MediaKind::Stream && m.enabled {
                    let title = if m.title.is_empty() { &m.id } else { &m.title };
                    warn(WarningKind::Dropped, format!("'{title}' is a live stream: it cannot be part of a video"));
                }
            }
            library.to_mut().items.retain(|m| m.kind != MediaKind::Stream);
            library.to_mut().reindex();
            playlist.entries.retain(|e| data.library.get(&e.media).is_none_or(|m| m.kind != MediaKind::Stream));
        }
        let input = PlanInput {
            library: &library,
            playlists: std::slice::from_ref(&playlist),
            schedules: &data.schedules,
            rules: &rules,
            history: &MemHistory::new(),
            mode: &PlanMode::Grid,
            seed: 0,
            force_schedule: None,
        };
        // a playlist that does not loop ends by itself, long before this
        let mut r = plan_video(&input, &block, start, start + chrono::Duration::days(365));
        if !r.items.iter().any(|i| i.origin == Origin::Main) {
            return Err(CoreError::Invalid(format!("playlist '{}' has nothing to play", self.playlist)));
        }
        r.warnings.extend(warnings);
        for i in &mut r.items {
            i.block_title = Some(if self.name.is_empty() { &self.id } else { &self.name }.clone());
        }
        Ok(r)
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Write;

    use super::*;
    use crate::config::ChannelConfig;
    use crate::graphics::{Element, GraphicRule};
    use crate::media::{Library, MediaItem};
    use crate::playlist::Playlist;
    use crate::{Dur, add_ms};

    fn start() -> WallTime {
        chrono::NaiveDate::from_ymd_opt(2026, 10, 21).unwrap().and_hms_opt(10, 0, 0).unwrap()
    }

    fn clip(id: &str, secs: i64) -> MediaItem {
        MediaItem::new(id, format!("media/{id}.mp4"), MediaKind::Program, Dur::secs(secs))
    }

    fn data() -> ChannelData {
        let mut d = ChannelData::new("x".into(), ChannelConfig::new("a"));
        let mut jingle = clip("j", 5);
        jingle.kind = MediaKind::Jingle;
        d.library = Library::new(vec![clip("a", 60), clip("b", 30), clip("c", 90), jingle]);
        d.playlists = vec![Playlist::new("main").with_media(&["a", "b", "c"])];
        d
    }

    fn ids(r: &Rundown) -> Vec<&str> {
        r.items.iter().map(|i| i.media.as_str()).collect()
    }

    #[test]
    fn plays_the_playlist_once_back_to_back() {
        let r = VideoProject::new("v", "main").plan(&data(), start()).unwrap();
        assert_eq!(ids(&r), ["a", "b", "c"]);
        assert_eq!(r.items[2].start, add_ms(start(), 90_000));
        assert_eq!(r.end(), Some(add_ms(start(), 180_000)));
    }

    #[test]
    fn the_block_is_the_video_itself() {
        let mut v = VideoProject::new("v", "main");
        v.name = "Лучшее".into();
        let r = v.plan(&data(), start()).unwrap();
        assert!(r.items.iter().all(|i| i.block_title.as_deref() == Some("Лучшее")));
    }

    #[test]
    fn insertions_stay_out_unless_asked_for_but_fades_do_not() {
        let mut d = data();
        d.rules = toml::from_str(
            r#"
            [transitions]
            fade = "1s"
            [[rules]]
            id = "j"
            trigger = { type = "every_n_items", n = 1 }
            action = { type = "jingle", items = ["j"] }
            "#,
        )
        .unwrap();
        assert_eq!(d.rules.rules.len(), 1);
        let r = VideoProject::new("v", "main").plan(&d, start()).unwrap();
        assert_eq!(ids(&r), ["a", "b", "c"]);
        assert_eq!(r.items[0].fade_in_ms, 1000);
        let r = with_rules().plan(&d, start()).unwrap();
        assert_eq!(ids(&r), ["a", "j", "b", "j", "c", "j"]);
        assert!(r.items.iter().all(|i| i.block_title.as_deref() == Some("v")));
        assert_eq!(r.end(), Some(add_ms(start(), 195_000)));
        let v = VideoProject { skipped_rules: vec!["j".into()], ..with_rules() };
        assert_eq!(ids(&v.plan(&d, start()).unwrap()), ["a", "b", "c"]);
    }

    fn with_rules() -> VideoProject {
        VideoProject { channel_rules: true, ..VideoProject::new("v", "main") }
    }

    /// `d` with a clip of its own for every rule: `(id, trigger, more)`. Not
    /// jingle rules: of those only one airs between two programmes.
    fn inserts(d: &mut ChannelData, rules: &[(&str, &str, &str)]) {
        let mut set = String::new();
        for (id, trigger, more) in rules {
            let mut j = clip(id, 5);
            j.kind = MediaKind::Jingle;
            d.library.items.push(j);
            let _ = writeln!(
                set,
                "[[rules]]\nid = \"{id}\"\ntrigger = {{ {trigger} }}\naction = {{ type = \"media\", items = [\"{id}\"] }}\n{more}"
            );
        }
        d.library.reindex();
        d.rules = toml::from_str(&set).unwrap();
    }

    #[test]
    fn every_trigger_works() {
        let mut d = data();
        d.library.items[1].category = Some("news".into());
        inserts(
            &mut d,
            &[
                ("every-two", r#"type = "every_n_items", n = 2"#, ""),
                ("minutes", r#"type = "every_minutes", minutes = 2.5"#, ""),
                ("open", r#"type = "block_start""#, ""),
                ("close", r#"type = "block_end""#, ""),
                ("between", r#"type = "between_blocks""#, ""),
                ("after-news", r#"type = "after_category", category = "news""#, ""),
                ("before-news", r#"type = "before_category", category = "news""#, ""),
                ("after-a", r#"type = "after_media", items = ["a"]"#, ""),
                ("after-list", r#"type = "after_playlist", playlist = "main""#, ""),
                ("on-time", r#"type = "at_times", times = ["10:01:00"]"#, "priority = 9"),
                ("on-air", r#"type = "broadcast_start""#, ""),
                ("off-air", r#"type = "broadcast_end""#, ""),
            ],
        );
        let r = with_rules().plan(&d, start()).unwrap();
        let want = [
            "on-air",
            "open",
            "a",
            "on-time",
            "after-a",
            "before-news",
            "b",
            "every-two",
            "after-news",
            "c",
            "minutes",
            "after-list",
            "close",
            "between",
            "off-air",
        ];
        assert_eq!(ids(&r), want);
        assert!(r.items.windows(2).all(|w| w[0].end() == w[1].start));
        assert_eq!(r.items[0].start, start());
    }

    #[test]
    fn a_rule_by_the_hour_cuts_the_clip_on_time() {
        let mut d = data();
        inserts(&mut d, &[("hour", r#"type = "hourly", minute = 1, second = 10"#, "time_conflict = \"truncate\"")]);
        let r = with_rules().plan(&d, start()).unwrap();
        assert_eq!(ids(&r), ["a", "b", "hour", "c"]);
        assert_eq!((r.items[1].duration_ms, r.items[2].start), (10_000, add_ms(start(), 70_000)));
    }

    #[test]
    fn conditions_see_the_playlist_the_clock_and_the_chosen_block() {
        let mut d = data();
        let mut morning = Block::new("morning", None, BlockSource::Media { items: vec![] });
        morning.title = "Утро".into();
        morning.category = Some("show".into());
        morning.rules = false;
        morning.max_items = Some(1);
        (morning.intro, morning.outro) = (Some("j".into()), Some("j".into()));
        d.schedules = grid(vec![morning]);
        let t = r#"type = "after_media", items = ["a"]"#;
        inserts(
            &mut d,
            &[
                ("here", t, r#"conditions = { playlists = ["main"] }"#),
                ("elsewhere", t, r#"conditions = { playlists = ["other"] }"#),
                ("early", t, r#"conditions = { from = "06:00:00", to = "11:00:00" }"#),
                ("late", t, r#"conditions = { from = "20:00:00", to = "23:00:00" }"#),
                ("wednesday", t, "conditions = { weekdays = [3] }"),
                ("morning-only", t, r#"conditions = { blocks = ["morning"] }"#),
                ("shows", t, r#"conditions = { categories = ["show"] }"#),
            ],
        );
        let mut v = with_rules();
        assert_eq!(ids(&v.plan(&d, start()).unwrap()), ["a", "here", "early", "wednesday", "b", "c"]);
        v.block = Some("morning".into());
        let r = v.plan(&d, start()).unwrap();
        assert_eq!(ids(&r), ["j", "a", "here", "early", "wednesday", "morning-only", "shows", "b", "c", "j"]);
        assert_eq!((r.items[1].block.as_deref(), r.items[1].block_title.as_deref()), (Some("morning"), Some("v")));
        // without the rules it is still that block, for the graphics
        v.channel_rules = false;
        let r = v.plan(&d, start()).unwrap();
        assert_eq!(ids(&r), ["a", "b", "c"]);
        assert_eq!(r.items[0].block.as_deref(), Some("morning"));
        v.block = Some("gone".into());
        let r = v.plan(&d, start()).unwrap();
        assert_eq!(ids(&r), ["a", "b", "c"]);
        assert!(r.warnings.iter().any(|w| w.message.contains("no block 'gone'")), "{:?}", r.warnings);
    }

    fn grid(blocks: Vec<Block>) -> crate::schedule::ScheduleSet {
        let mut s: crate::schedule::ScheduleSet = toml::from_str(
            r#"
            [[schedules]]
            id = "s"
            [[schedules.templates]]
            id = "day"
            [schedules.week]
            mon = "day"
            tue = "day"
            wed = "day"
            thu = "day"
            fri = "day"
            sat = "day"
            sun = "day"
            "#,
        )
        .unwrap();
        s.schedules[0].templates[0].blocks = blocks;
        s
    }

    /// Ads with their limits, promos of what the grid has ahead, a scene
    /// that ends when the next programme begins.
    #[test]
    fn ads_promos_and_scenes_as_on_air() {
        let mut d = data();
        for (id, kind) in [("ad1", MediaKind::Ad), ("ad2", MediaKind::Ad), ("p-film", MediaKind::Promo), ("p-gone", MediaKind::Promo)] {
            d.library.items.push(MediaItem { kind, ..clip(id, 10) });
        }
        let n = d.library.items.len();
        let of = |b: &str| Some(crate::media::PromoTarget { block: Some(b.into()), ..Default::default() });
        d.library.items[n - 2].promo = of("film");
        d.library.items[n - 1].promo = of("gone");
        d.library.items.push(MediaItem::scene("wait", MediaKind::Program, Dur::secs(10), Default::default()));
        d.library.reindex();
        let film = Block::new("film", NaiveTime::from_hms_opt(10, 10, 0), BlockSource::Media { items: vec!["a".into()] });
        d.schedules = grid(vec![film]);
        d.rules = toml::from_str(
            r#"
            [ads]
            max_per_day = 1
            [[ad_breaks]]
            id = "brk"
            duration = "30s"
            [[rules]]
            id = "ads"
            trigger = { type = "every_n_items", n = 1 }
            action = { type = "ad_break", ad_break = "brk" }
            [[rules]]
            id = "promos"
            trigger = { type = "after_media", items = ["b"] }
            action = { type = "promos", count = 2 }
            [[rules]]
            id = "wait"
            trigger = { type = "block_end" }
            action = { type = "scene", items = ["wait"], until = { type = "next_fixed" } }
            "#,
        )
        .unwrap();
        let r = with_rules().plan(&d, start()).unwrap();
        // the break is not padded with an empty picture
        assert_eq!(ids(&r), ["a", "ad1", "ad2", "b", "p-film", "c", "wait"]);
        assert_eq!(r.end(), Some(add_ms(start(), 600_000)), "the scene lasts until 10:10");
    }

    #[test]
    fn random_choices_do_not_depend_on_when_it_is_made() {
        let mut d = data();
        d.playlists[0] = Playlist::new("main").with_media(&["a"; 30]);
        for i in 0..5 {
            d.library.items.push(MediaItem { kind: MediaKind::Jingle, ..clip(&format!("j{i}"), 5) });
        }
        d.library.reindex();
        d.rules = toml::from_str(
            r#"
            [[rules]]
            id = "r"
            trigger = { type = "every_n_items", n = 1 }
            action = { type = "jingle" }
            select = "random"
            probability = 0.5
            "#,
        )
        .unwrap();
        let v = with_rules();
        let r = v.plan(&d, start()).unwrap();
        assert!((31..60).contains(&r.items.len()), "{}", r.items.len());
        assert_eq!(ids(&r), ids(&v.plan(&d, add_ms(start(), 12_345)).unwrap()));
    }

    #[test]
    fn a_stream_does_not_get_in_by_a_rule() {
        let mut d = data();
        d.library.items.push(MediaItem { kind: MediaKind::Stream, ..clip("live", 600) });
        inserts(&mut d, &[("j2", r#"type = "at_times", times = ["10:01:00"]"#, "")]);
        d.rules.rules[0].action = crate::rules::InsertAction::Media { items: vec!["live".into()] };
        let r = with_rules().plan(&d, start()).unwrap();
        assert_eq!(ids(&r), ["a", "b", "c"]);
        assert!(r.warnings.iter().any(|w| w.message.contains("live stream")), "{:?}", r.warnings);
    }

    #[test]
    fn insertions_alone_do_not_make_a_video() {
        let mut d = data();
        d.playlists[0].entries.clear();
        inserts(&mut d, &[("open", r#"type = "block_start""#, "")]);
        assert!(with_rules().plan(&d, start()).is_err());
    }

    #[test]
    fn videos_saved_before_insertions_stay_without_them() {
        let v: VideoProject = serde_json::from_str(r#"{"id":"v","name":"v","playlist":"main"}"#).unwrap();
        assert_eq!(v, VideoProject::new("v", "main"));
    }

    #[test]
    fn skips_disabled_entries_and_streams() {
        let mut d = data();
        d.playlists[0].entries[1].disabled = true;
        let mut live = clip("live", 600);
        live.kind = MediaKind::Stream;
        d.library.items.push(live);
        d.library.reindex();
        d.playlists[0] = d.playlists[0].clone().with_media(&["live", "b"]);
        let r = VideoProject::new("v", "main").plan(&d, start()).unwrap();
        assert_eq!(ids(&r), ["a", "c", "b"]);
        assert_eq!(r.items[2].start, add_ms(start(), 150_000), "no hole where the stream was");
        assert!(r.warnings.iter().any(|w| w.message.contains("live stream")), "{:?}", r.warnings);
    }

    #[test]
    fn smart_playlist_is_filled_from_the_library() {
        let mut d = data();
        let mut p = Playlist::new("main");
        p.smart = Some(crate::smart::SmartQuery { order: crate::smart::SmartOrder::Title, ..Default::default() });
        d.playlists = vec![p];
        assert_eq!(ids(&VideoProject::new("v", "main").plan(&d, start()).unwrap()), ["a", "b", "c"]);
    }

    #[test]
    fn nothing_to_play_is_an_error() {
        let mut d = data();
        assert!(VideoProject::new("v", "nope").plan(&d, start()).is_err());
        d.playlists[0].entries.clear();
        assert!(VideoProject::new("v", "main").plan(&d, start()).is_err());
    }

    #[test]
    fn graphics_of_the_channel_and_own() {
        let channel: GraphicsConfig = toml::from_str(CHANNEL_GFX).unwrap();
        let own: GraphicsConfig = toml::from_str(OWN_GFX).unwrap();
        let rules = |g: &GraphicsConfig| g.rules.iter().map(|r: &GraphicRule| r.id.clone()).collect::<Vec<_>>();
        let mut v = VideoProject::new("v", "main");
        v.graphics = own;
        assert_eq!(rules(&v.graphics(&channel)), ["logo", "clock", "video:v/logo"]);
        v.hidden_rules = vec!["clock".into()];
        let g = v.graphics(&channel);
        assert_eq!(rules(&g), ["logo", "video:v/logo"]);
        assert_eq!(g.rules[1].element, "video:v/logo");
        assert!(g.elements.iter().any(|e: &Element| e.id == "video:v/logo"));
        v.channel_graphics = false;
        assert_eq!(rules(&v.graphics(&channel)), ["video:v/logo"]);
    }

    const CHANNEL_GFX: &str = r#"
        [[elements]]
        id = "logo"
        type = "text"
        text = "A"
        [[elements]]
        id = "clock"
        type = "text"
        text = "B"
        [[rules]]
        id = "logo"
        element = "logo"
        trigger = { type = "always" }
        [[rules]]
        id = "clock"
        element = "clock"
        trigger = { type = "always" }
    "#;
    const OWN_GFX: &str = r#"
        [[elements]]
        id = "logo"
        type = "text"
        text = "C"
        [[rules]]
        id = "logo"
        element = "logo"
        trigger = { type = "always" }
    "#;

    #[test]
    fn format_takes_the_channel_frame_unless_set() {
        let ch = VideoFormat::default();
        let mut f = ExportFormat::default();
        assert_eq!(f.frame(&ch), ch);
        (f.width, f.height, f.fps) = (1080, 1921, 50.0);
        let v = f.frame(&ch);
        assert_eq!((v.width, v.height, v.fps), (1080, 1920, 50.0));
        assert!(f.check().is_ok());
        for bad in [
            ExportFormat { height: 0, ..f.clone() },
            ExportFormat { fps: f64::NAN, ..f.clone() },
            ExportFormat { crf: 60, ..f.clone() },
            ExportFormat { preset: "-y".into(), ..f.clone() },
            ExportFormat { audio_bitrate: "k".into(), ..f.clone() },
        ] {
            assert!(bad.check().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn formats_saved_before_graphics_cards_stay_on_the_processor() {
        let f: ExportFormat = serde_json::from_str(r#"{"container":"mkv","codec":"h265","crf":17}"#).unwrap();
        assert_eq!((f.device, f.crf), (Device::Cpu, 17));
        let f: ExportFormat = serde_json::from_str(r#"{"device":"gpu"}"#).unwrap();
        assert_eq!(f, ExportFormat { device: Device::Gpu, ..Default::default() });
    }

    #[test]
    fn saved_only_when_there_are_any() {
        let dir = std::env::temp_dir().join(format!("lvx-videos-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut d = data();
        d.dir = dir.clone();
        d.save().unwrap();
        assert!(!dir.join("videos.json").exists());
        assert!(ChannelData::load(&dir).unwrap().videos.is_empty());
        d.videos = vec![VideoProject::new("v", "main")];
        d.save().unwrap();
        assert_eq!(ChannelData::load(&dir).unwrap().videos, d.videos);
        d.videos.clear();
        d.save().unwrap();
        assert!(ChannelData::load(&dir).unwrap().videos.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
