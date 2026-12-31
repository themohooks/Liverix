//! Encoder: reads the intermediate stream on stdin, overlays graphics,
//! encodes and pushes to all outputs; writes an MJPEG preview to stdout.

use lvx_core::config::{AudioFormat, EncoderConfig, MonitorConfig, OutputTarget, RateControl, VideoFormat};

use super::filters::sync_resample;
use super::outputs::{record_feed_slave, tee_slave};
use super::{base_args, fps_str, sv};

/// Graphics overlay input (raw RGBA frames over TCP from the engine).
#[derive(Debug, Clone, PartialEq)]
pub struct GfxInput {
    pub port: u16,
    pub audio_port: u16,
    pub fps: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PreviewOut {
    pub width: u32,
    pub fps: f64,
}

#[derive(Debug, Clone)]
pub struct EncodeJob<'a> {
    pub channel: &'a str,
    pub video: &'a VideoFormat,
    pub audio: &'a AudioFormat,
    pub encoder: &'a EncoderConfig,
    /// Concrete video codec (after resolving `auto`).
    pub video_codec: &'a str,
    pub outputs: &'a [OutputTarget],
    /// Local port of the recorder: the encoder feeds it a copy of the
    /// output (always while it runs, so recording settings never need an
    /// encoder restart).
    pub record_feed: Option<u16>,
    pub gfx: Option<GfxInput>,
    pub preview: Option<PreviewOut>,
    /// Local port of air listening (`lvx_engine::channel::monitor`):
    /// a copy of the final audio as raw PCM, s16le 48 kHz stereo.
    pub listen: Option<u16>,
    pub loglevel: &'a str,
    /// Analysis of the output (silence, black, frozen picture, loudness):
    /// its filters report through the log, see [`monitor_loglevel`].
    pub monitor: Option<&'a MonitorConfig>,
}

/// Log level with level tags, at least `info`: the analysis filters report
/// at that level, and the tags keep their lines apart from real problems.
pub fn monitor_loglevel(configured: &str) -> String {
    let level = configured.rsplit('+').next().unwrap_or("warning").trim();
    let level = if matches!(level, "verbose" | "debug" | "trace") { level } else { "info" };
    format!("level+{level}")
}

pub fn encoder_args(j: &EncodeJob) -> Vec<String> {
    let v = j.video;
    let loglevel = if j.monitor.is_some() { monitor_loglevel(j.loglevel) } else { j.loglevel.to_string() };
    let mut args = base_args(&loglevel);
    args.retain(|a| a != "-nostdin"); // stdin carries the stream
    args.extend(sv(&["-nostats", "-progress", "pipe:2", "-stats_period", "1"]));
    if j.video_codec.ends_with("_vaapi") {
        args.extend(sv(&["-vaapi_device", "/dev/dri/renderD128"]));
    }
    // input 0: intermediate stream (already paced by the decoders)
    // items are normalised identically: never rebuild the filter graph on a
    // stream change (that would reset the synchronisation filters).
    // The format is known in advance, so probe a fraction of a second: the
    // default 5 MB probe swallows ~10 s of a live stream before the first
    // output (frozen picture at start, as-run inflated, recording late).
    args.extend(sv(&[
        "-fflags",
        "+genpts+discardcorrupt",
        "-reinit_filter",
        "0",
        "-probesize",
        "200000",
        "-analyzeduration",
        "200000",
        "-f",
        "mpegts",
        "-i",
        "pipe:0",
    ]));
    // input 1: graphics
    if let Some(g) = &j.gfx {
        args.extend(sv(&[
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-video_size",
            &format!("{}x{}", v.width, v.height),
            "-framerate",
            &fps_str(g.fps),
            "-i",
            &format!("tcp://127.0.0.1:{}", g.port),
        ]));
    }
    if let Some(g) = &j.gfx {
        // Keep the demuxer's default queue. Some distributed FFmpeg builds
        // reject thread_queue_size on inputs, preventing the encoder starting.
        args.extend(sv(&["-f", "f32le", "-ar", "48000", "-ac", "2", "-i", &format!("tcp://127.0.0.1:{}", g.audio_port)]));
    }
    args.extend(sv(&["-filter_complex", &filter_graph(j)]));
    args.extend(sv(&["-map", "[vout]", "-map", "[aout]"]));
    if j.audio.second_lang.is_some() {
        args.extend(sv(&["-map", "[aout2]"]));
    }
    args.extend(lang_tags(j));
    args.extend(video_codec_args(j));
    // Main output only: the preview has its own frame rate and must never
    // contribute bytes or synchronization losses to broadcast statistics.
    args.extend(sv(&[
        "-stats_enc_pre:v:0",
        "pipe:2",
        "-stats_enc_pre_fmt:v:0",
        "LVX_FRAME {ni}",
        "-stats_enc_post",
        "pipe:2",
        "-stats_enc_post_fmt",
        "LVX_PACKET {sidx} {size}",
    ]));
    args.extend(sv(&[
        "-c:a",
        &j.encoder.audio_codec,
        "-b:a",
        &j.encoder.audio_bitrate,
        "-ar",
        &j.audio.sample_rate.to_string(),
        "-ac",
        &j.audio.channels.to_string(),
    ]));
    args.extend(j.encoder.extra_args.iter().cloned());
    args.extend(sv(&["-flags", "+global_header", "-f", "tee", &tee_spec(j)]));
    // outputs with a quality of their own: separate encodes of the same picture
    for (k, o) in profiled(j).into_iter().enumerate() {
        let p = o.profile.as_ref().expect("profiled output");
        let mut e = j.encoder.clone();
        if !p.video_bitrate.trim().is_empty() {
            e.video_bitrate = p.video_bitrate.trim().to_string();
            e.maxrate = None;
            e.bufsize = None;
        }
        if !p.audio_bitrate.trim().is_empty() {
            e.audio_bitrate = p.audio_bitrate.trim().to_string();
        }
        args.extend(sv(&["-map", &format!("[vo{k}]"), "-map", &format!("[ao{k}]")]));
        if j.audio.second_lang.is_some() {
            args.extend(sv(&["-map", &format!("[ao2_{k}]")]));
        }
        args.extend(lang_tags(j));
        args.extend(video_codec_args_for(j, &e));
        args.extend(sv(&[
            "-c:a",
            &e.audio_codec,
            "-b:a",
            &e.audio_bitrate,
            "-ar",
            &j.audio.sample_rate.to_string(),
            "-ac",
            &j.audio.channels.to_string(),
        ]));
        args.extend(e.extra_args.iter().cloned());
        args.extend(sv(&["-flags", "+global_header", "-f", "tee", &single_audio_for_flv(j, tee_slave(o))]));
    }
    if let Some(p) = &j.preview {
        let _ = p;
        args.extend(sv(&["-map", "[pv]", "-an", "-c:v", "mjpeg", "-q:v", "6", "-f", "image2pipe", "pipe:1"]));
    }
    if let Some(port) = j.listen {
        args.extend(listen_args(port));
    }
    args
}

/// The air listening output: raw PCM to the engine on a local port, through
/// a queue of its own that drops data rather than wait and reconnects
/// after a failure. Listening must never hold the broadcast up.
fn listen_args(port: u16) -> Vec<String> {
    sv(&[
        "-map",
        "[alisten]",
        "-c:a",
        "pcm_s16le",
        "-f",
        "fifo",
        "-fifo_format",
        "s16le",
        "-attempt_recovery",
        "1",
        "-recover_any_error",
        "1",
        "-recovery_wait_time",
        "1",
        "-drop_pkts_on_overflow",
        "1",
        "-queue_size",
        "200",
        &format!("tcp://127.0.0.1:{port}"),
    ])
}

/// Language tags of the audio tracks (with a second language only): they
/// tell players which track is which.
fn lang_tags(j: &EncodeJob) -> Vec<String> {
    let Some(l) = &j.audio.second_lang else { return Vec::new() };
    let main = j.audio.preferred_lang.as_deref().and_then(lvx_core::media::lang_tag);
    [(0, main), (1, lvx_core::media::lang_tag(l))]
        .into_iter()
        .filter_map(|(k, tag)| tag.map(|t| sv(&[&format!("-metadata:s:a:{k}"), &format!("language={t}")])))
        .flatten()
        .collect()
}

/// FLV (RTMP) carries a single audio track: with two, it gets the first.
fn single_audio_for_flv(j: &EncodeJob, slave: String) -> String {
    if j.audio.second_lang.is_some() && slave.starts_with("[f=flv") {
        slave.replacen("[f=flv", r"[select=\'v,a\:0\':f=flv", 1)
    } else {
        slave
    }
}

/// Enabled outputs with a quality of their own.
fn profiled<'a>(j: &EncodeJob<'a>) -> Vec<&'a OutputTarget> {
    j.outputs.iter().filter(|o| o.enabled && o.profile.is_some()).collect()
}

pub(super) fn filter_graph(j: &EncodeJob) -> String {
    let mut parts: Vec<String> = Vec::new();
    // Keep the shared timeline repaired by the MPEG-TS demuxer at item
    // boundaries. Counting video frames and audio samples independently
    // turns every lost frame or partial audio packet into permanent drift.
    let fps = fps_str(j.video.fps);
    parts.push(format!("[0:v]fps={fps}:start_time=0[vin]"));
    let vbase = if j.gfx.is_some() {
        parts.push("[vin][1:v]overlay=x=0:y=0:eof_action=pass:repeatlast=1:format=auto,format=yuv420p[vmix]".into());
        "[vmix]"
    } else {
        parts.push("[vin]format=yuv420p[vmix]".into());
        "[vmix]"
    };
    let hw_tail = if j.video_codec.ends_with("_vaapi") { ",format=nv12,hwupload" } else { "" };
    let own = profiled(j);
    let branches = 1 + own.len() + usize::from(j.preview.is_some()) + usize::from(j.monitor.is_some());
    if branches == 1 {
        parts.push(format!("{vbase}null{hw_tail}[vout]"));
    } else {
        let mut labels = String::from("[venc]");
        for k in 0..own.len() {
            labels.push_str(&format!("[vp{k}]"));
        }
        if j.preview.is_some() {
            labels.push_str("[vprev]");
        }
        if j.monitor.is_some() {
            labels.push_str("[vmon]");
        }
        parts.push(format!("{vbase}split={branches}{labels}"));
        parts.push(format!("[venc]null{hw_tail}[vout]"));
        for (k, o) in own.iter().enumerate() {
            let (w, h) = o.profile.as_ref().map_or((j.video.width, j.video.height), |p| p.size(j.video.width, j.video.height));
            parts.push(format!("[vp{k}]scale={w}:{h},setsar=1{hw_tail}[vo{k}]"));
        }
        if let Some(p) = &j.preview {
            parts.push(format!("[vprev]fps={},scale={}:-2[pv]", fps_str(p.fps), p.width));
        }
        if let Some(m) = j.monitor {
            // two small frames a second are plenty to see black and freezes
            parts.push(format!(
                "[vmon]fps=2,scale=160:-2,blackframe=amount=98:threshold=32,freezedetect=n=-60dB:d={},nullsink",
                secs_arg(m.freeze_secs)
            ));
        }
    }
    let gain = if j.audio.volume_db.abs() > 0.01 { format!("volume={:.2}dB,", j.audio.volume_db) } else { String::new() };
    // Resample against timestamps BEFORE any sample-count timestamp reset.
    // Fill/trim gaps and gently compensate clock drift on long broadcasts.
    let mut alabels: String = (0..own.len()).map(|k| format!("[ao{k}]")).collect();
    if j.monitor.is_some() {
        alabels.push_str("[amon]");
    }
    // air listening gets a PCM copy of the final audio
    if j.listen.is_some() {
        alabels.push_str("[alis0]");
    }
    let atail =
        if alabels.is_empty() { "anull[aout]".to_string() } else { format!("asplit={}[aout]{alabels}", alabels.matches('[').count() + 1) };
    if let Some(m) = j.monitor {
        parts.push(format!(
            "[amon]ebur128=framelog=info:peak=true,silencedetect=n={:.1}dB:d={},anullsink",
            m.silence_db.clamp(-120.0, 0.0),
            secs_arg(m.silence_secs)
        ));
    }
    // the second language track (decoders always carry it then) gets the
    // same overlay sound; outputs with a quality of their own get it too
    let dual = j.audio.second_lang.is_some();
    let atail2 = if own.is_empty() {
        "anull[aout2]".to_string()
    } else {
        let labels: String = (0..own.len()).map(|k| format!("[ao2_{k}]")).collect();
        format!("asplit={}[aout2]{labels}", own.len() + 1)
    };
    let tails: Vec<String> = if dual { vec![atail, atail2] } else { vec![atail] };
    if j.gfx.is_some() {
        let fan = if dual { "asplit=2[agfx][agfx2]" } else { "anull[agfx]" };
        parts.push(format!("[2:a]aresample={},{fan}", j.audio.sample_rate));
        for (k, tail) in tails.iter().enumerate() {
            let n = if k == 0 { "" } else { "2" };
            parts.push(format!("[0:a:{k}]{}[amain{n}]", sync_resample(j.audio.sample_rate)));
            if let Some(d) = j.audio.duck {
                // the inserted sound keys a compressor on the programme
                parts.push(format!("[agfx{n}]asplit=2[agkey{n}][agmix{n}]"));
                parts.push(format!("[amain{n}][agkey{n}]{}[aduck{n}]", d.filter()));
                parts.push(format!("[aduck{n}][agmix{n}]amix=inputs=2:duration=first:dropout_transition=0:normalize=0,{gain}{tail}"));
            } else {
                parts.push(format!("[amain{n}][agfx{n}]amix=inputs=2:duration=first:dropout_transition=0:normalize=0,{gain}{tail}"));
            }
        }
    } else {
        for (k, tail) in tails.iter().enumerate() {
            parts.push(format!("[0:a:{k}]{},{gain}{tail}", sync_resample(j.audio.sample_rate)));
        }
    }
    if j.listen.is_some() {
        parts.push("[alis0]aresample=48000,aformat=sample_fmts=s16:channel_layouts=stereo[alisten]".into());
    }
    parts.join(";")
}

/// Duration option of a detection filter, at least half a second.
fn secs_arg(s: f64) -> String {
    format!("{:.1}", if s.is_finite() { s.clamp(0.5, 3600.0) } else { 5.0 })
}

pub(super) fn video_codec_args(j: &EncodeJob) -> Vec<String> {
    video_codec_args_for(j, j.encoder)
}

fn video_codec_args_for(j: &EncodeJob, e: &EncoderConfig) -> Vec<String> {
    let codec = j.video_codec;
    let x26 = codec.starts_with("libx26");
    let (nvenc, amf, qsv, vaapi) = (codec.contains("nvenc"), codec.contains("amf"), codec.contains("qsv"), codec.ends_with("_vaapi"));
    let gop = ((j.video.fps * e.gop_seconds).round() as i64).max(1).to_string();
    let mut a = sv(&["-c:v", codec]);

    // speed / quality preset
    if nvenc {
        let preset = if e.preset.starts_with('p') && e.preset.len() == 2 { e.preset.clone() } else { "p4".into() };
        a.extend(sv(&["-preset", &preset]));
    } else if amf {
        let quality = if matches!(e.preset.as_str(), "speed" | "balanced" | "quality") { e.preset.as_str() } else { "speed" };
        a.extend(sv(&["-quality", quality]));
    } else if qsv || x26 {
        a.extend(sv(&["-preset", &e.preset]));
    }
    if x26 && !e.tune.trim().is_empty() {
        a.extend(sv(&["-tune", e.tune.trim()]));
    }
    if !e.profile.trim().is_empty() && !vaapi {
        a.extend(sv(&["-profile:v", e.profile.trim()]));
    }
    if !e.level.trim().is_empty() {
        a.extend(sv(&["-level", e.level.trim()]));
    }

    // rate control
    let maxrate = e.maxrate.clone().filter(|m| !m.trim().is_empty());
    let crf = e.crf.min(51).to_string();
    match e.rate_control {
        RateControl::Cbr => {
            if nvenc || amf {
                a.extend(sv(&["-rc", "cbr"]));
            }
            a.extend(sv(&["-b:v", &e.video_bitrate]));
            let maxrate = maxrate.unwrap_or_else(|| e.video_bitrate.clone());
            let bufsize = e.bufsize.clone().unwrap_or_else(|| double_rate(&maxrate));
            a.extend(sv(&["-maxrate", &maxrate, "-bufsize", &bufsize]));
        }
        RateControl::Vbr => {
            if nvenc {
                a.extend(sv(&["-rc", "vbr"]));
            } else if amf {
                a.extend(sv(&["-rc", "vbr_peak"]));
            }
            a.extend(sv(&["-b:v", &e.video_bitrate]));
            let maxrate = maxrate.unwrap_or_else(|| scale_rate(&e.video_bitrate, 1.5));
            let bufsize = e.bufsize.clone().unwrap_or_else(|| double_rate(&maxrate));
            a.extend(sv(&["-maxrate", &maxrate, "-bufsize", &bufsize]));
        }
        RateControl::Quality => {
            if nvenc {
                a.extend(sv(&["-rc", "vbr", "-cq", &crf, "-b:v", "0"]));
            } else if amf {
                a.extend(sv(&["-rc", "cqp", "-qp_i", &crf, "-qp_p", &crf]));
                // AMD's HEVC encoder has no B-frames, nor the option
                if codec.starts_with("h264") {
                    a.extend(sv(&["-qp_b", &crf]));
                }
            } else if qsv {
                a.extend(sv(&["-global_quality", &crf]));
            } else if vaapi {
                a.extend(sv(&["-rc_mode", "CQP", "-qp", &crf]));
            } else if codec.ends_with("_videotoolbox") {
                // VideoToolbox uses 1…100, higher is better; it has no CRF.
                let quality = (100.0 - e.crf.min(51) as f64 * 99.0 / 51.0).round().to_string();
                a.extend(sv(&["-q:v", &quality]));
            } else {
                a.extend(sv(&["-crf", &crf]));
            }
            // capped: a quality target must not flood the uplink
            if let Some(m) = maxrate {
                let bufsize = e.bufsize.clone().unwrap_or_else(|| double_rate(&m));
                a.extend(sv(&["-maxrate", &m, "-bufsize", &bufsize]));
            }
        }
    }

    // frame structure
    if e.scene_cut {
        a.extend(sv(&["-g", &gop]));
    } else {
        a.extend(sv(&["-g", &gop, "-keyint_min", &gop]));
        if x26 {
            a.extend(sv(&["-sc_threshold", "0"]));
        } else if nvenc {
            a.extend(sv(&["-no-scenecut", "1"]));
        }
    }
    if let Some(bf) = e.bframes {
        a.extend(sv(&["-bf", &bf.min(16).to_string()]));
    }
    if e.threads > 0 {
        a.extend(sv(&["-threads", &e.threads.to_string()]));
    }
    if !vaapi {
        let pix = if e.pix_fmt.trim().is_empty() { "yuv420p" } else { e.pix_fmt.trim() };
        a.extend(sv(&["-pix_fmt", pix]));
    }
    a
}

/// "3000k" × 1.5 → "4500k".
fn scale_rate(r: &str, k: f64) -> String {
    let r = r.trim();
    let (num, unit) = r.split_at(r.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(r.len()));
    match num.parse::<f64>() {
        Ok(n) => format!("{}{unit}", (n * k).round() as i64),
        Err(_) => r.to_string(),
    }
}

/// "3000k" → "6000k" (bufsize default = 2 × maxrate).
fn double_rate(r: &str) -> String {
    scale_rate(r, 2.0)
}

fn tee_spec(j: &EncodeJob) -> String {
    let mut slaves: Vec<String> =
        j.outputs.iter().filter(|o| o.enabled && o.profile.is_none()).map(|o| single_audio_for_flv(j, tee_slave(o))).collect();
    if let Some(port) = j.record_feed {
        slaves.push(record_feed_slave(port));
    }
    if slaves.is_empty() {
        // nothing configured: still run the pipeline (preview, monitoring)
        slaves.push("[f=null]-".into());
    }
    slaves.join("|")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires FFmpeg with libx264"]
    async fn graphics_and_pcm_inputs_encode_with_preview() {
        struct Files(std::path::PathBuf);
        impl Drop for Files {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let files = Files(std::env::temp_dir().join(format!("lvx-encoder-gfx-{}", std::process::id())));
        std::fs::create_dir_all(&files.0).unwrap();
        let rgba = files.0.join("overlay.rgba");
        let pcm = files.0.join("overlay.f32le");
        std::fs::write(&rgba, vec![0_u8; 160 * 90 * 4 * 10]).unwrap();
        std::fs::write(&pcm, vec![0_u8; 48000 * 2 * 4]).unwrap();
        let e = EncoderConfig::default();
        let v = VideoFormat { width: 160, height: 90, fps: 10.0, ..Default::default() };
        let a = AudioFormat::default();
        let mut j = job(&e, &v, &a, &[]);
        j.preview = Some(PreviewOut { width: 80, fps: 5.0 });
        let mut args = encoder_args(&j);
        let first = args.iter().position(|s| s == "-fflags").unwrap();
        let last = args.iter().position(|s| s == "pipe:0").unwrap() + 1;
        args.splice(
            first..last,
            ["-t", "1", "-f", "lavfi", "-i", "testsrc2=size=160x90:rate=10[out0];sine=sample_rate=48000[out1]"].map(str::to_string),
        );
        for arg in &mut args {
            if arg == "tcp://127.0.0.1:40000" {
                *arg = rgba.to_str().unwrap().to_owned();
            } else if arg == "tcp://127.0.0.1:12346" {
                *arg = pcm.to_str().unwrap().to_owned();
            }
        }
        let output = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            crate::process::command("ffmpeg").args(args).kill_on_drop(true).output(),
        )
        .await
        .expect("graphics encoder stalled")
        .unwrap();
        let log = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{log}");
        assert!(log.contains("LVX_PACKET"), "no encoded broadcast packets: {log}");
        assert!(output.stdout.starts_with(&[0xff, 0xd8]), "no JPEG preview: {log}");
    }

    #[tokio::test]
    #[ignore = "requires FFmpeg with libx264"]
    async fn live_telemetry_counts_filter_drops_and_excludes_preview_packets() {
        let e = EncoderConfig::default();
        let v = VideoFormat { width: 160, height: 90, fps: 10.0, ..Default::default() };
        let a = AudioFormat::default();
        let mut j = job(&e, &v, &a, &[]);
        j.gfx = None;
        j.preview = Some(PreviewOut { width: 80, fps: 5.0 });
        let mut args = encoder_args(&j);
        let first = args.iter().position(|s| s == "-fflags").unwrap();
        let last = args.iter().position(|s| s == "pipe:0").unwrap() + 1;
        // Deliberately reduce 25 input fps to 10 before encoding. These
        // losses are invisible to FFmpeg's aggregate drop_frames counter.
        args.splice(
            first..last,
            ["-t", "2", "-f", "lavfi", "-i", "testsrc2=size=160x90:rate=25[out0];sine=sample_rate=48000[out1]"].map(str::to_string),
        );
        let output = crate::process::command("ffmpeg").args(args).output().await.unwrap();
        let log = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{log}");
        assert!(log.contains("bitrate=N/A"), "tee progress should reproduce the missing bitrate: {log}");
        let mut p = crate::progress::ProgressParser::default();
        for line in log.lines() {
            p.feed(line);
        }
        let stats = p.sample(std::time::Duration::from_secs(2), std::time::Duration::from_secs(2));
        assert!(stats.bitrate_kbps > 0.0);
        assert_eq!(stats.fps, 10.0, "preview packets must not add 5 fps to broadcast statistics");
        assert!(stats.sync_drop_frames >= 25, "fps filter losses were not counted: {stats:?}");
        assert_eq!(stats.sync_dup_frames, 0);
        assert_eq!(stats.drop_frames, 0, "this case must reproduce hidden filter drops");
    }

    fn job<'a>(e: &'a EncoderConfig, v: &'a VideoFormat, a: &'a AudioFormat, outs: &'a [OutputTarget]) -> EncodeJob<'a> {
        EncodeJob {
            channel: "main",
            video: v,
            audio: a,
            encoder: e,
            video_codec: &e.video_codec,
            outputs: outs,
            record_feed: None,
            gfx: Some(GfxInput { port: 40000, fps: 10.0, audio_port: 12346 }),
            preview: Some(PreviewOut { width: 480, fps: 5.0 }),
            listen: None,
            loglevel: "warning",
            monitor: None,
        }
    }

    #[test]
    fn videotoolbox_quality_uses_apple_scale_without_x264_options() {
        let e = EncoderConfig { rate_control: RateControl::Quality, ..Default::default() };
        let (v, a) = (VideoFormat::default(), AudioFormat::default());
        let mut j = job(&e, &v, &a, &[]);
        j.video_codec = "h264_videotoolbox";
        let s = encoder_args(&j).join(" ");
        assert!(s.contains("-q:v "));
        assert!(!s.contains("-crf") && !s.contains("-preset") && !s.contains("-tune"));
    }

    #[test]
    fn full_pipeline() {
        let (e, v, a) = (EncoderConfig::default(), VideoFormat::default(), AudioFormat::default());
        let outs = vec![OutputTarget::new("yt", "rtmp://x/live/key")];
        let s = encoder_args(&job(&e, &v, &a, &outs)).join(" ");
        assert!(
            s.contains("-fflags +genpts+discardcorrupt -reinit_filter 0 -probesize 200000 -analyzeduration 200000 -f mpegts -i pipe:0")
        );
        assert!(!s.contains("-re "));
        assert!(s.contains("-i tcp://127.0.0.1:40000"));
        assert!(s.contains("overlay=x=0:y=0"));
        assert!(s.contains("-f f32le -ar 48000 -ac 2 -i tcp://127.0.0.1:12346"));
        assert!(!s.contains("-thread_queue_size"));
        assert!(s.contains("amix=inputs=2:duration=first:dropout_transition=0:normalize=0"));
        assert!(s.contains("[vprev]fps=5,scale=480:-2[pv]"));
        assert!(s.contains("-c:v libx264 -preset veryfast -tune zerolatency -b:v 3000k -maxrate 3000k -bufsize 6000k -g 50"));
        assert!(s.contains("-f tee [f=flv:onfail=ignore:use_fifo=1:") && s.contains("]rtmp://x/live/key"));
        assert!(s.ends_with("-f image2pipe pipe:1"));
        assert!(!s.contains("-nostdin"));
    }

    #[test]
    fn ducking_keys_the_programme_by_the_overlay_sound() {
        let (e, v) = (EncoderConfig::default(), VideoFormat::default());
        let a = AudioFormat { duck: Some(lvx_core::config::Ducking::default()), ..Default::default() };
        let mut j = job(&e, &v, &a, &[]);
        j.gfx = Some(GfxInput { port: 1, audio_port: 2, fps: 25.0 });
        let g = filter_graph(&j);
        assert!(g.contains("[agfx]asplit=2[agkey][agmix]"), "{g}");
        assert!(g.contains("[amain][agkey]sidechaincompress=threshold=0.01:ratio=1.75:attack=60:release=700:makeup=1[aduck]"), "{g}");
        assert!(g.contains("[aduck][agmix]amix=inputs=2"), "{g}");
    }

    #[test]
    fn output_with_own_quality_keeps_the_second_language_track() {
        let (e, v) = (EncoderConfig::default(), VideoFormat::default());
        let a = AudioFormat { preferred_lang: Some("ru".into()), second_lang: Some("en".into()), ..Default::default() };
        let mut srt = OutputTarget::new("srt", "srt://1.2.3.4:9000");
        srt.profile = Some(lvx_core::config::OutputProfile { height: 360, ..Default::default() });
        let outs = [OutputTarget::new("yt", "rtmp://a/live/key"), srt];
        let j = job(&e, &v, &a, &outs);
        let s = encoder_args(&j).join(" ");
        assert!(s.contains("-map [vo0] -map [ao0] -map [ao2_0] -metadata:s:a:0 language=rus -metadata:s:a:1 language=eng"), "{s}");
        let g = filter_graph(&j);
        assert!(g.contains("asplit=2[aout2][ao2_0]"), "{g}");
    }

    #[test]
    fn second_language_track_goes_to_all_but_rtmp() {
        let (e, v) = (EncoderConfig::default(), VideoFormat::default());
        let a = AudioFormat { preferred_lang: Some("ru".into()), second_lang: Some("en, de".into()), ..Default::default() };
        let outs = [OutputTarget::new("yt", "rtmp://a/live/key"), OutputTarget::new("srt", "srt://1.2.3.4:9000")];
        let mut j = job(&e, &v, &a, &outs);
        j.gfx = Some(GfxInput { port: 1, audio_port: 2, fps: 25.0 });
        let s = encoder_args(&j).join(" ");
        assert!(s.contains("-map [vout] -map [aout] -map [aout2] -metadata:s:a:0 language=rus -metadata:s:a:1 language=eng"), "{s}");
        assert!(s.contains(r"[select=\'v,a\:0\':f=flv:onfail=ignore:use_fifo=1"), "{s}");
        let g = filter_graph(&j);
        assert!(g.contains("[2:a]aresample=48000,asplit=2[agfx][agfx2]"), "{g}");
        assert!(g.contains("[0:a:1]aresample=48000:async=1000"), "{g}");
        assert!(g.contains("[amain2][agfx2]amix=inputs=2:duration=first:dropout_transition=0:normalize=0,anull[aout2]"), "{g}");
    }

    #[test]
    fn air_monitor_gets_a_pcm_copy_of_the_final_audio() {
        let (e, v, a) = (EncoderConfig::default(), VideoFormat::default(), AudioFormat { volume_db: -3.0, ..Default::default() });
        let mut j = job(&e, &v, &a, &[]);
        j.listen = Some(41000);
        let s = encoder_args(&j).join(" ");
        // after the mix and the volume, split before encoding
        assert!(
            s.contains(
                "volume=-3.00dB,asplit=2[aout][alis0];[alis0]aresample=48000,aformat=sample_fmts=s16:channel_layouts=stereo[alisten]"
            ),
            "{s}"
        );
        assert!(s.contains("-map [vout] -map [aout]"));
        assert!(s.ends_with("-map [alisten] -c:a pcm_s16le -f fifo -fifo_format s16le -attempt_recovery 1 -recover_any_error 1 -recovery_wait_time 1 -drop_pkts_on_overflow 1 -queue_size 200 tcp://127.0.0.1:41000"));
        j.listen = None;
        assert!(!encoder_args(&j).join(" ").contains("alis"));
    }

    #[test]
    fn nvenc_and_no_outputs() {
        let e = EncoderConfig { video_codec: "h264_nvenc".into(), ..Default::default() };
        let (v, a) = (VideoFormat::default(), AudioFormat::default());
        let mut j = job(&e, &v, &a, &[]);
        j.gfx = None;
        j.preview = None;
        let s = encoder_args(&j).join(" ");
        assert!(s.contains("-c:v h264_nvenc -preset p4 -rc cbr"));
        assert!(s.contains("[vin]format=yuv420p[vmix]"));
        assert!(s.contains("[0:v]fps=25:start_time=0[vin]"));
        assert!(s.contains("[0:a:0]aresample=48000:async=1000:first_pts=0"));
        assert!(s.contains("-f tee [f=null]-"));
        assert_eq!(double_rate("2.5M"), "5M");
    }

    #[test]
    fn output_with_own_quality() {
        use lvx_core::config::OutputProfile;
        let (e, v, a) = (EncoderConfig::default(), VideoFormat::default(), AudioFormat::default());
        let low = OutputProfile { height: 720, video_bitrate: "1500k".into(), audio_bitrate: "96k".into() };
        let outs = vec![
            OutputTarget::new("yt", "rtmp://x/live/key"),
            OutputTarget { profile: Some(low), ..OutputTarget::new("vk", "rtmp://y/live/key") },
        ];
        let s = encoder_args(&job(&e, &v, &a, &outs)).join(" ");
        assert!(s.contains("[vmix]split=3[venc][vp0][vprev]"), "{s}");
        assert!(s.contains("[vp0]scale=1280:720,setsar=1[vo0]"), "{s}");
        assert!(s.contains("anull,asplit=2[aout][ao0]") || s.contains("asplit=2[aout][ao0]"), "{s}");
        // the shared encode goes to the other outputs only
        let main = s.split("-map [vo0]").next().unwrap();
        assert!(main.contains("]rtmp://x/live/key") && !main.contains("rtmp://y"));
        let own = s.split("-map [vo0]").nth(1).unwrap();
        assert!(own.starts_with(" -map [ao0] -c:v libx264"), "{own}");
        assert!(own.contains("-b:v 1500k -maxrate 1500k -bufsize 3000k"), "{own}");
        assert!(own.contains("-c:a aac -b:a 96k"), "{own}");
        assert!(own.contains("-f tee [f=flv:onfail=ignore:use_fifo=1:") && own.contains("]rtmp://y/live/key"));
        assert!(s.ends_with("-f image2pipe pipe:1"));
    }

    #[test]
    fn output_analysis() {
        let (e, v, a) = (EncoderConfig::default(), VideoFormat::default(), AudioFormat::default());
        let m = MonitorConfig::default();
        let mut j = job(&e, &v, &a, &[]);
        j.monitor = Some(&m);
        let args = encoder_args(&j);
        assert_eq!(args[..4], ["-hide_banner", "-loglevel", "level+info", "-nostats"].map(String::from)[..], "{args:?}");
        let s = args.join(" ");
        assert!(s.contains("split=3[venc][vprev][vmon]"), "{s}");
        assert!(s.contains("[vmon]fps=2,scale=160:-2,blackframe=amount=98:threshold=32,freezedetect=n=-60dB:d=10.0,nullsink"), "{s}");
        assert!(s.contains("asplit=2[aout][amon]"), "{s}");
        assert!(s.contains("[amon]ebur128=framelog=info:peak=true,silencedetect=n=-50.0dB:d=5.0,anullsink"), "{s}");
        assert_eq!(monitor_loglevel("repeat+debug"), "level+debug");
        assert_eq!(monitor_loglevel("error"), "level+info");
    }

    #[tokio::test]
    #[ignore = "requires FFmpeg"]
    async fn live_analysis_reports_silence_black_and_freeze() {
        let e = EncoderConfig { video_codec: "mpeg2video".into(), audio_codec: "mp2".into(), ..Default::default() };
        let v = VideoFormat { width: 160, height: 90, fps: 10.0, ..Default::default() };
        let a = AudioFormat::default();
        let m = MonitorConfig { silence_secs: 1.0, freeze_secs: 1.0, black_secs: 1.0, ..Default::default() };
        let outs = [OutputTarget { format: Some("null".into()), ..OutputTarget::new("null", "-") }];
        let mut j = job(&e, &v, &a, &outs);
        j.video_codec = "mpeg2video";
        j.gfx = None;
        j.preview = None;
        j.monitor = Some(&m);
        let mut args = encoder_args(&j);
        let first = args.iter().position(|s| s == "-fflags").unwrap();
        let last = args.iter().position(|s| s == "pipe:0").unwrap() + 1;
        args.splice(
            first..last,
            ["-t", "4", "-f", "lavfi", "-i", "color=black:size=160x90:rate=10[out0];anullsrc=r=48000:cl=stereo[out1]"].map(str::to_string),
        );
        let output = crate::process::command("ffmpeg").args(args).output().await.unwrap();
        let log = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{log}");
        let mut p = crate::progress::ProgressParser::default();
        let signal_lines = log.lines().filter(|l| p.feed_signal(l)).count();
        assert!(signal_lines > 10, "{log}");
        let s = p.sample(std::time::Duration::from_secs(4), std::time::Duration::from_secs(1)).signal;
        assert!(s.monitored, "{s:?}\n{log}");
        assert!(s.short_lufs.is_some_and(|l| l < -70.0), "{s:?}");
        // silence and the freeze end with the stream at EOF
        for key in ["silence_start:", "freeze_start:", "pblack:"] {
            assert!(log.contains(key), "{key}: {log}");
        }
    }

    #[test]
    fn deep_settings() {
        let (v, a) = (VideoFormat::default(), AudioFormat::default());
        let e = EncoderConfig {
            rate_control: RateControl::Quality,
            crf: 20,
            maxrate: Some("6000k".into()),
            profile: "high".into(),
            level: "4.1".into(),
            tune: String::new(),
            bframes: Some(2),
            scene_cut: true,
            threads: 4,
            ..Default::default()
        };
        let s = encoder_args(&job(&e, &v, &a, &[])).join(" ");
        assert!(s.contains("-c:v libx264 -preset veryfast -profile:v high -level 4.1 -crf 20 -maxrate 6000k -bufsize 12000k -g 50 -bf 2 -threads 4 -pix_fmt yuv420p"), "{s}");
        assert!(!s.contains("-tune"));
        assert!(!s.contains("-sc_threshold"));

        let e = EncoderConfig { video_codec: "h264_nvenc".into(), rate_control: RateControl::Vbr, ..Default::default() };
        let s = encoder_args(&job(&e, &v, &a, &[])).join(" ");
        assert!(
            s.contains("-c:v h264_nvenc -preset p4 -rc vbr -b:v 3000k -maxrate 4500k -bufsize 9000k -g 50 -keyint_min 50 -no-scenecut 1"),
            "{s}"
        );
    }
}
