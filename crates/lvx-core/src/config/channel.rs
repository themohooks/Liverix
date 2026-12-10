//! Per-channel settings (`channels/<id>/channel.toml`).

use serde::{Deserialize, Serialize};

use crate::Dur;
use crate::planner::PlanMode;

use super::RecordConfig;

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ScaleMode {
    /// Keep aspect ratio, pad with background (letter/pillar box).
    #[default]
    Fit,
    /// Keep aspect ratio, crop to fill.
    Fill,
    /// Ignore aspect ratio.
    Stretch,
    /// Keep aspect ratio; the bars show a blurred, zoomed copy of the
    /// picture instead of a flat colour.
    Blur,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VideoFormat {
    #[serde(default = "VideoFormat::w")]
    pub width: u32,
    #[serde(default = "VideoFormat::h")]
    pub height: u32,
    #[serde(default = "VideoFormat::fps")]
    pub fps: f64,
    #[serde(default)]
    pub scale: ScaleMode,
    /// Padding / slate colour.
    #[serde(default = "VideoFormat::black")]
    pub background: String,
}

impl VideoFormat {
    fn w() -> u32 {
        1280
    }
    fn h() -> u32 {
        720
    }
    fn fps() -> f64 {
        25.0
    }
    fn black() -> String {
        "#000000".into()
    }
    pub fn aspect(&self) -> f64 {
        self.width as f64 / self.height.max(1) as f64
    }
}

impl Default for VideoFormat {
    fn default() -> Self {
        VideoFormat { width: Self::w(), height: Self::h(), fps: Self::fps(), scale: ScaleMode::Fit, background: Self::black() }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioFormat {
    #[serde(default = "AudioFormat::sr")]
    pub sample_rate: u32,
    #[serde(default = "AudioFormat::ch")]
    pub channels: u32,
    /// Master gain in dB.
    #[serde(default)]
    pub volume_db: f32,
    /// EBU R128 loudness normalisation per item (`loudnorm`).
    #[serde(default)]
    pub normalize: bool,
    /// Audio language picked from files with several audio streams
    /// (`ru`, `rus`) when the item does not name a stream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_lang: Option<String>,
}

impl AudioFormat {
    fn sr() -> u32 {
        48_000
    }
    fn ch() -> u32 {
        2
    }
}

impl Default for AudioFormat {
    fn default() -> Self {
        AudioFormat { sample_rate: Self::sr(), channels: Self::ch(), volume_db: 0.0, normalize: false, preferred_lang: None }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EncoderConfig {
    /// `libx264`, `h264_nvenc`, `h264_qsv`, `h264_amf`, `h264_vaapi` or `auto`.
    #[serde(default = "EncoderConfig::vcodec")]
    pub video_codec: String,
    #[serde(default = "EncoderConfig::preset")]
    pub preset: String,
    #[serde(default = "EncoderConfig::vbr")]
    pub video_bitrate: String,
    #[serde(default)]
    pub maxrate: Option<String>,
    #[serde(default)]
    pub bufsize: Option<String>,
    /// Keyframe interval in seconds.
    #[serde(default = "EncoderConfig::gop")]
    pub gop_seconds: f64,
    #[serde(default = "EncoderConfig::acodec")]
    pub audio_codec: String,
    #[serde(default = "EncoderConfig::abr")]
    pub audio_bitrate: String,
    /// Extra raw ffmpeg output arguments.
    #[serde(default)]
    pub extra_args: Vec<String>,
    /// Constant bitrate (default), variable bitrate, or constant quality.
    #[serde(default)]
    pub rate_control: RateControl,
    /// Quality for `rate_control = "quality"` (x264 CRF scale, lower = better).
    #[serde(default = "EncoderConfig::crf")]
    pub crf: u32,
    /// H.264 / HEVC profile (`baseline`, `main`, `high`); empty = encoder default.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub profile: String,
    /// Level (`4.1`, `4.2`, …); empty = automatic.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub level: String,
    /// x264 / x265 tune; empty = none.
    #[serde(default = "EncoderConfig::tune")]
    pub tune: String,
    /// B-frames between reference frames; `None` = encoder default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bframes: Option<u32>,
    /// Extra keyframes on scene cuts (off: strictly regular GOP, which
    /// HLS segmenting and most platforms want).
    #[serde(default)]
    pub scene_cut: bool,
    /// Encoder threads; 0 = automatic.
    #[serde(default)]
    pub threads: u32,
    /// Output pixel format (`yuv420p` for platforms and players).
    #[serde(default = "EncoderConfig::pix_fmt")]
    pub pix_fmt: String,
}

/// How the encoder spends bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RateControl {
    /// Steady bitrate: what streaming platforms expect.
    #[default]
    Cbr,
    /// Average bitrate with peaks up to `maxrate`.
    Vbr,
    /// Constant quality (`crf`), capped by `maxrate`.
    Quality,
}

impl EncoderConfig {
    fn vcodec() -> String {
        "libx264".into()
    }
    fn preset() -> String {
        "veryfast".into()
    }
    fn vbr() -> String {
        "3000k".into()
    }
    fn gop() -> f64 {
        2.0
    }
    fn acodec() -> String {
        "aac".into()
    }
    fn abr() -> String {
        "160k".into()
    }
    fn crf() -> u32 {
        23
    }
    fn tune() -> String {
        "zerolatency".into()
    }
    fn pix_fmt() -> String {
        "yuv420p".into()
    }
}

impl Default for EncoderConfig {
    fn default() -> Self {
        EncoderConfig {
            video_codec: Self::vcodec(),
            preset: Self::preset(),
            video_bitrate: Self::vbr(),
            maxrate: None,
            bufsize: None,
            gop_seconds: Self::gop(),
            audio_codec: Self::acodec(),
            audio_bitrate: Self::abr(),
            extra_args: vec![],
            rate_control: RateControl::default(),
            crf: Self::crf(),
            profile: String::new(),
            level: String::new(),
            tune: Self::tune(),
            bframes: None,
            scene_cut: false,
            threads: 0,
            pix_fmt: Self::pix_fmt(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutputTarget {
    pub name: String,
    /// `rtmp://…/app/key`, `srt://…`, `udp://…`, a file path, `…/index.m3u8`.
    pub url: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Container format override (`flv`, `mpegts`, `hls`); guessed from url.
    #[serde(default)]
    pub format: Option<String>,
    /// Own picture size / bitrate (encoded separately); `None` = the
    /// channel's shared encoder settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<OutputProfile>,
    /// HLS segment length and playlist size (format `hls` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hls: Option<HlsOptions>,
}

impl OutputTarget {
    pub fn new(name: impl Into<String>, url: impl Into<String>) -> Self {
        OutputTarget { name: name.into(), url: url.into(), enabled: true, format: None, profile: None, hls: None }
    }
}

/// Quality of an output encoded apart from the shared encoder settings
/// (codec, preset and rate control stay the channel's).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct OutputProfile {
    /// Picture height; the width follows the channel's aspect. 0 = the
    /// channel's size.
    pub height: u32,
    /// Video bitrate (`2500k`); empty = the encoder's.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub video_bitrate: String,
    /// Audio bitrate (`128k`); empty = the encoder's.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub audio_bitrate: String,
}

impl OutputProfile {
    /// Picture size for a channel of `w`×`h` (even numbers).
    pub fn size(&self, w: u32, h: u32) -> (u32, u32) {
        if self.height == 0 || self.height >= h || h == 0 {
            return (w, h);
        }
        let ph = self.height & !1;
        let pw = ((w as u64 * ph as u64 / h as u64) as u32 + 1) & !1;
        (pw.max(2), ph.max(2))
    }

    /// `720p · 2500k`.
    pub fn label(&self) -> String {
        let mut p = Vec::new();
        if self.height > 0 {
            p.push(format!("{}p", self.height));
        }
        if !self.video_bitrate.trim().is_empty() {
            p.push(self.video_bitrate.trim().to_string());
        }
        p.join(" · ")
    }
}

/// HLS segment length and playlist size.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HlsOptions {
    /// Segment length, seconds.
    pub segment_secs: u32,
    /// Segments kept in the playlist.
    pub list_size: u32,
}

impl Default for HlsOptions {
    fn default() -> Self {
        HlsOptions { segment_secs: 4, list_size: 8 }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PreviewConfig {
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default = "PreviewConfig::w")]
    pub width: u32,
    /// Frames per second; see [`PreviewConfig::effective_fps`].
    #[serde(default = "PreviewConfig::fps")]
    pub fps: f64,
}

impl PreviewConfig {
    /// Fewer frames than this looks like a slideshow to the operator.
    pub const MIN_FPS: f64 = 10.0;

    fn w() -> u32 {
        640
    }
    fn fps() -> f64 {
        15.0
    }

    /// Rate actually produced: at least [`Self::MIN_FPS`] (older channels
    /// stored 5), never above the video rate.
    pub fn effective_fps(&self, video_fps: f64) -> f64 {
        self.fps.max(Self::MIN_FPS).min(video_fps.max(1.0))
    }
}

impl Default for PreviewConfig {
    fn default() -> Self {
        PreviewConfig { enabled: true, width: Self::w(), fps: Self::fps() }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FallbackConfig {
    /// Standby image used for slates and when nothing can play.
    pub image: Option<String>,
    /// Backup media/stream played when the rundown is empty or failing.
    pub media: Option<String>,
    /// Text drawn on the generated slate.
    pub text: Option<String>,
    /// Playlist (by id or name) aired when a stream and all its backup
    /// addresses fail, before falling back to the slate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playlist: Option<String>,
    /// A stream that sends nothing for this long is treated as failed.
    pub stall_secs: u32,
    /// How often to check whether the main address of a failed stream
    /// is back, in seconds.
    pub retry_primary_secs: u32,
}

impl Default for FallbackConfig {
    fn default() -> Self {
        Self { image: None, media: None, text: None, playlist: None, stall_secs: 10, retry_primary_secs: 60 }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanningConfig {
    #[serde(flatten)]
    pub mode: PlanMode,
    /// How far ahead the rundown is computed.
    #[serde(default = "PlanningConfig::horizon")]
    pub horizon: Dur,
    #[serde(default)]
    pub seed: u64,
    /// Keep history (for exclusion & ad caps) this long.
    #[serde(default = "PlanningConfig::history")]
    pub history: Dur,
}

impl PlanningConfig {
    fn horizon() -> Dur {
        Dur::mins(24 * 60)
    }
    fn history() -> Dur {
        Dur::mins(14 * 24 * 60)
    }
}

impl Default for PlanningConfig {
    fn default() -> Self {
        PlanningConfig { mode: PlanMode::Grid, horizon: Self::horizon(), seed: 0, history: Self::history() }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GraphicsOutput {
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Legacy and ignored: the overlay is rendered at the video frame rate
    /// (a slower overlay makes tickers and slides stutter).
    #[serde(default = "GraphicsOutput::fps")]
    pub fps: f64,
    /// Active design profile.
    #[serde(default)]
    pub profile: Option<String>,
}

impl GraphicsOutput {
    fn fps() -> f64 {
        10.0
    }
}

impl Default for GraphicsOutput {
    fn default() -> Self {
        GraphicsOutput { enabled: true, fps: Self::fps(), profile: None }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LocalHlsConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "hls_port")]
    pub port: u16,
    /// Extra qualities besides the full one: players pick by bandwidth.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variants: Vec<OutputProfile>,
    #[serde(default = "hls_segment")]
    pub segment_secs: u32,
    #[serde(default = "hls_list")]
    pub list_size: u32,
}
fn hls_port() -> u16 {
    8788
}
fn hls_segment() -> u32 {
    4
}
fn hls_list() -> u32 {
    8
}
impl Default for LocalHlsConfig {
    fn default() -> Self {
        Self { enabled: false, port: hls_port(), variants: vec![], segment_secs: hls_segment(), list_size: hls_list() }
    }
}

/// Subtitles on air: burned into the picture and / or offered as a
/// WebVTT track of the local HLS output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SubtitleConfig {
    /// Language picked automatically when an item has no choice of its
    /// own (`ru`, `eng`); empty = subtitles only where chosen by hand.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    /// Burn the subtitles into the picture of every output.
    pub burn: bool,
    /// Also offer them as a separate WebVTT track of the local HLS output.
    pub webvtt: bool,
    /// Font family for burned-in text (fonts of `fonts/` are used too).
    pub font: String,
    /// Font size in pixels of a 1080-line picture.
    pub size: u32,
    /// Text colour, `#RRGGBB`.
    pub color: String,
    /// Outline width in pixels.
    pub outline: f32,
    /// Dark box behind the text instead of an outline.
    pub background: bool,
    /// Distance from the bottom edge in pixels of a 1080-line picture.
    pub margin_v: u32,
}

impl Default for SubtitleConfig {
    fn default() -> Self {
        SubtitleConfig {
            lang: None,
            burn: true,
            webvtt: true,
            font: "Arial".into(),
            size: 48,
            color: "#FFFFFF".into(),
            outline: 2.0,
            background: false,
            margin_v: 60,
        }
    }
}

/// Watching the broadcast output: silence, black, frozen picture and
/// loudness, measured on what the encoder sends out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MonitorConfig {
    pub enabled: bool,
    /// Sound below this level (dBFS) counts as silence.
    pub silence_db: f64,
    /// Seconds of silence before the alarm.
    pub silence_secs: f64,
    /// Seconds of black picture before the alarm.
    pub black_secs: f64,
    /// Seconds of unchanging picture before the alarm (not for images and
    /// the standby slate).
    pub freeze_secs: f64,
}

impl Default for MonitorConfig {
    fn default() -> Self {
        MonitorConfig { enabled: true, silence_db: -50.0, silence_secs: 5.0, black_secs: 5.0, freeze_secs: 10.0 }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChannelConfig {
    #[serde(default)]
    pub local_hls: LocalHlsConfig,
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Start broadcasting automatically when the daemon starts.
    #[serde(default = "yes")]
    pub autostart: bool,
    #[serde(default)]
    pub video: VideoFormat,
    #[serde(default)]
    pub audio: AudioFormat,
    #[serde(default)]
    pub encoder: EncoderConfig,
    #[serde(default)]
    pub outputs: Vec<OutputTarget>,
    #[serde(default)]
    pub record: RecordConfig,
    #[serde(default)]
    pub preview: PreviewConfig,
    #[serde(default)]
    pub fallback: FallbackConfig,
    #[serde(default)]
    pub planning: PlanningConfig,
    #[serde(default)]
    pub graphics: GraphicsOutput,
    #[serde(default)]
    pub subtitles: SubtitleConfig,
    #[serde(default)]
    pub monitor: MonitorConfig,
    #[serde(default)]
    pub epg: EpgConfig,
    /// Folders whose new files are added to the library automatically.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub watch: Vec<WatchFolder>,
    /// Messages to Telegram chats on events of the channel.
    #[serde(default, skip_serializing_if = "super::TelegramConfig::is_empty")]
    pub telegram: super::TelegramConfig,
}

/// A folder watched for new media files. Files are referenced in place.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WatchFolder {
    /// Folder on the server (absolute or relative to the project).
    pub path: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Subfolders too.
    #[serde(default = "yes")]
    pub recursive: bool,
    /// Kind of the new media; none — guessed from the file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<crate::media::MediaKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// Library folder for the new media.
    #[serde(default)]
    pub folder: String,
    /// Append the new media to the end of this playlist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playlist: Option<String>,
    /// A file is taken once its size has not changed this long (still
    /// being copied otherwise).
    #[serde(default = "WatchFolder::settle")]
    pub settle: Dur,
}

impl WatchFolder {
    fn settle() -> Dur {
        Dur::secs(10)
    }
    pub fn new(path: &str) -> Self {
        WatchFolder {
            path: path.into(),
            enabled: true,
            recursive: true,
            kind: None,
            category: None,
            folder: String::new(),
            playlist: None,
            settle: Self::settle(),
        }
    }
}

/// How programmes are cut out of the rundown for the programme guide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EpgMode {
    /// Schedule blocks in grid mode, single videos in sequential mode.
    #[default]
    Auto,
    /// One programme per schedule block.
    Blocks,
    /// One programme per main video (inserts belong to the video before).
    Items,
}

/// Programme guide (EPG) export.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EpgConfig {
    /// Write the guide to `path` and keep it up to date.
    #[serde(default)]
    pub enabled: bool,
    /// File to write, relative to the channel folder. `.json` gives JSON,
    /// anything else XMLTV.
    #[serde(default = "EpgConfig::path")]
    pub path: String,
    /// Days ahead (1–14).
    #[serde(default = "EpgConfig::days")]
    pub days: u32,
    /// Rewrite the file this often.
    #[serde(default = "EpgConfig::refresh")]
    pub refresh: Dur,
    #[serde(default)]
    pub mode: EpgMode,
    /// Language of titles (`lang` attribute in XMLTV); empty = none.
    #[serde(default = "EpgConfig::lang")]
    pub lang: String,
}

impl EpgConfig {
    fn path() -> String {
        "epg.xml".into()
    }
    fn days() -> u32 {
        3
    }
    fn refresh() -> Dur {
        Dur::mins(30)
    }
    fn lang() -> String {
        "ru".into()
    }
}

impl Default for EpgConfig {
    fn default() -> Self {
        EpgConfig {
            enabled: false,
            path: Self::path(),
            days: Self::days(),
            refresh: Self::refresh(),
            mode: EpgMode::Auto,
            lang: Self::lang(),
        }
    }
}

impl ChannelConfig {
    pub fn new(id: &str) -> Self {
        ChannelConfig {
            local_hls: LocalHlsConfig::default(),
            id: id.into(),
            name: id.into(),
            enabled: true,
            autostart: true,
            video: VideoFormat::default(),
            audio: AudioFormat::default(),
            encoder: EncoderConfig::default(),
            outputs: vec![],
            record: RecordConfig::default(),
            preview: PreviewConfig::default(),
            fallback: FallbackConfig::default(),
            planning: PlanningConfig::default(),
            graphics: GraphicsOutput::default(),
            epg: EpgConfig::default(),
            watch: vec![],
            subtitles: SubtitleConfig::default(),
            monitor: MonitorConfig::default(),
            telegram: Default::default(),
        }
    }
}
