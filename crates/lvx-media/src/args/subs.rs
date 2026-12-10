//! Burning subtitles into the picture with libass (`subtitles` filter).

use lvx_core::config::SubtitleConfig;

use super::secs;

/// Subtitles burned into one decoded item.
#[derive(Debug, Clone, PartialEq)]
pub struct BurnSubs {
    /// Subtitle file, or the media file itself for an embedded stream.
    pub file: String,
    /// Subtitle stream of `file` (`si=`), for embedded subtitles.
    pub stream: Option<u32>,
    /// Channel style ([`force_style`]); `None` for ASS / SSA sources,
    /// which keep their own styling.
    pub style: Option<String>,
    /// Extra font folders (libass `fontsdir`; the first one is used).
    pub fonts_dir: Option<String>,
}

/// libass script height of plain (SubRip / WebVTT) subtitles converted by
/// FFmpeg: sizes in `force_style` are in these units.
const SCRIPT_HEIGHT: f32 = 288.0;

/// Channel style as `force_style` for libass; sizes are given for a
/// 1080-line picture.
pub fn force_style(c: &SubtitleConfig) -> String {
    let px = |v: f32| (v * SCRIPT_HEIGHT / 1080.0 * 10.0).round() / 10.0;
    let colour = ass_colour(&c.color, 0);
    let mut s = vec![
        format!("FontName={}", c.font.trim()),
        format!("FontSize={}", px(c.size as f32)),
        format!("PrimaryColour={colour}"),
        format!("MarginV={}", px(c.margin_v as f32).round() as i64),
        "Alignment=2".into(),
    ];
    if c.background {
        // opaque box; libass paints it with the outline colour
        s.push("BorderStyle=3".into());
        s.push(format!("Outline={}", px(8.0)));
        s.push("OutlineColour=&H60000000".into());
        s.push("Shadow=0".into());
    } else {
        s.push("BorderStyle=1".into());
        s.push(format!("Outline={}", px(c.outline)));
        s.push("OutlineColour=&H00000000".into());
        s.push("Shadow=0".into());
    }
    s.join(",")
}

/// `#RRGGBB` → `&HAABBGGRR` (alpha 0 = opaque).
fn ass_colour(c: &str, alpha: u8) -> String {
    let hex = c.trim().trim_start_matches('#');
    let hex: String = match hex.len() {
        3 => hex.chars().flat_map(|ch| [ch, ch]).collect(),
        6 | 8 => hex[..6].to_string(),
        _ => "FFFFFF".into(),
    };
    if !hex.chars().all(|ch| ch.is_ascii_hexdigit()) {
        return "&H00FFFFFF".into();
    }
    format!("&H{alpha:02X}{}{}{}", &hex[4..6], &hex[2..4], &hex[0..2]).to_ascii_uppercase()
}

/// A value inside a filter of a `-filter_complex` graph: escaped once for
/// the filter's option list and once for the graph.
pub fn filter_value(v: &str) -> String {
    let v = v.replace('\\', "/");
    let mut opt = String::new();
    for c in v.chars() {
        if matches!(c, '\\' | '\'' | ':') {
            opt.push('\\');
        }
        opt.push(c);
    }
    let mut out = String::new();
    for c in opt.chars() {
        if matches!(c, '\\' | '\'' | '[' | ']' | ',' | ';') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Filters before and after the scaling of the item's video chain. The
/// media starts at `seek_ms`, so timestamps are moved to media time for
/// libass and back afterwards.
pub fn burn_filters(b: &BurnSubs, seek_ms: i64) -> (Option<String>, String) {
    let mut f = format!("subtitles=filename={}", filter_value(&b.file));
    if let Some(si) = b.stream {
        f.push_str(&format!(":si={si}"));
    }
    if let Some(dir) = &b.fonts_dir {
        f.push_str(&format!(":fontsdir={}", filter_value(dir)));
    }
    if let Some(style) = &b.style {
        f.push_str(&format!(":force_style={}", filter_value(style)));
    }
    if seek_ms > 0 { (Some(format!("setpts=PTS+{}/TB", secs(seek_ms))), format!("{f},setpts=PTS-STARTPTS")) } else { (None, f) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escaping() {
        assert_eq!(filter_value(r"C:\Media\a.srt"), r"C\\:/Media/a.srt");
        assert_eq!(filter_value("it's [1],x"), r"it\\\'s \[1\]\,x");
    }

    #[test]
    fn colours() {
        assert_eq!(ass_colour("#FF8000", 0), "&H000080FF");
        assert_eq!(ass_colour("#fff", 0x80), "&H80FFFFFF");
        assert_eq!(ass_colour("junk", 0), "&H00FFFFFF");
    }

    #[test]
    fn style_and_seek() {
        let c = SubtitleConfig::default();
        let b =
            BurnSubs { file: "D:/m/a.mkv".into(), stream: Some(1), style: Some(force_style(&c)), fonts_dir: Some("D:/tv/fonts".into()) };
        let (pre, post) = burn_filters(&b, 90_000);
        assert_eq!(pre.as_deref(), Some("setpts=PTS+90.000/TB"));
        assert!(
            post.starts_with(r"subtitles=filename=D\\:/m/a.mkv:si=1:fontsdir=D\\:/tv/fonts:force_style=FontName=Arial\,FontSize=12.8"),
            "{post}"
        );
        assert!(post.ends_with(",setpts=PTS-STARTPTS"));
        let styled = BurnSubs { stream: None, style: None, fonts_dir: None, ..b };
        let (pre, post) = burn_filters(&styled, 0);
        assert_eq!(pre, None);
        assert_eq!(post, r"subtitles=filename=D\\:/m/a.mkv");
    }
}
