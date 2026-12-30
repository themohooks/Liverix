//! Puts an [`Assembly`] together: a decoder for every piece, one after
//! another, into one encoder that writes the file.

use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use lvx_core::media::MediaDisplay;
use lvx_core::video::Device;
use lvx_media::args::Pace;
use lvx_media::args::decoder::{DecodeJob, InputKind, decoder_args};
use lvx_media::args::offline::{Cut, OfflineJob, at_offset, concat_list, copy_args, cpu_encoder, offline_args};
use lvx_media::args::slate::slate_args;
use lvx_media::process::{Decoder, background_command};
use lvx_media::progress::{EncoderStats, ProgressParser};

use super::graphics::{Feed, Painter};
use super::{Assembly, Piece, Source, check_space, frames_ms};
use crate::channel::job;
use crate::jobs::JobCtl;

/// The encoder may take this long to finish the file (moving the index to
/// the front of a big one).
const FINISH: Duration = Duration::from_secs(1800);

/// One frame takes no longer than this.
const STILL: Duration = Duration::from_secs(20);

/// Writes `a` to `out`; what is not as it should be comes back as warnings.
pub async fn render(a: Assembly, ffmpeg: &str, loglevel: &str, out: &Path, ctl: &JobCtl) -> Result<Vec<String>, String> {
    if a.pieces.is_empty() {
        return Err("there is nothing to export".into());
    }
    let gpu = match a.format.device {
        Device::Cpu => return attempt(&Arc::new(a), None, ffmpeg, loglevel, out, ctl).await,
        Device::Gpu => {
            ctl.progress(0.0, "поиск видеокарты");
            lvx_media::hw::gpu_encoder(ffmpeg, &a.data.config.video, &a.format).await
        }
    };
    ctl.check()?;
    on_gpu(Arc::new(a), gpu, ffmpeg, loglevel, out, ctl).await
}

/// With `gpu` (ffmpeg's encoder), or on the processor when there is none or
/// it fails: a busy or broken card must not cost the user the file.
pub(super) async fn on_gpu(
    a: Arc<Assembly>,
    gpu: Option<&str>,
    ffmpeg: &str,
    loglevel: &str,
    out: &Path,
    ctl: &JobCtl,
) -> Result<Vec<String>, String> {
    let why = match gpu {
        None => "no graphics card here can encode this video; the processor did it".to_string(),
        Some(_) => match attempt(&a, gpu, ffmpeg, loglevel, out, ctl).await {
            Err(e) if !ctl.cancelled() && check_space(out.parent().unwrap_or(out)).is_ok() => {
                tracing::warn!(encoder = gpu, "export on the graphics card failed, starting over on the processor: {e}");
                format!("the graphics card failed ({e}); the processor made the video")
            }
            done => return done,
        },
    };
    let mut warnings = attempt(&a, None, ffmpeg, loglevel, out, ctl).await?;
    warnings.insert(0, why);
    Ok(warnings)
}

async fn attempt(
    a: &Arc<Assembly>,
    gpu: Option<&str>,
    ffmpeg: &str,
    loglevel: &str,
    out: &Path,
    ctl: &JobCtl,
) -> Result<Vec<String>, String> {
    let total = a.duration_ms();
    let what = if gpu.is_some() { "сборка видео на видеокарте" } else { "сборка видео" };
    ctl.progress(0.0, what);
    let feed = if Painter::idle(a) { None } else { Some(Feed::spawn(a.clone()).map_err(|e| format!("graphics: {e}"))?) };
    let args = offline_args(&OfflineJob {
        video: &a.data.config.video,
        audio: &a.data.config.audio,
        format: &a.format,
        encoder: gpu.unwrap_or_else(|| cpu_encoder(a.format.codec)),
        gfx_port: feed.as_ref().map(|f| f.port),
        duration_ms: total,
        out: &out.to_string_lossy(),
        loglevel,
    });
    let mut enc = Encoder::spawn(ffmpeg, &args, true, what)?;
    let done = assemble(a, &mut enc, ffmpeg, loglevel, out, total, ctl).await;
    // the graphics thread waits for the encoder: end that first
    let done = match done {
        Ok(w) => enc.finish(total, ctl).await.map(|()| w),
        Err(e) => {
            enc.kill().await;
            Err(enc.reason().await.filter(|_| !ctl.cancelled()).map_or(e, |r| format!("ffmpeg: {r}")))
        }
    };
    let gfx = match feed {
        Some(f) => tokio::task::spawn_blocking(move || f.finish()).await.unwrap_or_default(),
        None => vec![],
    };
    let mut warnings = done?;
    warnings.extend(gfx);
    Ok(warnings)
}

async fn assemble(
    a: &Assembly,
    enc: &mut Encoder,
    ffmpeg: &str,
    loglevel: &str,
    out: &Path,
    total: i64,
    ctl: &JobCtl,
) -> Result<Vec<String>, String> {
    let fps = a.data.config.video.fps.max(1.0);
    let mut warnings = Vec::new();
    let mut at = 0u64;
    for (p, frames) in a.pieces.iter().zip(a.frames()) {
        let offset = at as f64 / fps;
        let label = label(a, p);
        let slate = || {
            at_offset(slate_args(None, frames_ms(frames, fps), &a.data.config.video, &a.data.config.audio, loglevel, Pace::Offline), offset)
        };
        let args = match piece_args(a, p, loglevel) {
            Ok(args) => at_offset(args, offset),
            Err(e) => {
                warnings.push(format!("{label}: {e}; an empty picture stands in for it"));
                slate()
            }
        };
        match enc.play(ffmpeg, &args, out, total, ctl).await? {
            Played::Whole => {}
            Played::Broke(e) => warnings.push(format!("{label}: {e}")),
            Played::Nothing(e) => {
                warnings.push(format!("{label}: {e}; an empty picture stands in for it"));
                enc.play(ffmpeg, &slate(), out, total, ctl).await?;
            }
        }
        at += frames;
    }
    Ok(warnings)
}

/// The frame `offset_ms` into a piece under `overlay` (a PNG), as a JPEG.
pub async fn still(
    a: &Assembly,
    piece: usize,
    offset_ms: i64,
    overlay: &[u8],
    width: u32,
    ffmpeg: &str,
    loglevel: &str,
) -> Result<Vec<u8>, String> {
    let video = &a.data.config.video;
    let mut p = a.pieces.get(piece).ok_or("nothing to show")?.clone();
    // a few frames, as the first one may need the next to be decoded
    p.duration_ms = frames_ms(5, video.fps.max(1.0));
    match &mut p.source {
        Source::Item { offset_ms: o, .. } => *o += offset_ms,
        Source::Recorded { seek_ms, .. } => *seek_ms += offset_ms,
    }
    let args = piece_args(a, &p, loglevel)
        .unwrap_or_else(|_| slate_args(None, p.duration_ms, video, &a.data.config.audio, loglevel, Pace::Offline));
    let mut dec = Decoder::spawn_background(ffmpeg, &args, "still").map_err(|e| e.to_string())?;
    let mut ts = Vec::new();
    let read = tokio::time::timeout(STILL, dec.stdout.read_to_end(&mut ts)).await;
    if !matches!(read, Ok(Ok(_))) {
        dec.kill().await;
        return Err("ffmpeg timed out".into());
    }
    if ts.is_empty() {
        return Err(dec.error_text().unwrap_or_else(|| "could not be read".into()));
    }
    let png = std::env::temp_dir().join(format!("liverix-still-{}.png", uuid::Uuid::new_v4()));
    tokio::fs::write(&png, overlay).await.map_err(|e| format!("{}: {e}", png.display()))?;
    let done = compose(&ts, &png, width, ffmpeg).await;
    let _ = tokio::fs::remove_file(&png).await;
    done
}

async fn compose(ts: &[u8], png: &Path, width: u32, ffmpeg: &str) -> Result<Vec<u8>, String> {
    let mut cmd = background_command(ffmpeg);
    cmd.args(["-hide_banner", "-loglevel", "error", "-f", "mpegts", "-i", "pipe:0", "-i"]).arg(png);
    cmd.args(["-filter_complex", &format!("[0:v:0][1:v]overlay=eof_action=repeat,scale={}:-2[v]", width & !1)]);
    cmd.args(["-map", "[v]", "-frames:v", "1", "-q:v", "3", "-f", "image2", "-c:v", "mjpeg", "pipe:1"]);
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("ffmpeg: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("ffmpeg: no input")?;
    let feed = async {
        // it stops reading after the first frame
        let _ = stdin.write_all(ts).await;
        drop(stdin);
    };
    let work = async { tokio::join!(feed, child.wait_with_output()).1 };
    let o = tokio::time::timeout(STILL, work).await.map_err(|_| "ffmpeg timed out")?.map_err(|e| e.to_string())?;
    if o.stdout.is_empty() {
        return Err(String::from_utf8_lossy(&o.stderr).lines().last().unwrap_or("could not render a frame").to_string());
    }
    Ok(o.stdout)
}

fn label(a: &Assembly, p: &Piece) -> String {
    match &p.source {
        Source::Item { index, .. } => format!("«{}» ({})", a.items[*index].title, p.start.format("%H:%M:%S")),
        Source::Recorded { file, .. } => file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
    }
}

/// Decoder of one piece.
fn piece_args(a: &Assembly, p: &Piece, loglevel: &str) -> Result<Vec<String>, String> {
    match &p.source {
        Source::Item { index, offset_ms } => {
            let mut item = a.items[*index].clone();
            // a live source has nothing to show afterwards
            if a.data.library.get(&item.media).is_some_and(|m| m.is_url() || m.kind == lvx_core::media::MediaKind::Stream) {
                return Err("a live stream cannot be played again".into());
            }
            let end = offset_ms + p.duration_ms;
            if end < item.duration_ms {
                item.fade_out_ms = 0;
            }
            item.duration_ms = end;
            job::build(&a.data, &a.root, &item, *offset_ms, 0, loglevel, Pace::Offline).map_err(|e| e.to_string())
        }
        Source::Recorded { file, seek_ms, tracks } => {
            // the channel's loudness is in the recording already: take it
            // back out here, as the encoder puts it in for all pieces
            let mut audio = a.data.config.audio.clone();
            audio.normalize = false;
            let job = DecodeJob {
                input: file.to_string_lossy().into_owned(),
                kind: InputKind::File,
                seek_ms: *seek_ms,
                duration_ms: p.duration_ms,
                has_audio: *tracks > 0,
                audio_track: 0,
                second_track: None,
                volume_db: -audio.volume_db,
                fade_in_ms: 0,
                fade_out_ms: 0,
                display: MediaDisplay::default(),
                subtitles: None,
                radio: None,
            };
            Ok(decoder_args(&job, &a.data.config.video, &audio, loglevel, Pace::Offline))
        }
    }
}

enum Played {
    Whole,
    Broke(String),
    Nothing(String),
}

/// The ffmpeg that writes the file.
struct Encoder {
    child: Child,
    stdin: Option<ChildStdin>,
    stats: watch::Receiver<EncoderStats>,
    errors: Option<JoinHandle<String>>,
    checked: Instant,
    /// What it does, for the user.
    what: &'static str,
}

fn report(stats: &watch::Receiver<EncoderStats>, what: &str, total: i64, ctl: &JobCtl) {
    let s = stats.borrow();
    let f = if total > 0 { (s.out_time_ms as f32 / total as f32).clamp(0.0, 1.0) } else { 0.0 };
    let speed = if s.speed > 0.0 { format!(" · {:.1}×", s.speed) } else { String::new() };
    ctl.progress(f * 0.97, format!("{what}{speed}"));
}

impl Encoder {
    fn spawn(ffmpeg: &str, args: &[String], stdin: bool, what: &'static str) -> Result<Self, String> {
        let mut child = background_command(ffmpeg)
            .args(args)
            .stdin(if stdin { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("ffmpeg: {e}"))?;
        let (tx, stats) = watch::channel(EncoderStats::default());
        if let Some(out) = child.stdout.take() {
            tokio::spawn(async move {
                let mut parser = ProgressParser::default();
                let mut lines = BufReader::new(out).lines();
                while let Ok(Some(l)) = lines.next_line().await {
                    if let Some(s) = parser.feed(&l) {
                        let _ = tx.send(s);
                    }
                }
            });
        }
        let errors = child.stderr.take().map(|err| {
            tokio::spawn(async move {
                let mut lines = BufReader::new(err).lines();
                let mut last = String::new();
                while let Ok(Some(l)) = lines.next_line().await {
                    tracing::debug!(target: "ffmpeg", process = "export", "{l}");
                    if !l.trim().is_empty() {
                        last = l;
                    }
                }
                last
            })
        });
        Ok(Encoder { stdin: child.stdin.take(), child, stats, errors, checked: Instant::now(), what })
    }

    fn report(&self, total: i64, ctl: &JobCtl) {
        report(&self.stats, self.what, total, ctl);
    }

    /// Pass everything a decoder makes on to the encoder.
    async fn play(&mut self, ffmpeg: &str, args: &[String], out: &Path, total: i64, ctl: &JobCtl) -> Result<Played, String> {
        let mut dec = Decoder::spawn_background(ffmpeg, args, "export").map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; 256 * 1024];
        let mut bytes = 0u64;
        let mut tick = tokio::time::interval(Duration::from_millis(300));
        loop {
            // `read` keeps nothing back when the tick wins
            let n = tokio::select! {
                n = dec.stdout.read(&mut buf) => n.map_err(|e| e.to_string())?,
                _ = tick.tick() => {
                    self.tick(out, total, ctl)?;
                    continue;
                }
            };
            if n == 0 {
                break;
            }
            bytes += n as u64;
            let stdin = self.stdin.as_mut().ok_or("the encoder is closed")?;
            let write = stdin.write_all(&buf[..n]);
            tokio::pin!(write);
            // the encoder may be slow: keep an eye on the job meanwhile
            loop {
                tokio::select! {
                    w = &mut write => break w.map_err(|e| format!("the encoder stopped: {e}"))?,
                    _ = tick.tick() => {
                        ctl.check()?;
                        report(&self.stats, self.what, total, ctl);
                    }
                }
            }
        }
        let code = dec.wait_code().await.map_err(|e| e.to_string())?;
        let reason = || dec.error_text().unwrap_or_else(|| "could not be read".into());
        Ok(match (code, bytes) {
            (_, 0) => Played::Nothing(reason()),
            (0, _) => Played::Whole,
            _ => Played::Broke(reason()),
        })
    }

    fn tick(&mut self, out: &Path, total: i64, ctl: &JobCtl) -> Result<(), String> {
        ctl.check()?;
        self.report(total, ctl);
        if self.checked.elapsed() > Duration::from_secs(5) {
            self.checked = Instant::now();
            check_space(out.parent().unwrap_or(out))?;
        }
        Ok(())
    }

    /// No more input: wait for the end of the file.
    async fn finish(&mut self, total: i64, ctl: &JobCtl) -> Result<(), String> {
        drop(self.stdin.take());
        let started = Instant::now();
        let status = loop {
            match tokio::time::timeout(Duration::from_millis(300), self.child.wait()).await {
                Ok(s) => break s.map_err(|e| e.to_string())?,
                Err(_) if ctl.cancelled() || started.elapsed() > FINISH => {
                    self.kill().await;
                    return Err(if ctl.cancelled() { "cancelled".into() } else { "ffmpeg did not finish the file".into() });
                }
                Err(_) => self.report(total, ctl),
            }
        };
        if status.success() {
            return Ok(());
        }
        Err(self.reason().await.map_or_else(|| "ffmpeg failed".into(), |r| format!("ffmpeg: {r}")))
    }

    async fn kill(&mut self) {
        let _ = self.child.kill().await;
    }

    /// Its last words.
    async fn reason(&mut self) -> Option<String> {
        self.errors.take()?.await.ok().filter(|l| !l.is_empty())
    }
}

/// Join `cuts` without encoding.
pub async fn copy(
    cuts: &[Cut],
    container: lvx_core::video::Container,
    ffmpeg: &str,
    loglevel: &str,
    out: &Path,
    ctl: &JobCtl,
) -> Result<(), String> {
    let list = out.with_extension("ffconcat.part");
    std::fs::write(&list, concat_list(cuts)).map_err(|e| format!("{}: {e}", list.display()))?;
    let total = cuts.iter().map(|c| c.to_ms - c.from_ms).sum();
    let args = copy_args(&list, container, &out.to_string_lossy(), loglevel);
    let done = match Encoder::spawn(ffmpeg, &args, false, "сборка видео") {
        Ok(mut enc) => enc.finish(total, ctl).await,
        Err(e) => Err(e),
    };
    let _ = std::fs::remove_file(&list);
    done
}
