//! Video editor: changes rendered into a new file of the library — trim,
//! hidden areas (a logo blurred, pixelated, painted over), crop, sound and
//! fades. Coordinates are fractions of the source picture (0 … 1), times
//! are milliseconds of the source file.

use serde::{Deserialize, Serialize};

use super::display::Crop;
use crate::Ms;

/// How a region of the picture is hidden.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RegionMode {
    /// Soft blur (good for logos on a busy picture).
    #[default]
    Blur,
    /// Large squares.
    Pixelate,
    /// Solid colour.
    Fill,
    /// Fill from the surrounding pixels (ffmpeg `delogo`): almost invisible
    /// on calm backgrounds.
    Delogo,
}

/// A rectangle hidden on the picture.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Region {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    #[serde(default)]
    pub mode: RegionMode,
    /// 0 … 1: blur radius / square size.
    #[serde(default = "half")]
    pub strength: f32,
    /// `Fill` colour (`#RRGGBB`).
    #[serde(default = "black")]
    pub color: String,
    /// Shown only from / until this time of the source; `None` = whole clip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_ms: Option<Ms>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_ms: Option<Ms>,
}

fn half() -> f32 {
    0.5
}
fn black() -> String {
    "#000000".into()
}

impl Region {
    /// The rectangle kept inside the picture, at least 1 % in size.
    pub fn clamped(&self) -> (f32, f32, f32, f32) {
        let x = self.x.clamp(0.0, 0.99);
        let y = self.y.clamp(0.0, 0.99);
        let w = self.w.clamp(0.01, 1.0 - x);
        let h = self.h.clamp(0.01, 1.0 - y);
        (x, y, w, h)
    }
}

/// Everything the editor changes. Default = the file as it is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct EditSpec {
    /// Start of the kept part (ms of the source).
    #[serde(default)]
    pub start_ms: Ms,
    /// End of the kept part; `None` = to the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_ms: Option<Ms>,
    /// Independent source-time audio window. None follows the video trim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_start_ms: Option<Ms>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_end_ms: Option<Ms>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_fade_in_ms: Option<Ms>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_fade_out_ms: Option<Ms>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub regions: Vec<Region>,
    /// Edges cut off, percent of the source (applied after the regions).
    #[serde(default, skip_serializing_if = "Crop::is_empty")]
    pub crop: Crop,
    /// Remove the sound.
    #[serde(default)]
    pub mute: bool,
    /// Gain in dB.
    #[serde(default)]
    pub volume_db: f32,
    /// Fades from / to black and silence.
    #[serde(default)]
    pub fade_in_ms: Ms,
    #[serde(default)]
    pub fade_out_ms: Ms,
    /// Parts cut out of the middle (`[start, end]` ms of the source), e.g.
    /// SponsorBlock segments; the rest is joined.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cuts: Vec<[Ms; 2]>,
}

impl EditSpec {
    pub fn is_empty(&self) -> bool {
        *self == EditSpec::default()
    }

    /// The kept part `(start, end)` within a source of `duration` ms.
    pub fn range(&self, duration: Ms) -> (Ms, Ms) {
        let end = self.end_ms.filter(|e| *e > 0).unwrap_or(duration);
        let end = if duration > 0 { end.min(duration) } else { end };
        let start = self.start_ms.clamp(0, end.max(0));
        (start, end)
    }

    /// With cuts inside the kept part: the pieces left, in ms from the
    /// start of the kept part (`None` = no cut falls inside it).
    pub fn pieces(&self, duration: Ms) -> Option<Vec<(Ms, Ms)>> {
        let (s, e) = self.range(duration);
        let cuts: Vec<(Ms, Ms)> = self.cuts.iter().map(|[a, b]| ((*a).max(s) - s, (*b).min(e) - s)).collect();
        let cuts = super::web::merged(&cuts, e - s);
        if cuts.is_empty() {
            return None;
        }
        let mut out = Vec::new();
        let mut at = 0;
        for (a, b) in cuts {
            if a - at >= 40 {
                out.push((at, a));
            }
            at = b;
        }
        if e - s - at >= 40 {
            out.push((at, e - s));
        }
        Some(out)
    }

    /// Everything of the source left out of the result: the trimmed ends
    /// and the cuts (source ms, merged).
    pub fn removed(&self, duration: Ms) -> Vec<(Ms, Ms)> {
        let (s, e) = self.range(duration);
        let mut v = vec![(0, s), (e, duration)];
        v.extend(self.cuts.iter().map(|[a, b]| ((*a).max(s), (*b).min(e))));
        super::web::merged(&v, duration)
    }

    /// Length of the result.
    pub fn output_ms(&self, duration: Ms) -> Ms {
        match self.pieces(duration) {
            Some(p) => p.iter().map(|(a, b)| b - a).sum(),
            None => {
                let (s, e) = self.range(duration);
                e - s
            }
        }
    }

    /// Problems that make rendering pointless.
    pub fn validate(&self, duration: Ms) -> Result<(), String> {
        let (s, e) = self.range(duration);
        if e - s < 100 {
            return Err("the kept part is too short".into());
        }
        if self.output_ms(duration) < 100 {
            return Err("almost nothing is left after the cuts".into());
        }
        if self.cuts.len() > 64 {
            return Err("too many cuts (64 at most)".into());
        }
        if self.regions.len() > 16 {
            return Err("too many hidden areas (16 at most)".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn range_and_validation() {
        let e = EditSpec { start_ms: 2_000, end_ms: Some(50_000), ..Default::default() };
        assert_eq!(e.range(10_000), (2_000, 10_000));
        assert!(e.validate(10_000).is_ok());
        let bad = EditSpec { start_ms: 9_990, ..Default::default() };
        assert!(bad.validate(10_000).is_err());
        assert!(EditSpec::default().is_empty());
    }

    #[test]
    fn cuts_inside_the_kept_part() {
        let e = EditSpec {
            start_ms: 10_000,
            end_ms: Some(100_000),
            cuts: vec![[0, 15_000], [50_000, 60_000], [95_000, 200_000]],
            ..Default::default()
        };
        assert_eq!(e.pieces(120_000), Some(vec![(5_000, 40_000), (50_000, 85_000)]));
        assert_eq!(e.output_ms(120_000), 70_000);
        assert_eq!(e.removed(120_000), vec![(0, 15_000), (50_000, 60_000), (95_000, 120_000)]);
        let none = EditSpec { cuts: vec![[200_000, 210_000]], ..Default::default() };
        assert_eq!(none.pieces(100_000), None);
        let all = EditSpec { cuts: vec![[0, 100_000]], ..Default::default() };
        assert!(all.validate(100_000).is_err());
    }

    #[test]
    fn region_defaults_and_clamp() {
        let r: Region = serde_json::from_str(r#"{"x":0.9,"y":-1,"w":0.5,"h":0}"#).unwrap();
        assert_eq!(r.mode, RegionMode::Blur);
        assert_eq!(r.color, "#000000");
        let (x, y, w, h) = r.clamped();
        assert_eq!((x, y), (0.9, 0.0));
        assert!((w - 0.1).abs() < 1e-6 && (h - 0.01).abs() < 1e-6);
    }
}
