//! Assembling a file from pieces, as fast as the computer can: the pieces
//! come one after another on stdin in the intermediate format, with
//! timestamps of the finished video ([`at_offset`]).

use std::path::Path;

use lvx_core::config::{AudioFormat, EncoderConfig, RateControl, VideoFormat};
use lvx_core::video::{Container, ExportFormat, VideoCodec};

use super::encoder::{EncodeJob, GfxInput, filter_graph, video_codec_args};
use super::{base_args, fps_str, secs, sv};

#[derive(Debug, Clone)]
pub struct OfflineJob<'a> {
    /// The frame of the file (what the pieces were normalised to).
    pub video: &'a VideoFormat,
    pub audio: &'a AudioFormat,
    pub format: &'a ExportFormat,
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

pub fn offline_args(j: &OfflineJob) -> Vec<String> {
    let codec = match j.format.codec {
        VideoCodec::H264 => "libx264",
        VideoCodec::H265 => "libx265",
    };
    let encoder = EncoderConfig {
        preset: j.format.preset.clone(),
        rate_control: RateControl::Quality,
        crf: j.format.crf,
        tune: String::new(),
        scene_cut: true,
        ..Default::default()
    };
    let e = EncodeJob {
        channel: "",
        video: j.video,
        audio: j.audio,
        encoder: &encoder,
        video_codec: codec,
        outputs: &[],
        record_feed: None,
        gfx: j.gfx_port.map(|port| GfxInput { port, audio_port: 0, fps: j.video.fps }),
        preview: None,
        listen: None,
        loglevel: j.loglevel,
        monitor: None,
    };
    let mut args = base_args(j.loglevel);
    args.retain(|a| a != "-nostdin"); // stdin carries the pieces
    args.extend(sv(&["-y", "-nostats", "-progress", "pipe:1", "-stats_period", "0.5"]));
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
        let (v, a) = (VideoFormat::default(), AudioFormat::default());
        offline_args(&OfflineJob {
            video: &v,
            audio: &a,
            format: &format,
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
