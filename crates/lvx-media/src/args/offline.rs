//! Assembling a file from pieces, as fast as the computer can: the pieces
//! come one after another on stdin in the intermediate format, with
//! timestamps of the finished video ([`at_offset`]).

use std::path::Path;

use lvx_core::config::{AudioFormat, EncoderConfig, RateControl, VideoFormat};
use lvx_core::video::{Container, ExportFormat, PRESETS, VideoCodec};

use super::encoder::{EncodeJob, GfxInput, filter_graph, video_codec_args};
use super::{base_args, fps_str, secs, sv};

#[derive(Debug, Clone)]
pub struct OfflineJob<'a> {
    /// The frame of the file (what the pieces were normalised to).
    pub video: &'a VideoFormat,
    pub audio: &'a AudioFormat,
    pub format: &'a ExportFormat,
    /// ffmpeg's encoder: [`cpu_encoder`] or one of [`gpu_encoders`].
    pub encoder: &'a str,
    /// Local port the graphics frames come from (raw RGBA), if there are any.
    pub gfx_port: Option<u16>,
    pub duration_ms: i64,
    pub out: &'a str,
    pub loglevel: &'a str,
}

/// Move a decoder's output to `offset_s` of the finished video.
pub fn at_offset(mut args: Vec<String>, offset_s: f64) -> Vec<String> {
    let out = args.pop();
    // a new decoder starts its packet counters anew: say so, or the packet
    // before the joint is taken for a damaged one and lost
    args.extend(sv(&["-mpegts_flags", "+initial_discontinuity", "-output_ts_offset", &format!("{offset_s:.6}")]));
    args.extend(out);
    args
}

pub fn cpu_encoder(codec: VideoCodec) -> &'static str {
    match codec {
        VideoCodec::H264 => "libx264",
        VideoCodec::H265 => "libx265",
    }
}

/// Encoders of graphics cards, the preferred first.
pub fn gpu_encoders(codec: VideoCodec) -> &'static [&'static str] {
    match codec {
        VideoCodec::H264 => &["h264_nvenc", "h264_qsv", "h264_amf", "h264_videotoolbox", "h264_vaapi"],
        VideoCodec::H265 => &["hevc_nvenc", "hevc_qsv", "hevc_amf", "hevc_videotoolbox", "hevc_vaapi"],
    }
}

/// The settings of `f` in the terms of `encoder`.
fn settings(f: &ExportFormat, encoder: &str) -> EncoderConfig {
    let x26 = encoder.starts_with("libx26");
    let speed = PRESETS.iter().position(|p| *p == f.preset).unwrap_or(2);
    let of = |fast: &str, medium: &str, slow: &str| match speed {
        0..=3 => fast.to_string(),
        4..=5 => medium.to_string(),
        _ => slow.to_string(),
    };
    EncoderConfig {
        preset: if encoder.ends_with("_nvenc") {
            of("p4", "p5", "p7")
        } else if encoder.ends_with("_amf") {
            of("speed", "balanced", "quality")
        } else if x26 {
            f.preset.clone()
        } else {
            // Quick Sync begins at `veryfast`; the others have no presets
            PRESETS[speed.max(2)].into()
        },
        rate_control: RateControl::Quality,
        // NVENC's scale is about 4 steps finer: the same number gives a
        // file twice the size of x264's
        crf: if encoder.ends_with("_nvenc") { (f.crf + 4).min(51) } else { f.crf },
        tune: String::new(),
        scene_cut: true,
        pix_fmt: if x26 { "yuv420p" } else { "nv12" }.into(),
        ..Default::default()
    }
}

fn device(encoder: &str) -> Vec<String> {
    if encoder.ends_with("_vaapi") { sv(&["-vaapi_device", "/dev/dri/renderD128"]) } else { vec![] }
}

/// A few frames encoded to nowhere exactly as the file would be: a card may
/// have the encoder and still not take the frame size or a setting.
pub fn probe_args(video: &VideoFormat, format: &ExportFormat, encoder: &str) -> Vec<String> {
    let mut args = base_args("error");
    args.extend(device(encoder));
    let source = format!("color=s={}x{}:r={}", video.width, video.height, fps_str(video.fps));
    args.extend(sv(&["-f", "lavfi", "-i", &source, "-frames:v", "5"]));
    if encoder.ends_with("_vaapi") {
        args.extend(sv(&["-vf", "format=nv12,hwupload"]));
    }
    let (audio, settings) = (AudioFormat::default(), settings(format, encoder));
    args.extend(video_codec_args(&encode_job(video, &audio, &settings, encoder, None, "error")));
    args.extend(sv(&["-f", "null", "-"]));
    args
}

fn encode_job<'a>(
    video: &'a VideoFormat,
    audio: &'a AudioFormat,
    encoder: &'a EncoderConfig,
    video_codec: &'a str,
    gfx_port: Option<u16>,
    loglevel: &'a str,
) -> EncodeJob<'a> {
    EncodeJob {
        channel: "",
        video,
        audio,
        encoder,
        video_codec,
        outputs: &[],
        record_feed: None,
        gfx: gfx_port.map(|port| GfxInput { port, audio_port: 0, fps: video.fps }),
        preview: None,
        listen: None,
        loglevel,
        monitor: None,
    }
}

pub fn offline_args(j: &OfflineJob) -> Vec<String> {
    let encoder = settings(j.format, j.encoder);
    let e = encode_job(j.video, j.audio, &encoder, j.encoder, j.gfx_port, j.loglevel);
    let mut args = base_args(j.loglevel);
    args.retain(|a| a != "-nostdin"); // stdin carries the pieces
    args.extend(sv(&["-y", "-nostats", "-progress", "pipe:1", "-stats_period", "0.5"]));
    args.extend(device(j.encoder));
    // the pieces' timestamps are right as they are: a gap (a piece that
    // broke off) is filled, not closed up
    args.extend(sv(&["-dts_delta_threshold", "1000000", "-fflags", "+genpts+discardcorrupt", "-reinit_filter", "0"]));
    args.extend(sv(&["-f", "mpegts", "-i", "pipe:0"]));
    if let Some(port) = j.gfx_port {
        let size = format!("{}x{}", j.video.width, j.video.height);
        args.extend(sv(&["-f", "rawvideo", "-pix_fmt", "rgba", "-video_size", &size, "-framerate", &fps_str(j.video.fps)]));
        args.extend(sv(&["-i", &format!("tcp://127.0.0.1:{port}")]));
        // the overlay graph expects the graphics' sound as well
        args.extend(sv(&["-f", "lavfi", "-i", "anullsrc=r=48000:cl=stereo"]));
    }
    args.extend(sv(&["-filter_complex", &filter_graph(&e), "-map", "[vout]", "-map", "[aout]"]));
    args.extend(video_codec_args(&e));
    args.extend(sv(&["-c:a", "aac", "-b:a", &j.format.audio_bitrate]));
    args.extend(sv(&["-ar", &j.audio.sample_rate.to_string(), "-ac", &j.audio.channels.to_string()]));
    args.extend(sv(&["-t", &secs(j.duration_ms)]));
    if j.format.codec == VideoCodec::H265 && j.format.container != Container::Mkv {
        args.extend(sv(&["-tag:v", "hvc1"]));
    }
    args.extend(muxer(j.format.container));
    args.push(j.out.to_string());
    args
}

fn muxer(c: Container) -> Vec<String> {
    match c {
        Container::Mp4 => sv(&["-movflags", "+faststart", "-f", "mp4"]),
        Container::Mov => sv(&["-movflags", "+faststart", "-f", "mov"]),
        Container::Mkv => sv(&["-f", "matroska"]),
    }
}

/// A stretch of a file for [`copy_args`].
#[derive(Debug, Clone, PartialEq)]
pub struct Cut {
    pub file: std::path::PathBuf,
    pub from_ms: i64,
    pub to_ms: i64,
}

/// The list of the concat demuxer.
pub fn concat_list(cuts: &[Cut]) -> String {
    let mut s = String::from("ffconcat version 1.0\n");
    for c in cuts {
        let p = c.file.to_string_lossy().replace('\\', "/").replace('\'', r"'\''");
        s.push_str(&format!("file 'file:{p}'\ninpoint {}\noutpoint {}\n", secs(c.from_ms), secs(c.to_ms)));
    }
    s
}

/// Join stretches of recordings without encoding again; the cuts fall on
/// keyframes.
pub fn copy_args(list: &Path, container: Container, out: &str, loglevel: &str) -> Vec<String> {
    let mut a = base_args(loglevel);
    a.extend(sv(&["-y", "-nostats", "-progress", "pipe:1", "-f", "concat", "-safe", "0", "-i", &list.to_string_lossy()]));
    a.extend(sv(&["-map", "0:v:0", "-map", "0:a:0?", "-c", "copy", "-avoid_negative_ts", "make_zero"]));
    a.extend(muxer(container));
    a.push(out.to_string());
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(format: ExportFormat, gfx_port: Option<u16>) -> String {
        let encoder = cpu_encoder(format.codec);
        args_with(format, encoder, gfx_port)
    }

    fn args_with(format: ExportFormat, encoder: &str, gfx_port: Option<u16>) -> String {
        let (v, a) = (VideoFormat::default(), AudioFormat::default());
        offline_args(&OfflineJob {
            video: &v,
            audio: &a,
            format: &format,
            encoder,
            gfx_port,
            duration_ms: 90_000,
            out: "out.mp4",
            loglevel: "error",
        })
        .join(" ")
    }

    #[test]
    fn a_file_with_graphics() {
        let s = args(ExportFormat::default(), Some(4000));
        assert!(s.contains("-i pipe:0") && s.contains("tcp://127.0.0.1:4000"), "{s}");
        assert!(s.contains("overlay=") && s.contains("-c:v libx264 -preset veryfast") && s.contains("-crf 20"), "{s}");
        assert!(s.contains("-t 90.000") && s.ends_with("-movflags +faststart -f mp4 out.mp4"), "{s}");
        assert!(!s.contains("zerolatency") && !s.contains("-re ") && !s.contains("tee"), "{s}");
    }

    #[test]
    fn without_graphics_there_is_nothing_to_overlay() {
        let s = args(ExportFormat { codec: VideoCodec::H265, ..Default::default() }, None);
        assert!(!s.contains("tcp://") && !s.contains("overlay") && !s.contains("anullsrc"), "{s}");
        assert!(s.contains("-c:v libx265") && s.contains("-tag:v hvc1"), "{s}");
    }

    #[test]
    fn a_graphics_card_gets_settings_of_its_own() {
        let of = |preset: &str| ExportFormat { preset: preset.into(), ..Default::default() };
        let s = args_with(of("veryfast"), "h264_nvenc", Some(4000));
        assert!(s.contains("-c:v h264_nvenc -preset p4 -rc vbr -cq 24 -b:v 0") && s.contains("-pix_fmt nv12"), "{s}");
        assert!(!s.contains("-crf") && !s.contains("-tune"), "{s}");
        assert!(args_with(of("medium"), "h264_nvenc", None).contains("-preset p5 "));
        assert!(args_with(of("slow"), "h264_nvenc", None).contains("-preset p7 "));
        assert!(args_with(of("ultrafast"), "h264_qsv", None).contains("-preset veryfast -global_quality 20"));
        assert!(args_with(of("slower"), "h264_amf", None).contains("-quality quality -rc cqp -qp_i 20 -qp_p 20 -qp_b 20"));
        let s = args_with(ExportFormat { codec: VideoCodec::H265, crf: 50, ..Default::default() }, "hevc_nvenc", None);
        assert!(s.contains("-c:v hevc_nvenc") && s.contains("-cq 51") && s.contains("-tag:v hvc1"), "{s}");
        assert!(!args_with(of("medium"), "hevc_amf", None).contains("-qp_b"));
    }

    #[test]
    fn vaapi_takes_frames_from_the_card() {
        let s = args_with(ExportFormat::default(), "h264_vaapi", None);
        assert!(s.contains("-vaapi_device /dev/dri/renderD128") && s.contains("format=nv12,hwupload[vout]"), "{s}");
        assert!(!s.contains("-pix_fmt"), "{s}");
    }

    #[test]
    fn the_test_encode_is_like_the_file() {
        let v = VideoFormat { width: 3840, height: 2160, ..Default::default() };
        let s = probe_args(&v, &ExportFormat::default(), "h264_nvenc").join(" ");
        assert!(s.contains("color=s=3840x2160:r=25") && s.contains("-cq 24") && s.ends_with("-f null -"), "{s}");
    }

    #[test]
    fn pieces_take_their_place() {
        let s = at_offset(sv(&["-f", "mpegts", "pipe:1"]), 12.48).join(" ");
        assert_eq!(s, "-f mpegts -mpegts_flags +initial_discontinuity -output_ts_offset 12.480000 pipe:1");
    }

    #[test]
    fn copy_list_escapes_quotes() {
        let l = concat_list(&[Cut { file: r"D:\it's\a.mp4".into(), from_ms: 1500, to_ms: 4000 }]);
        assert_eq!(l, "ffconcat version 1.0\nfile 'file:D:/it'\\''s/a.mp4'\ninpoint 1.500\noutpoint 4.000\n");
    }
}
