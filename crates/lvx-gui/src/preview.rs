//! Play decoded video and audio from a local file or a remote server.
//!
//! Audio is the playback clock when available. Starting at a new position
//! replaces the decoders and discards frames from the previous position.

use std::io::Read;
use std::num::NonZero;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::listen::{decode, level};
use crate::net::Frame;
use crate::net::api::Api;
use crate::net::poller::decode_jpeg;

const RATE: u32 = 48_000;
const CHANNELS: u16 = 2;
/// 50 ms of s16le stereo.
const CHUNK: usize = RATE as usize / 20 * 4;
const CHUNK_MS: u64 = 50;
/// Sound queued ahead of the device (≈ 400 ms): enough against network
/// hiccups, short enough for the volume to follow quickly.
const AHEAD: usize = 8;
/// ureq's body timeout is a budget for the whole body, not for each read:
/// longer than any file.
const BODY: Duration = Duration::from_secs(24 * 3600);

#[derive(Clone)]
pub enum Source {
    Local(LocalMedia),
    Remote { api: Api, base: String },
}

#[derive(Clone)]
pub struct LocalMedia {
    pub path: PathBuf,
    ffmpeg: PathBuf,
    audio_track: u32,
}

impl LocalMedia {
    pub fn new(root: &Path, item: &lvx_core::media::MediaItem, lang: Option<&str>) -> Self {
        use lvx_core::config::AppConfig;
        use lvx_core::project::{APP_FILE, files, paths};
        let app = files::read_toml::<AppConfig>(&root.join(APP_FILE)).unwrap_or_default();
        let name = match app.ffmpeg.ffmpeg.trim() {
            "" => "ffmpeg",
            configured => configured,
        };
        let mut ffmpeg = lvx_media::process::bundled_program(name);
        if ffmpeg == Path::new(name) && matches!(name, "ffmpeg" | "ffmpeg.exe") {
            let installed = root.join("tools").join("ffmpeg").join(format!("ffmpeg{}", std::env::consts::EXE_SUFFIX));
            if installed.is_file() {
                ffmpeg = installed;
            }
        }
        Self { path: paths::resolve(root, &item.path), ffmpeg, audio_track: item.audio_index(lang) }
    }

    pub fn command(&self) -> Command {
        let mut cmd = Command::new(&self.ffmpeg);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
        cmd
    }

    fn input(&self, at_ms: u64) -> Result<Command, String> {
        if !self.path.is_file() {
            return Err("Медиафайл не найден".into());
        }
        let mut cmd = self.command();
        cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-ss", &format!("{:.3}", at_ms as f64 / 1000.0)])
            .arg("-i")
            .arg(&self.path);
        Ok(cmd)
    }

    pub fn poster(&self, at_ms: u64, width: u32) -> Result<Vec<u8>, String> {
        let mut cmd = self.input(at_ms)?;
        cmd.args(["-frames:v", "1", "-vf", &format!("scale={width}:-2"), "-c:v", "mjpeg", "-f", "image2pipe", "pipe:1"]);
        capture(cmd)
    }

    pub fn waveform(&self) -> Result<Vec<u8>, String> {
        let mut cmd = self.input(0)?;
        let filter = format!(
            "[0:a:{}]aformat=channel_layouts=stereo,showwavespic=s=1600x160:split_channels=1:colors=0xf3bdc7:scale=sqrt:filter=peak:draw=full",
            self.audio_track
        );
        cmd.args(["-filter_complex", &filter, "-frames:v", "1", "-c:v", "png", "-f", "image2pipe", "pipe:1"]);
        capture(cmd)
    }
}

pub fn capture(mut cmd: Command) -> Result<Vec<u8>, String> {
    let out = cmd.output().map_err(|e| format!("FFmpeg: {e}"))?;
    if out.status.success() && !out.stdout.is_empty() {
        Ok(out.stdout)
    } else {
        Err("FFmpeg не смог прочитать медиафайл".into())
    }
}

impl Source {
    fn audio(&self, at_ms: u64) -> Result<Box<dyn Read>, String> {
        match self {
            Self::Remote { api, base } => Ok(Box::new(api.stream(&format!("{base}/audio.pcm?at={at_ms}"), BODY)?)),
            Self::Local(file) => {
                let mut cmd = file.input(at_ms)?;
                cmd.args([
                    "-map",
                    &format!("0:a:{}", file.audio_track),
                    "-vn",
                    "-sn",
                    "-dn",
                    "-ac",
                    "2",
                    "-ar",
                    "48000",
                    "-f",
                    "s16le",
                    "pipe:1",
                ]);
                pipe(cmd)
            }
        }
    }

    fn video(&self, at_ms: u64, fps: u32, width: u32, graph: Option<&str>) -> Result<Box<dyn Read>, String> {
        match self {
            Self::Remote { api, base } => Ok(Box::new(api.stream(&format!("{base}/video.mjpeg?at={at_ms}&fps={fps}&w={width}"), BODY)?)),
            Self::Local(file) => {
                let mut cmd = file.input(at_ms)?;
                let format = format!("fps={fps},scale={width}:-2");
                if let Some(graph) = graph {
                    cmd.args([
                        "-filter_complex_threads",
                        "1",
                        "-filter_complex",
                        &format!("{graph};[v]setpts=PTS-STARTPTS,{format}[preview]"),
                        "-map",
                        "[preview]",
                    ]);
                } else {
                    cmd.args(["-map", "0:v:0", "-vf", &format]);
                }
                cmd.args(["-an", "-sn", "-dn", "-q:v", "5", "-c:v", "mjpeg", "-f", "image2pipe", "pipe:1"]);
                pipe(cmd)
            }
        }
    }
}

fn pipe(mut cmd: Command) -> Result<Box<dyn Read>, String> {
    let mut child = cmd.spawn().map_err(|e| format!("FFmpeg: {e}"))?;
    let out = child.stdout.take().expect("piped FFmpeg output");
    Ok(Box::new(DecoderPipe { child, out }))
}

struct DecoderPipe {
    child: Child,
    out: ChildStdout,
}

impl Read for DecoderPipe {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.out.read(buf)?;
        if n == 0 && !self.child.wait()?.success() {
            return Err(std::io::Error::other("FFmpeg не смог декодировать медиафайл"));
        }
        Ok(n)
    }
}

impl Drop for DecoderPipe {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// What to play.
pub struct Start {
    pub source: Source,
    pub video_filter: Option<String>,
    pub at_ms: u64,
    pub sound: bool,
    pub picture: bool,
    pub fps: u32,
    pub width: u32,
    pub volume: f32,
}

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    volume: AtomicU32,
    level: AtomicU32,
    /// ms of sound played (the clock while there is sound)
    played: AtomicU64,
    /// the sound started / ran out
    sound_on: AtomicBool,
    sound_done: AtomicBool,
    picture_done: AtomicBool,
    picture_started: Mutex<Option<Instant>>,
    /// When the sound ran out (the clock goes on from there).
    sound_end: Mutex<Option<(Instant, u64)>>,
    frame: Mutex<Option<Frame>>,
    error: Mutex<Option<String>>,
}

pub struct Playback {
    shared: Arc<Shared>,
    started: Instant,
    at_ms: u64,
    sound: bool,
    picture: bool,
}

impl Playback {
    pub fn start(s: Start) -> Playback {
        let shared = Arc::new(Shared::default());
        shared.volume.store(s.volume.clamp(0.0, 10.0).to_bits(), Ordering::Relaxed);
        let p = Playback { shared: shared.clone(), started: Instant::now(), at_ms: s.at_ms, sound: s.sound, picture: s.picture };
        if s.sound {
            let (source, sh) = (s.source.clone(), shared.clone());
            spawn("lvx-preview-sound", &shared, move || sound(source.audio(s.at_ms), &sh));
        } else {
            shared.sound_done.store(true, Ordering::Relaxed);
        }
        if s.picture {
            let sh = shared.clone();
            let clock = p.clock();
            spawn("lvx-preview-picture", &shared, move || {
                picture(s.source.video(s.at_ms, s.fps, s.width, s.video_filter.as_deref()), s.fps, &sh, &clock)
            });
        } else {
            shared.picture_done.store(true, Ordering::Relaxed);
        }
        p
    }

    fn clock(&self) -> Clock {
        Clock { shared: self.shared.clone(), started: self.started, sound: self.sound, picture: self.picture }
    }

    /// Position in the file, ms.
    pub fn position(&self) -> u64 {
        self.at_ms + self.clock().now()
    }

    /// Everything was played.
    pub fn finished(&self) -> bool {
        self.shared.sound_done.load(Ordering::Relaxed) && self.shared.picture_done.load(Ordering::Relaxed)
    }

    /// Waiting for the first sound or picture.
    pub fn waiting(&self) -> bool {
        let sound = self.sound && !self.shared.sound_on.load(Ordering::Relaxed) && !self.shared.sound_done.load(Ordering::Relaxed);
        sound
            || (self.picture
                && !self.sound
                && self.shared.picture_started.lock().map(|start| start.is_none()).unwrap_or(false)
                && !self.finished())
    }

    /// The newest frame not shown yet.
    pub fn take_frame(&self) -> Option<Frame> {
        self.shared.frame.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    pub fn set_volume(&self, v: f32) {
        self.shared.volume.store(v.clamp(0.0, 10.0).to_bits(), Ordering::Relaxed);
    }

    /// Peak of the sound now playing, 0.0 … 1.0.
    pub fn level(&self) -> f32 {
        if self.shared.sound_done.load(Ordering::Relaxed) { 0.0 } else { f32::from_bits(self.shared.level.load(Ordering::Relaxed)) }
    }

    pub fn error(&self) -> Option<String> {
        self.shared.error.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

fn spawn(name: &str, shared: &Arc<Shared>, f: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(f) {
        *shared.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(e.to_string());
    }
}

/// Time played since the start: the sound's, or a wall clock.
struct Clock {
    shared: Arc<Shared>,
    started: Instant,
    sound: bool,
    picture: bool,
}

impl Clock {
    fn now(&self) -> u64 {
        if !self.sound {
            let at = if self.picture { *self.shared.picture_started.lock().unwrap_or_else(|e| e.into_inner()) } else { Some(self.started) };
            return at.map_or(0, |at| at.elapsed().as_millis() as u64);
        }
        if let Some((at, played)) = *self.shared.sound_end.lock().unwrap_or_else(|e| e.into_inner()) {
            return played + at.elapsed().as_millis() as u64;
        }
        self.shared.played.load(Ordering::Relaxed)
    }
}

fn sound(input: Result<Box<dyn Read>, String>, s: &Shared) {
    let finish = |played: u64| {
        *s.sound_end.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), played));
        s.sound_done.store(true, Ordering::Relaxed);
    };
    let mut body = match input {
        Ok(b) => b,
        Err(e) => {
            *s.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
            return finish(0);
        }
    };
    let mut sink = match rodio::DeviceSinkBuilder::open_default_sink() {
        Ok(sink) => sink,
        Err(e) => {
            *s.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(format!("Нет звукового устройства: {e}"));
            return finish(0);
        }
    };
    sink.log_on_drop(false);
    let player = rodio::Player::connect_new(sink.mixer());
    let mut buf = vec![0u8; CHUNK];
    let mut appended: u64 = 0;
    let played = |player: &rodio::Player, appended: u64| appended.saturating_sub(player.len() as u64) * CHUNK_MS;
    loop {
        if s.stop.load(Ordering::Relaxed) {
            player.stop();
            return;
        }
        let n = match read_full(&mut body, &mut buf) {
            Ok(n) => n,
            Err(e) => {
                *s.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(e.to_string());
                break;
            }
        };
        if n == 0 {
            break;
        }
        let samples = decode(&buf[..n - n % 4]);
        // wait for room: the server's ffmpeg waits with us
        while player.len() >= AHEAD && !s.stop.load(Ordering::Relaxed) {
            player.set_volume(f32::from_bits(s.volume.load(Ordering::Relaxed)));
            s.played.store(played(&player, appended), Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(10));
        }
        player.set_volume(f32::from_bits(s.volume.load(Ordering::Relaxed)));
        s.level.store(level(&samples).to_bits(), Ordering::Relaxed);
        player.append(rodio::buffer::SamplesBuffer::new(
            NonZero::new(CHANNELS).expect("channels"),
            NonZero::new(RATE).expect("rate"),
            samples,
        ));
        appended += 1;
        s.sound_on.store(true, Ordering::Relaxed);
        s.played.store(played(&player, appended), Ordering::Relaxed);
        if n < CHUNK {
            break;
        }
    }
    // the end of the file: let the queue play out
    while !player.empty() && !s.stop.load(Ordering::Relaxed) {
        player.set_volume(f32::from_bits(s.volume.load(Ordering::Relaxed)));
        s.played.store(played(&player, appended), Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(10));
    }
    finish(appended * CHUNK_MS);
}

/// Read until `buf` is full or the stream ends; how much was read.
fn read_full(r: &mut (impl Read + ?Sized), buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

fn picture(input: Result<Box<dyn Read>, String>, fps: u32, s: &Shared, clock: &Clock) {
    let done = || s.picture_done.store(true, Ordering::Relaxed);
    let mut body = match input {
        Ok(b) => b,
        Err(e) => {
            *s.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
            return done();
        }
    };
    let mut frames = Frames::default();
    let mut chunk = vec![0u8; 64 * 1024];
    let frame_ms = 1000.0 / fps.max(1) as f64;
    let mut k: u64 = 0;
    loop {
        if s.stop.load(Ordering::Relaxed) {
            return;
        }
        let jpeg = match frames.next() {
            Some(j) => j,
            None => match body.read(&mut chunk) {
                Ok(0) => break,
                Err(e) => {
                    *s.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(e.to_string());
                    break;
                }
                Ok(n) => {
                    frames.push(&chunk[..n]);
                    continue;
                }
            },
        };
        let due = (k as f64 * frame_ms) as u64;
        k += 1;
        // late by more than two frames: skip it without decoding
        if clock.now() > due + 2 * frame_ms as u64 && k > 1 {
            continue;
        }
        let Some(frame) = decode_jpeg(&jpeg) else { continue };
        s.picture_started.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Instant::now);
        while clock.now() < due && !s.stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(5));
        }
        *s.frame.lock().unwrap_or_else(|e| e.into_inner()) = Some(frame);
    }
    done();
}

/// One picture at `at_ms` (a paused video after seeking).
pub fn still(source: &Source, at_ms: u64, width: u32) -> Option<Frame> {
    if let Source::Local(local) = source {
        return local.poster(at_ms, width).ok().and_then(|b| decode_jpeg(&b));
    }
    let Source::Remote { api, base } = source else { return None };
    let mut body = api.stream(&format!("{base}/video.mjpeg?at={at_ms}&fps=1&w={width}"), Duration::from_secs(20)).ok()?;
    let mut frames = Frames::default();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        if let Some(j) = frames.next() {
            return decode_jpeg(&j);
        }
        match body.read(&mut chunk) {
            Ok(0) | Err(_) => return None,
            Ok(n) => frames.push(&chunk[..n]),
        }
    }
}

/// JPEG frames out of a byte stream (`FFD8` … `FFD9`, one after another).
#[derive(Default)]
struct Frames {
    buf: Vec<u8>,
}

impl Frames {
    fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    fn next(&mut self) -> Option<Vec<u8>> {
        let start = self.buf.windows(2).position(|w| w == [0xFF, 0xD8])?;
        // inside the coded data 0xFF is always followed by 0x00 or a
        // restart marker: FFD9 only ends the picture
        let end = self.buf[start + 2..].windows(2).position(|w| w == [0xFF, 0xD9])? + start + 4;
        let jpeg = self.buf[start..end].to_vec();
        self.buf.drain(..end);
        Some(jpeg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_split_on_markers() {
        let mut f = Frames::default();
        f.push(&[0xFF, 0xD8, 1, 2, 0xFF, 0x00, 3]);
        assert_eq!(f.next(), None);
        f.push(&[0xFF, 0xD9, 0xFF, 0xD8, 9]);
        assert_eq!(f.next(), Some(vec![0xFF, 0xD8, 1, 2, 0xFF, 0x00, 3, 0xFF, 0xD9]));
        assert_eq!(f.next(), None);
        f.push(&[0xFF, 0xD9]);
        assert_eq!(f.next(), Some(vec![0xFF, 0xD8, 9, 0xFF, 0xD9]));
    }

    #[test]
    #[ignore = "requires FFmpeg on PATH"]
    fn local_decode_and_seek_do_not_use_the_api() {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("lvx-preview-{}-{stamp}.mkv", std::process::id()));
        let mut generate = Command::new("ffmpeg");
        let result = generate
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=red:s=64x64:r=10:d=1",
                "-f",
                "lavfi",
                "-i",
                "color=blue:s=64x64:r=10:d=1",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=2",
                "-filter_complex",
                "[0:v][1:v]concat=n=2:v=1:a=0[v]",
                "-map",
                "[v]",
                "-map",
                "2:a",
                "-c:v",
                "ffv1",
                "-c:a",
                "pcm_s16le",
            ])
            .arg(&path)
            .output()
            .unwrap();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));

        let source = Source::Local(LocalMedia { path: path.clone(), ffmpeg: "ffmpeg".into(), audio_track: 0 });
        let result = (|| {
            let red = still(&source, 200, 64)?;
            let blue = still(&source, 1200, 64)?;
            let mut pcm = [0; CHUNK];
            let mut audio = source.audio(1200).ok()?;
            let n = read_full(&mut audio, &mut pcm).ok()?;
            let playback = Playback::start(Start {
                source,
                video_filter: None,
                at_ms: 1200,
                sound: false,
                picture: true,
                fps: 10,
                width: 64,
                volume: 0.0,
            });
            let deadline = Instant::now() + Duration::from_secs(5);
            let video = loop {
                if let Some(frame) = playback.take_frame() {
                    break frame;
                }
                if playback.finished() || Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(10));
            };
            Some((red, blue, video, pcm, n))
        })();
        std::fs::remove_file(path).ok();
        let (red, blue, video, pcm, n) = result.expect("local decoders should return a frame and PCM");
        assert!(red.rgba[0] > 200 && blue.rgba[2] > 200 && video.rgba[2] > 200);
        assert!(n == CHUNK && pcm.iter().any(|&byte| byte != 0));
    }

    #[test]
    fn a_short_read_is_completed() {
        let data: Vec<u8> = (0..10).collect();
        let mut r = std::io::Cursor::new(data).chain(std::io::Cursor::new(vec![10, 11]));
        let mut buf = [0u8; 8];
        assert_eq!(read_full(&mut r, &mut buf).unwrap(), 8);
        assert_eq!(read_full(&mut r, &mut buf).unwrap(), 4);
        assert_eq!(read_full(&mut r, &mut buf).unwrap(), 0);
    }
}
