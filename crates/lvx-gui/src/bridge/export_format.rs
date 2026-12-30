//! File format of a finished video as the form shows it: indexes of lists.
//! A value the lists do not have (set through the API) is kept as an extra
//! line, so that saving the form never changes it by itself.

use lvx_core::video::{Container, Device, ExportFormat, VideoCodec};
use slint::{ModelRc, SharedString};

use super::{Ctx, vec_model};
use crate::shell::FormatForm;

const SIZES: [(u32, u32, &str); 5] = [
    (3840, 2160, "3840×2160 (4K)"),
    (1920, 1080, "1920×1080 (Full HD)"),
    (1280, 720, "1280×720 (HD)"),
    (1080, 1920, "1080×1920 (вертикальное)"),
    (1080, 1080, "1080×1080 (квадрат)"),
];
const RATES: [f64; 5] = [24.0, 25.0, 30.0, 50.0, 60.0];
const QUALITIES: [(u32, &str); 3] = [(17, "Высокое"), (20, "Хорошее"), (25, "Меньше файл")];
const SPEEDS: [(&str, &str); 3] = [("veryfast", "Быстро"), ("medium", "Обычно"), ("slow", "Медленно, файл меньше")];
const SOUNDS: [&str; 4] = ["128k", "192k", "256k", "320k"];

/// What the lists offer, in order.
pub struct Choices {
    sizes: Vec<((u32, u32), String)>,
    rates: Vec<(f64, String)>,
    qualities: Vec<(u32, String)>,
    speeds: Vec<(String, String)>,
    sounds: Vec<(String, String)>,
}

/// The lines of a list and the index of `v` (added when it is not there).
fn with_value<T: PartialEq>(list: &mut Vec<(T, String)>, v: T, name: String) {
    if !list.iter().any(|(x, _)| *x == v) {
        list.push((v, name));
    }
}

fn index<T: PartialEq>(list: &[(T, String)], v: &T) -> i32 {
    list.iter().position(|(x, _)| x == v).map_or(0, |i| i as i32)
}

fn at<T: Clone>(list: &[(T, String)], i: i32) -> T {
    list.get(i.max(0) as usize).unwrap_or(&list[0]).0.clone()
}

fn texts<T>(list: &[(T, String)]) -> ModelRc<SharedString> {
    vec_model(list.iter().map(|(_, t)| t.as_str().into()).collect())
}

fn rate(v: f64) -> String {
    let t = format!("{v:.3}");
    t.trim_end_matches('0').trim_end_matches('.').replace('.', ",")
}

fn sound(v: &str) -> String {
    match v.strip_suffix('k') {
        Some(n) => format!("{n} кбит/с"),
        None => format!("{v} бит/с"),
    }
}

impl Choices {
    /// The usual lines plus the values of `f`; `channel`: size and rate of
    /// the channel, for the "as the channel" lines.
    pub fn new(f: &ExportFormat, channel: Option<(u32, u32, f64)>) -> Self {
        let as_channel = |v: Option<String>| v.map_or("Как у канала".to_string(), |v| format!("Как у канала ({v})"));
        let mut c = Choices {
            sizes: std::iter::once(((0, 0), as_channel(channel.map(|(w, h, _)| format!("{w}×{h}")))))
                .chain(SIZES.iter().map(|(w, h, t)| ((*w, *h), t.to_string())))
                .collect(),
            rates: std::iter::once((0.0, as_channel(channel.map(|(_, _, r)| rate(r)))))
                .chain(RATES.iter().map(|r| (*r, rate(*r))))
                .collect(),
            qualities: QUALITIES.iter().map(|(q, t)| (*q, t.to_string())).collect(),
            speeds: SPEEDS.iter().map(|(p, t)| (p.to_string(), t.to_string())).collect(),
            sounds: SOUNDS.iter().map(|s| (s.to_string(), sound(s))).collect(),
        };
        with_value(&mut c.sizes, (f.width, f.height), format!("{}×{}", f.width, f.height));
        with_value(&mut c.rates, f.fps, rate(f.fps));
        with_value(&mut c.qualities, f.crf, format!("CRF {}", f.crf));
        with_value(&mut c.speeds, f.preset.clone(), f.preset.clone());
        with_value(&mut c.sounds, f.audio_bitrate.clone(), sound(&f.audio_bitrate));
        c
    }

    pub fn form(&self, f: &ExportFormat) -> FormatForm {
        FormatForm {
            container: Container::ALL.iter().position(|c| *c == f.container).unwrap_or(0) as i32,
            codec: VideoCodec::ALL.iter().position(|c| *c == f.codec).unwrap_or(0) as i32,
            device: Device::ALL.iter().position(|d| *d == f.device).unwrap_or(0) as i32,
            size: index(&self.sizes, &(f.width, f.height)),
            fps: index(&self.rates, &f.fps),
            quality: index(&self.qualities, &f.crf),
            speed: index(&self.speeds, &f.preset),
            audio: index(&self.sounds, &f.audio_bitrate),
        }
    }

    pub fn format(&self, f: &FormatForm) -> ExportFormat {
        let (width, height) = at(&self.sizes, f.size);
        ExportFormat {
            container: Container::ALL.get(f.container as usize).copied().unwrap_or_default(),
            codec: VideoCodec::ALL.get(f.codec as usize).copied().unwrap_or_default(),
            device: Device::ALL.get(f.device as usize).copied().unwrap_or_default(),
            width,
            height,
            fps: at(&self.rates, f.fps),
            crf: at(&self.qualities, f.quality),
            preset: at(&self.speeds, f.speed),
            audio_bitrate: at(&self.sounds, f.audio),
        }
    }

    pub fn sizes(&self) -> ModelRc<SharedString> {
        texts(&self.sizes)
    }

    pub fn rates(&self) -> ModelRc<SharedString> {
        texts(&self.rates)
    }

    pub fn qualities(&self) -> ModelRc<SharedString> {
        texts(&self.qualities)
    }

    pub fn speeds(&self) -> ModelRc<SharedString> {
        texts(&self.speeds)
    }

    pub fn sounds(&self) -> ModelRc<SharedString> {
        texts(&self.sounds)
    }

    /// One line about `f`, for a folded block.
    pub fn summary(&self, f: &FormatForm) -> String {
        let v = self.format(f);
        let size = self.sizes.get(f.size.max(0) as usize).map(|(_, t)| t.clone()).unwrap_or_default();
        let codec = match v.codec {
            VideoCodec::H264 => "H.264",
            VideoCodec::H265 => "H.265",
        };
        let device = if v.device == Device::Gpu { " · видеокарта" } else { "" };
        format!("{} · {codec} · {size}{device}", v.container.extension().to_uppercase())
    }
}

/// Size and rate of the channel's picture, when its configuration is known.
pub fn channel(c: &Ctx) -> Option<(u32, u32, f64)> {
    let v = &c.channel_config.as_ref()?["video"];
    Some((v["width"].as_u64()? as u32, v["height"].as_u64()? as u32, v["fps"].as_f64()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_form_keeps_every_format() {
        let custom = ExportFormat {
            container: Container::Mov,
            codec: VideoCodec::H265,
            device: Device::Gpu,
            width: 720,
            height: 576,
            fps: 29.97,
            crf: 31,
            preset: "slower".into(),
            audio_bitrate: "96k".into(),
        };
        for f in [ExportFormat::default(), custom, ExportFormat { width: 1280, height: 720, fps: 50.0, ..Default::default() }] {
            let c = Choices::new(&f, Some((1920, 1080, 25.0)));
            assert_eq!(c.format(&c.form(&f)), f);
        }
    }

    #[test]
    fn lists_have_no_doubles_and_name_the_channel() {
        let c = Choices::new(&ExportFormat::default(), Some((1920, 1080, 25.0)));
        assert_eq!(c.sizes.len(), SIZES.len() + 1);
        assert_eq!(c.sizes[0].1, "Как у канала (1920×1080)");
        assert_eq!(c.rates[0].1, "Как у канала (25)");
        assert_eq!(rate(29.97), "29,97");
        assert_eq!(c.summary(&c.form(&ExportFormat::default())), "MP4 · H.264 · Как у канала (1920×1080)");
        let gpu = ExportFormat { device: Device::Gpu, width: 1280, height: 720, ..Default::default() };
        assert_eq!(c.summary(&c.form(&gpu)), "MP4 · H.264 · 1280×720 (HD) · видеокарта");
    }
}
