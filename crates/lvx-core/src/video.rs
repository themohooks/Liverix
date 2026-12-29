//! Standalone videos of a channel (`videos.json`): a playlist put together
//! into one file with the screen graphics drawn over it. A video plays the
//! playlist once and never takes insertions by rules (jingles, ads,
//! promos): only what the playlist lists.

use chrono::NaiveTime;
use serde::{Deserialize, Serialize};

use crate::config::VideoFormat;
use crate::graphics::GraphicsConfig;
use crate::history::MemHistory;
use crate::media::MediaKind;
use crate::planner::{PlanInput, PlanMode, PlanRequest, PlanState, plan_req};
use crate::project::ChannelData;
use crate::rules::RuleSet;
use crate::rundown::{PlanWarning, Rundown, WarningKind};
use crate::{CoreError, Result, WallTime, add_ms};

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

/// File format of an exported video.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportFormat {
    pub container: Container,
    pub codec: VideoCodec,
    /// Frame size and rate; 0: as the channel's.
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    /// Quality: less is better (and bigger), 0-51.
    pub crf: u32,
    /// x264/x265 preset (`veryfast`, `medium`…).
    pub preset: String,
    pub audio_bitrate: String,
}

impl Default for ExportFormat {
    fn default() -> Self {
        ExportFormat {
            container: Container::Mp4,
            codec: VideoCodec::H264,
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

    /// The items of the video, back to back from `start`: the playlist
    /// once, without insertions by rules. The channel's fades stay.
    pub fn plan(&self, data: &ChannelData, start: WallTime) -> Result<Rundown> {
        let source = data.playlist(&self.playlist).ok_or_else(|| CoreError::NotFound(format!("playlist '{}'", self.playlist)))?;
        let mut playlist = source.clone();
        playlist.looped = false;
        let rules = RuleSet { transitions: data.rules.transitions.clone(), ..Default::default() };
        let history = MemHistory::new();
        let mode = PlanMode::Sequential { playlist: self.playlist.clone() };
        let input = PlanInput {
            library: &data.library,
            playlists: std::slice::from_ref(&playlist),
            schedules: &Default::default(),
            rules: &rules,
            history: &history,
            mode: &mode,
            seed: 0,
            force_schedule: None,
        };
        // a playlist that does not loop ends by itself, long before this
        let until = start + chrono::Duration::days(365);
        let mut r = plan_req(&input, &PlanState::default(), &PlanRequest::new(start, until));
        let mut skipped = Vec::new();
        r.items.retain(|i| {
            if i.kind == MediaKind::Stream && !i.media.is_empty() {
                skipped.push(PlanWarning {
                    kind: WarningKind::Dropped,
                    at: None,
                    message: format!("'{}' is a live stream: it cannot be part of a video", i.title),
                });
                return false;
            }
            !i.is_slate()
        });
        r.warnings.extend(skipped);
        let mut at = start;
        for i in &mut r.items {
            i.start = at;
            i.end_at = None;
            i.block_title = Some(if self.name.is_empty() { &self.id } else { &self.name }.clone());
            at = add_ms(at, i.duration_ms);
        }
        if r.items.is_empty() {
            return Err(CoreError::Invalid(format!("playlist '{}' has nothing to play", self.playlist)));
        }
        Ok(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Dur;
    use crate::config::ChannelConfig;
    use crate::graphics::{Element, GraphicRule};
    use crate::media::{Library, MediaItem};
    use crate::playlist::Playlist;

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
    fn channel_insertions_never_get_in_but_fades_stay() {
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
