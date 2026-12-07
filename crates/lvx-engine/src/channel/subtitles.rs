//! WebVTT subtitles and the master playlist of the local HLS output.
//!
//! FFmpeg writes the video playlist (`live.m3u8`, one per quality). The
//! engine writes `index.m3u8` — the master playlist players open — and,
//! when the channel offers subtitles as a separate track, mirrors the video
//! playlist as `subs.m3u8` with one WebVTT file per video segment. Segment
//! times come from `EXT-X-PROGRAM-DATE-TIME` (wall clock) and the first
//! PTS of the `.ts` file (`X-TIMESTAMP-MAP`), cue times from the item's
//! start on air.

use std::collections::{HashSet, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use lvx_core::media::subtitles::{Cue, parse, vtt_escape, vtt_time};
use lvx_core::media::{MediaItem, SubtitleSource};
use lvx_core::project::{ChannelData, paths};
use lvx_core::{Ms, WallTime, add_ms, diff_ms};

/// Video playlist FFmpeg writes for the local HLS output.
pub const VIDEO_PLAYLIST: &str = "live.m3u8";
/// Master playlist players open.
pub const MASTER_PLAYLIST: &str = "index.m3u8";
const SUBS_PLAYLIST: &str = "subs.m3u8";

/// One quality of the local HLS output.
#[derive(Debug, Clone, PartialEq)]
pub struct Variant {
    pub playlist: String,
    pub bandwidth: u64,
    pub width: u32,
    pub height: u32,
}

/// `4500k`, `4M`, `128000` → bits per second.
pub fn bitrate_bps(s: &str) -> u64 {
    let s = s.trim();
    let (num, mul) = match s.chars().last() {
        Some('k' | 'K') => (&s[..s.len() - 1], 1_000.0),
        Some('m' | 'M') => (&s[..s.len() - 1], 1_000_000.0),
        _ => (s, 1.0),
    };
    num.trim().parse::<f64>().map(|n| (n * mul) as u64).unwrap_or(0)
}

/// Qualities of the local HLS output of `data`: the full one (shared
/// encoder settings, `live.m3u8`), then `[local_hls] variants`
/// (`live_720.m3u8`…).
pub fn local_variants(data: &ChannelData) -> Vec<Variant> {
    let c = &data.config;
    let rate = |own: &str, shared: &str, fallback: u64| match bitrate_bps(if own.trim().is_empty() { shared } else { own }) {
        0 => fallback,
        b => b,
    };
    let full = rate("", &c.encoder.video_bitrate, 4_000_000) + rate("", &c.encoder.audio_bitrate, 160_000);
    let mut v = vec![Variant { playlist: VIDEO_PLAYLIST.into(), bandwidth: full, width: c.video.width, height: c.video.height }];
    for (i, p) in c.local_hls.variants.iter().enumerate() {
        let (w, h) = p.size(c.video.width, c.video.height);
        let bandwidth =
            rate(&p.video_bitrate, &c.encoder.video_bitrate, 4_000_000) + rate(&p.audio_bitrate, &c.encoder.audio_bitrate, 160_000);
        // distinct names even for two variants of one height
        let name =
            if v.iter().any(|x| x.playlist == format!("live_{h}.m3u8")) { format!("live_{h}_{i}.m3u8") } else { format!("live_{h}.m3u8") };
        v.push(Variant { playlist: name, bandwidth, width: w, height: h });
    }
    v
}

/// The subtitle track entry of the master playlist (language, shown by
/// default — not when the text is burned in anyway).
pub fn master_subs(data: &ChannelData) -> Option<(String, bool)> {
    let s = &data.config.subtitles;
    s.webvtt.then(|| (s.lang.clone().unwrap_or_default().trim().to_string(), !s.burn))
}

/// Where the cues of `m` come from on air; embedded text subtitles are
/// extracted to `runtime/subs-cache` in the background on first use.
pub fn cue_source(data: &ChannelData, root: &Path, m: &MediaItem, ffmpeg: &str) -> Option<CueSource> {
    match m.subtitle_source(data.config.subtitles.lang.as_deref())? {
        SubtitleSource::Off => None,
        SubtitleSource::File(p) => Some(CueSource::File(paths::resolve(root, &p))),
        SubtitleSource::Stream(n) => {
            let media = paths::resolve(root, &m.path);
            let stamp = std::fs::metadata(&media)
                .and_then(|md| md.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            let safe: String = m.id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
            let dir = data.dir.join("runtime/subs-cache");
            let out = dir.join(format!("{safe}-{n}-{stamp}.vtt"));
            if !out.exists() {
                let (ffmpeg, out2) = (ffmpeg.to_string(), out.clone());
                tokio::spawn(async move {
                    let _ = tokio::fs::create_dir_all(&dir).await;
                    let part = out2.with_extension("part");
                    let res = tokio::process::Command::new(&ffmpeg)
                        .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
                        .arg(&media)
                        .args(["-map", &format!("0:s:{n}"), "-f", "webvtt"])
                        .arg(&part)
                        .stdin(std::process::Stdio::null())
                        .kill_on_drop(true)
                        .status()
                        .await;
                    match res {
                        Ok(s) if s.success() => {
                            let _ = tokio::fs::rename(&part, &out2).await;
                        }
                        other => {
                            tracing::warn!(media = %media.display(), "subtitle stream {n} not extracted: {other:?}");
                            let _ = tokio::fs::remove_file(&part).await;
                        }
                    }
                });
            }
            Some(CueSource::Extracted(out))
        }
    }
}

/// The master playlist: every quality, plus the subtitle track.
pub fn master_playlist(variants: &[Variant], subs: Option<(&str, bool)>) -> String {
    let mut s = String::from("#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-INDEPENDENT-SEGMENTS\n");
    if let Some((lang, default)) = subs {
        let yes = if default { "YES" } else { "NO" };
        let lang = if lang.is_empty() { String::new() } else { format!("LANGUAGE=\"{lang}\",") };
        s.push_str(&format!(
            "#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"Субтитры\",{lang}DEFAULT={yes},AUTOSELECT={yes},URI=\"{SUBS_PLAYLIST}\"\n"
        ));
    }
    for v in variants {
        s.push_str(&format!("#EXT-X-STREAM-INF:BANDWIDTH={},RESOLUTION={}x{}", v.bandwidth, v.width, v.height));
        if subs.is_some() {
            s.push_str(",SUBTITLES=\"subs\"");
        }
        s.push_str(&format!("\n{}\n", v.playlist));
    }
    s
}

/// Write a file through a temporary name, so readers never see half of it.
fn write_atomic(path: &Path, text: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

pub fn write_master(dir: &Path, variants: &[Variant], subs: Option<(&str, bool)>) -> std::io::Result<()> {
    write_atomic(&dir.join(MASTER_PLAYLIST), &master_playlist(variants, subs))
}

/// A segment of the video playlist.
#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    pub seq: u64,
    pub duration_ms: Ms,
    pub uri: String,
    pub date: Option<WallTime>,
    pub discontinuity: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Playlist {
    pub target: u64,
    pub segments: Vec<Segment>,
}

/// Parse a media playlist (as FFmpeg writes it).
pub fn parse_playlist(text: &str) -> Playlist {
    let mut p = Playlist::default();
    let mut seq = 0u64;
    let (mut dur, mut date, mut disc) = (None, None, false);
    for line in text.lines().map(str::trim) {
        if let Some(v) = line.strip_prefix("#EXT-X-TARGETDURATION:") {
            p.target = v.parse().unwrap_or(4);
        } else if let Some(v) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            seq = v.parse().unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("#EXTINF:") {
            dur = v.split(',').next().and_then(|d| d.trim().parse::<f64>().ok()).map(|d| (d * 1000.0).round() as Ms);
        } else if let Some(v) = line.strip_prefix("#EXT-X-PROGRAM-DATE-TIME:") {
            date = parse_date(v);
        } else if line == "#EXT-X-DISCONTINUITY" {
            disc = true;
        } else if !line.is_empty() && !line.starts_with('#') {
            if let Some(d) = dur.take() {
                p.segments.push(Segment { seq, duration_ms: d, uri: line.to_string(), date: date.take(), discontinuity: disc });
            }
            disc = false;
            seq += 1;
        }
    }
    // FFmpeg writes the date of the first segment (and after gaps) only
    let mut prev: Option<(WallTime, Ms)> = None;
    for s in &mut p.segments {
        if s.date.is_none() && !s.discontinuity {
            s.date = prev.map(|(d, ms)| add_ms(d, ms));
        }
        prev = s.date.map(|d| (d, s.duration_ms));
    }
    p
}

/// `2026-12-07T10:00:00.000+0300` → local wall time.
fn parse_date(s: &str) -> Option<WallTime> {
    let s = s.trim();
    let d = chrono::DateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f%z").or_else(|_| chrono::DateTime::parse_from_rfc3339(s)).ok()?;
    Some(d.with_timezone(&chrono::Local).naive_local())
}

/// First PTS (90 kHz) of an MPEG-TS file: the PES header of the first
/// packet that starts one.
pub fn first_pts(ts: &[u8]) -> Option<u64> {
    for pkt in ts.as_chunks::<188>().0 {
        if pkt[0] != 0x47 || pkt[1] & 0x40 == 0 {
            continue;
        }
        let afc = (pkt[3] >> 4) & 3;
        let mut off = 4usize;
        if afc & 2 != 0 {
            off += 1 + pkt[4] as usize;
        }
        if afc & 1 == 0 || off + 14 > 188 {
            continue;
        }
        let pes = &pkt[off..];
        if pes[0..3] != [0, 0, 1] || pes[7] & 0x80 == 0 {
            continue;
        }
        let p = &pes[9..14];
        let pts =
            ((p[0] as u64 >> 1) & 7) << 30 | (p[1] as u64) << 22 | ((p[2] as u64) >> 1) << 15 | (p[3] as u64) << 7 | (p[4] as u64) >> 1;
        return Some(pts);
    }
    None
}

/// Where the cues of an aired item come from.
#[derive(Debug, Clone, PartialEq)]
pub enum CueSource {
    /// A subtitle file (`.srt`, `.vtt`, `.ass`).
    File(PathBuf),
    /// Cues extracted (or being extracted) to this file.
    Extracted(PathBuf),
}

/// One item on air with its subtitles.
#[derive(Debug, Clone)]
struct Window {
    start: WallTime,
    end: Option<WallTime>,
    /// Media time at `start`.
    media_ms: Ms,
    source: Option<CueSource>,
    cues: Option<Arc<Vec<Cue>>>,
    tries: u32,
}

impl Window {
    fn load(&mut self) {
        if self.cues.is_some() || self.tries > 120 {
            return;
        }
        let Some(src) = &self.source else { return };
        let path = match src {
            CueSource::File(p) | CueSource::Extracted(p) => p,
        };
        self.tries += 1;
        if let Ok(bytes) = std::fs::read(path) {
            let text = String::from_utf8_lossy(&bytes);
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default();
            self.cues = Some(Arc::new(parse(&text, ext)));
        }
    }

    /// Cues of `[from, to)` wall time, relative to `from`.
    fn cues_in(&self, from: WallTime, to: WallTime, out: &mut Vec<(Ms, Ms, String)>) {
        let Some(cues) = &self.cues else { return };
        let lo = if self.start > from { self.start } else { from };
        let hi = match self.end {
            Some(e) if e < to => e,
            _ => to,
        };
        if hi <= lo {
            return;
        }
        let m_lo = self.media_ms + diff_ms(lo, self.start);
        let m_hi = self.media_ms + diff_ms(hi, self.start);
        for c in cues.iter().filter(|c| c.end > m_lo && c.start < m_hi) {
            let a = diff_ms(add_ms(self.start, c.start.max(m_lo) - self.media_ms), from);
            let b = diff_ms(add_ms(self.start, c.end.min(m_hi) - self.media_ms), from);
            if b > a {
                out.push((a, b, c.text.clone()));
            }
        }
    }
}

/// WebVTT for one segment.
pub fn segment_vtt(pts: u64, cues: &[(Ms, Ms, String)]) -> String {
    let mut s = format!("WEBVTT\nX-TIMESTAMP-MAP=MPEGTS:{pts},LOCAL:00:00:00.000\n");
    for (a, b, text) in cues {
        s.push_str(&format!("\n{} --> {}\n{}\n", vtt_time(*a), vtt_time(*b), vtt_escape(text)));
    }
    s
}

/// The WebVTT track of the local HLS output of a channel.
pub struct SubtitleTrack {
    dir: PathBuf,
    windows: VecDeque<Window>,
    written: HashSet<u64>,
    last_video: String,
}

impl SubtitleTrack {
    pub fn new(dir: PathBuf) -> Self {
        SubtitleTrack { dir, windows: VecDeque::new(), written: HashSet::new(), last_video: String::new() }
    }

    /// An item went on air at `start`, `media_ms` into the media.
    pub fn item_started(&mut self, start: WallTime, media_ms: Ms, source: Option<CueSource>) {
        if let Some(prev) = self.windows.back_mut()
            && prev.end.is_none()
        {
            prev.end = Some(start);
        }
        self.windows.push_back(Window { start, end: None, media_ms, source, cues: None, tries: 0 });
        while self.windows.len() > 32 {
            self.windows.pop_front();
        }
    }

    /// Nothing airs any more (the output stopped).
    pub fn stopped(&mut self, at: WallTime) {
        if let Some(prev) = self.windows.back_mut()
            && prev.end.is_none()
        {
            prev.end = Some(at);
        }
    }

    /// Follow the video playlist: WebVTT for new segments, the subtitle
    /// playlist, old files removed.
    pub fn update(&mut self) {
        let Ok(text) = std::fs::read_to_string(self.dir.join(VIDEO_PLAYLIST)) else { return };
        if text == self.last_video {
            return;
        }
        for w in &mut self.windows {
            w.load();
        }
        let pl = parse_playlist(&text);
        let mut listed = Vec::new();
        for seg in &pl.segments {
            if !self.written.contains(&seg.seq) {
                let Some(pts) = read_head(&self.dir.join(&seg.uri)).and_then(|b| first_pts(&b)) else {
                    // not readable yet: keep the playlist as it was
                    break;
                };
                let mut cues = Vec::new();
                if let Some(from) = seg.date {
                    let to = add_ms(from, seg.duration_ms);
                    for w in &self.windows {
                        w.cues_in(from, to, &mut cues);
                    }
                }
                cues.sort_by_key(|c| c.0);
                if write_atomic(&self.dir.join(vtt_name(seg.seq)), &segment_vtt(pts, &cues)).is_err() {
                    break;
                }
                self.written.insert(seg.seq);
            }
            listed.push(seg);
        }
        let mut out = format!("#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:{}\n", pl.target.max(1));
        out.push_str(&format!("#EXT-X-MEDIA-SEQUENCE:{}\n", listed.first().map_or(0, |s| s.seq)));
        for s in &listed {
            if s.discontinuity {
                out.push_str("#EXT-X-DISCONTINUITY\n");
            }
            out.push_str(&format!("#EXTINF:{:.3},\n{}\n", s.duration_ms as f64 / 1000.0, vtt_name(s.seq)));
        }
        if write_atomic(&self.dir.join(SUBS_PLAYLIST), &out).is_err() {
            return;
        }
        if listed.len() == pl.segments.len() {
            self.last_video = text;
        }
        // files of segments that left the playlist
        let keep: HashSet<u64> = pl.segments.iter().map(|s| s.seq).collect();
        let gone: Vec<u64> = self.written.iter().filter(|s| !keep.contains(s)).copied().collect();
        for seq in gone {
            let _ = std::fs::remove_file(self.dir.join(vtt_name(seq)));
            self.written.remove(&seq);
        }
        if let Some(oldest) = pl.segments.first().and_then(|s| s.date) {
            while self.windows.len() > 1 && self.windows[1].start < oldest && self.windows[0].end.is_some_and(|e| e < oldest) {
                self.windows.pop_front();
            }
        }
    }
}

fn read_head(path: &Path) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    std::fs::File::open(path).ok()?.take(64 * 1024).read_to_end(&mut buf).ok()?;
    Some(buf)
}

fn vtt_name(seq: u64) -> String {
    format!("subs_{seq}.vtt")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> WallTime {
        chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f").unwrap()
    }

    #[test]
    fn bitrates() {
        assert_eq!(bitrate_bps("4500k"), 4_500_000);
        assert_eq!(bitrate_bps("4M"), 4_000_000);
        assert_eq!(bitrate_bps("128000"), 128_000);
        assert_eq!(bitrate_bps("x"), 0);
    }

    #[test]
    fn master() {
        let v = [Variant { playlist: "live.m3u8".into(), bandwidth: 4_000_000, width: 1920, height: 1080 }];
        let m = master_playlist(&v, Some(("ru", false)));
        assert!(m.contains("TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"Субтитры\",LANGUAGE=\"ru\",DEFAULT=NO"));
        assert!(m.contains("BANDWIDTH=4000000,RESOLUTION=1920x1080,SUBTITLES=\"subs\"\nlive.m3u8\n"));
        assert!(!master_playlist(&v, None).contains("SUBTITLES"));
    }

    #[test]
    fn playlist_dates() {
        let p = parse_playlist(
            "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:100\n#EXT-X-PROGRAM-DATE-TIME:2026-12-07T10:00:00.000+0000\n\
             #EXTINF:4.000000,\nlive100.ts\n#EXTINF:3.500000,\nlive101.ts\n#EXT-X-DISCONTINUITY\n#EXTINF:4.0,\nlive102.ts\n",
        );
        assert_eq!(p.target, 4);
        assert_eq!(p.segments.len(), 3);
        assert_eq!((p.segments[1].seq, p.segments[1].duration_ms), (101, 3500));
        let d0 = p.segments[0].date.unwrap();
        assert_eq!(diff_ms(p.segments[1].date.unwrap(), d0), 4000);
        assert!(p.segments[2].discontinuity && p.segments[2].date.is_none());
    }

    #[test]
    fn pts_of_ts() {
        let mut pkt = vec![0u8; 188];
        pkt[0] = 0x47;
        pkt[1] = 0x40 | 0x01;
        pkt[2] = 0x00;
        pkt[3] = 0x10;
        let pts: u64 = 8_589_934_591 - 12345; // 33 bits
        let pes = [
            0,
            0,
            1,
            0xE0,
            0,
            0,
            0x80,
            0x80,
            5,
            0x21 | (((pts >> 30) as u8 & 7) << 1),
            (pts >> 22) as u8,
            (((pts >> 15) as u8) << 1) | 1,
            (pts >> 7) as u8,
            ((pts as u8) << 1) | 1,
        ];
        pkt[4..4 + pes.len()].copy_from_slice(&pes);
        let mut data = vec![0u8; 188];
        data[0] = 0x47; // packet without a payload start
        data.extend(pkt);
        assert_eq!(first_pts(&data), Some(pts));
    }

    #[test]
    fn cues_follow_air_time() {
        let mut w = Window {
            start: t("2026-12-07 10:00:00.000"),
            end: Some(t("2026-12-07 10:00:10.000")),
            media_ms: 60_000,
            source: None,
            cues: Some(Arc::new(vec![
                Cue { start: 61_000, end: 63_000, text: "один".into() },
                Cue { start: 69_000, end: 75_000, text: "два".into() },
                Cue { start: 80_000, end: 81_000, text: "после".into() },
            ])),
            tries: 0,
        };
        let mut out = Vec::new();
        w.cues_in(t("2026-12-07 10:00:00.000"), t("2026-12-07 10:00:04.000"), &mut out);
        assert_eq!(out, vec![(1000, 3000, "один".to_string())]);
        out.clear();
        // the item ends at 10:00:10: the cue is cut there
        w.cues_in(t("2026-12-07 10:00:08.000"), t("2026-12-07 10:00:12.000"), &mut out);
        assert_eq!(out, vec![(1000, 2000, "два".to_string())]);
        w.cues = None;
        out.clear();
        w.cues_in(t("2026-12-07 10:00:00.000"), t("2026-12-07 10:00:04.000"), &mut out);
        assert!(out.is_empty());
        let vtt = segment_vtt(900_000, &[(1000, 3000, "a<b".into())]);
        assert_eq!(vtt, "WEBVTT\nX-TIMESTAMP-MAP=MPEGTS:900000,LOCAL:00:00:00.000\n\n00:00:01.000 --> 00:00:03.000\na&lt;b\n");
    }

    #[test]
    fn mirrors_video_playlist() {
        let dir = tempfile::tempdir().unwrap();
        let mut pkt = vec![0u8; 188];
        pkt[..4].copy_from_slice(&[0x47, 0x41, 0x00, 0x10]);
        pkt[4..18].copy_from_slice(&[0, 0, 1, 0xE0, 0, 0, 0x80, 0x80, 5, 0x21, 0, 1, 0x46, 0x51]); // pts 9000 * 1 + ...
        std::fs::write(dir.path().join("live7.ts"), &pkt).unwrap();
        let start = chrono::Local::now().naive_local();
        let date = chrono::Local.from_local_datetime(&start).unwrap().format("%Y-%m-%dT%H:%M:%S%.3f%z").to_string();
        std::fs::write(
            dir.path().join(VIDEO_PLAYLIST),
            format!("#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:7\n#EXT-X-PROGRAM-DATE-TIME:{date}\n#EXTINF:4.0,\nlive7.ts\n"),
        )
        .unwrap();
        std::fs::write(dir.path().join("a.srt"), "1\n00:00:01,000 --> 00:00:02,000\nПривет\n").unwrap();
        let mut track = SubtitleTrack::new(dir.path().to_path_buf());
        track.item_started(start, 0, Some(CueSource::File(dir.path().join("a.srt"))));
        track.update();
        let pl = std::fs::read_to_string(dir.path().join(SUBS_PLAYLIST)).unwrap();
        assert!(pl.contains("#EXT-X-MEDIA-SEQUENCE:7\n#EXTINF:4.000,\nsubs_7.vtt"), "{pl}");
        let vtt = std::fs::read_to_string(dir.path().join("subs_7.vtt")).unwrap();
        assert!(vtt.contains("MPEGTS:"), "{vtt}");
        assert!(vtt.contains("00:00:01.000 --> 00:00:02.000\nПривет"), "{vtt}");
    }

    use chrono::TimeZone;
}
