//! Subtitles of a media item: which ones it has, which one airs, and
//! reading cues from SubRip, WebVTT and ASS / SSA text for the WebVTT
//! track of the local HLS output.

use serde::{Deserialize, Serialize};

use crate::Ms;

/// A subtitle file next to (or chosen for) a media item.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct SubtitleFile {
    /// Absolute path or path relative to the project root.
    pub path: String,
    /// Language code (`ru`, `eng`); empty = unknown.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub lang: String,
}

/// Subtitles chosen for air: a file of [`SubtitleFile`] or a text
/// subtitle stream of the media file (`0:s:N`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum SubtitleSource {
    /// Explicitly none, even when the channel has a subtitle language.
    Off,
    File(String),
    Stream(u32),
}

/// Subtitle file extensions picked up next to media files.
pub const SUBTITLE_EXT: &[&str] = &["srt", "vtt", "ass", "ssa"];

/// One cue: from / to in milliseconds of the media, text lines.
#[derive(Debug, Clone, PartialEq)]
pub struct Cue {
    pub start: Ms,
    pub end: Ms,
    pub text: String,
}

/// Format of subtitle text, by file extension (anything else is tried as
/// SubRip).
pub fn parse(text: &str, ext: &str) -> Vec<Cue> {
    let text = text.trim_start_matches('\u{feff}');
    let mut cues = match ext.to_ascii_lowercase().as_str() {
        "ass" | "ssa" => parse_ass(text),
        "vtt" => parse_timed_blocks(text),
        _ if text.trim_start().starts_with("[Script Info]") => parse_ass(text),
        _ => parse_timed_blocks(text),
    };
    cues.retain(|c| c.end > c.start && !c.text.trim().is_empty());
    cues.sort_by_key(|c| c.start);
    cues
}

/// SubRip and WebVTT: blocks with a `start --> end` line.
fn parse_timed_blocks(text: &str) -> Vec<Cue> {
    let mut cues = Vec::new();
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    for block in text.split("\n\n") {
        let mut lines = block.lines().skip_while(|l| !l.contains("-->"));
        let Some(timing) = lines.next() else { continue };
        let Some((a, b)) = timing.split_once("-->") else { continue };
        // WebVTT cue settings follow the end time
        let b = b.split_whitespace().next().unwrap_or_default();
        let (Some(start), Some(end)) = (parse_time(a.trim()), parse_time(b)) else { continue };
        let body: Vec<String> = lines.map(strip_tags).filter(|l| !l.trim().is_empty()).collect();
        cues.push(Cue { start, end, text: body.join("\n") });
    }
    cues
}

/// `00:01:02,345`, `00:01:02.345`, `01:02.345` → ms.
fn parse_time(s: &str) -> Option<Ms> {
    let s = s.trim().replace(',', ".");
    let (hms, frac) = s.split_once('.').unwrap_or((&s, "0"));
    let parts: Vec<i64> = hms.split(':').map(|p| p.trim().parse().ok()).collect::<Option<_>>()?;
    let secs = match parts.as_slice() {
        [h, m, s] => h * 3600 + m * 60 + s,
        [m, s] => m * 60 + s,
        _ => return None,
    };
    let frac: String = frac.chars().take_while(|c| c.is_ascii_digit()).collect();
    let ms = match frac.len() {
        0 => 0,
        1 => frac.parse::<i64>().ok()? * 100,
        2 => frac.parse::<i64>().ok()? * 10,
        _ => frac[..3].parse::<i64>().ok()?,
    };
    Some(secs * 1000 + ms)
}

/// `<i>`, `<font …>`, `{\an8}` and similar markup removed.
fn strip_tags(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut depth_angle = false;
    let mut depth_brace = false;
    for c in line.chars() {
        match c {
            '<' => depth_angle = true,
            '>' if depth_angle => depth_angle = false,
            '{' => depth_brace = true,
            '}' if depth_brace => depth_brace = false,
            _ if depth_angle || depth_brace => {}
            _ => out.push(c),
        }
    }
    out.trim().to_string()
}

/// ASS / SSA `Dialogue:` lines (`Format:` of the `[Events]` section).
fn parse_ass(text: &str) -> Vec<Cue> {
    let mut cues = Vec::new();
    let mut fields: Vec<String> = ["layer", "start", "end", "style", "name", "marginl", "marginr", "marginv", "effect", "text"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let mut events = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            events = line.eq_ignore_ascii_case("[events]");
            continue;
        }
        if !events {
            continue;
        }
        if let Some(f) = line.strip_prefix("Format:") {
            fields = f.split(',').map(|s| s.trim().to_ascii_lowercase()).collect();
            continue;
        }
        let Some(rest) = line.strip_prefix("Dialogue:") else { continue };
        let values: Vec<&str> = rest.splitn(fields.len(), ',').collect();
        let get = |name: &str| fields.iter().position(|f| f == name).and_then(|i| values.get(i)).map(|v| v.trim());
        let (Some(start), Some(end), Some(body)) = (get("start").and_then(parse_time), get("end").and_then(parse_time), get("text")) else {
            continue;
        };
        let body = body.replace("\\N", "\n").replace("\\n", "\n").replace("\\h", " ");
        let text: Vec<String> = body.lines().map(strip_tags).filter(|l| !l.is_empty()).collect();
        cues.push(Cue { start, end, text: text.join("\n") });
    }
    cues
}

/// `HH:MM:SS.mmm` for WebVTT.
pub fn vtt_time(ms: Ms) -> String {
    let ms = ms.max(0);
    format!("{:02}:{:02}:{:02}.{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

/// Text safe inside a WebVTT cue (`-->` and markup characters escaped).
pub fn vtt_escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace("-->", "--&gt;")
}

/// Language from a subtitle file name next to `stem`: `film.rus.srt` → `rus`.
pub fn lang_from_name(stem: &str, file_stem: &str) -> String {
    file_stem
        .strip_prefix(stem)
        .and_then(|r| r.strip_prefix('.'))
        .filter(|l| (2..=3).contains(&l.len()) && l.chars().all(|c| c.is_ascii_alphabetic()))
        .map(|l| l.to_ascii_lowercase())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subrip() {
        let srt = "\u{feff}1\r\n00:00:01,000 --> 00:00:02,500\r\n<i>Привет</i>\r\nмир\r\n\r\n2\r\n00:01:00,00 --> 00:01:01,5\r\n{\\an8}Сверху\r\n\r\n";
        let c = parse(srt, "srt");
        assert_eq!(c.len(), 2);
        assert_eq!((c[0].start, c[0].end, c[0].text.as_str()), (1000, 2500, "Привет\nмир"));
        assert_eq!((c[1].start, c[1].end, c[1].text.as_str()), (60_000, 61_500, "Сверху"));
    }

    #[test]
    fn webvtt() {
        let vtt = "WEBVTT\n\nNOTE x\n\nid1\n00:05.000 --> 00:06.000 align:start\nОдин\n\n01:00:00.250 --> 01:00:01.000\nДва";
        let c = parse(vtt, "vtt");
        assert_eq!(c.len(), 2);
        assert_eq!((c[0].start, c[0].end), (5000, 6000));
        assert_eq!(c[1].start, 3_600_250);
    }

    #[test]
    fn ass() {
        let ass = "[Script Info]\nTitle: x\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
                   Dialogue: 0,0:00:03.50,0:00:05.00,Default,,0,0,0,,{\\b1}Жирный,\\Nсо запятой\n\
                   Comment: 0,0:00:06.00,0:00:07.00,Default,,0,0,0,,нет";
        let c = parse(ass, "ass");
        assert_eq!(c.len(), 1);
        assert_eq!((c[0].start, c[0].end), (3500, 5000));
        assert_eq!(c[0].text, "Жирный,\nсо запятой");
    }

    #[test]
    fn helpers() {
        assert_eq!(vtt_time(3_723_004), "01:02:03.004");
        assert_eq!(vtt_escape("a --> <b>"), "a --&gt; &lt;b&gt;");
        assert_eq!(lang_from_name("film", "film.rus"), "rus");
        assert_eq!(lang_from_name("film", "film"), "");
        assert_eq!(lang_from_name("film", "film.forced"), "");
    }
}
