//! Listening to the air on this computer: the channel's outgoing audio
//! (`GET /channels/{id}/monitor.pcm`, s16le 48 kHz stereo) played through
//! the default sound device, with a peak level for the meter.
//!
//! One thread reads the stream and feeds rodio. It never lets more than
//! [`MAX_QUEUED`] chunks wait, so the delay stays short; when the network
//! drops it connects again. Dropping [`Listening`] stops it.

use std::io::Read;
use std::num::NonZero;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::net::api::{Api, enc};

const RATE: u32 = 48_000;
const CHANNELS: u16 = 2;
/// 50 ms of s16le stereo, as the server sends it.
const CHUNK: usize = RATE as usize / 20 * 4;
/// Chunks waiting to be played before new ones are dropped (≈ 300 ms).
const MAX_QUEUED: usize = 6;

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    /// f32 bits, 0.0 … 1.0
    volume: AtomicU32,
    level: AtomicU32,
    /// Audio is arriving.
    playing: AtomicBool,
    /// Why listening stopped (the thread ended).
    error: Mutex<Option<String>>,
}

pub struct Listening {
    shared: Arc<Shared>,
    pub channel: String,
}

impl Listening {
    pub fn start(api: Api, channel: &str, volume: f32) -> Listening {
        let shared = Arc::new(Shared::default());
        shared.volume.store(volume.to_bits(), Ordering::Relaxed);
        let s = shared.clone();
        let path = format!("/channels/{}/monitor.pcm", enc(channel));
        let spawned = std::thread::Builder::new().name("lvx-listen".into()).spawn(move || run(&api, &path, &s));
        if let Err(e) = spawned {
            *shared.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(e.to_string());
        }
        Listening { shared, channel: channel.to_string() }
    }

    pub fn set_volume(&self, v: f32) {
        self.shared.volume.store(v.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    /// Peak of the latest audio, 0.0 (−60 dBFS or quieter) … 1.0 (0 dBFS).
    pub fn level(&self) -> f32 {
        if self.playing() { f32::from_bits(self.shared.level.load(Ordering::Relaxed)) } else { 0.0 }
    }

    pub fn playing(&self) -> bool {
        self.shared.playing.load(Ordering::Relaxed)
    }

    /// Listening ended by itself (no sound device, no access): why.
    pub fn failed(&self) -> Option<String> {
        self.shared.error.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

fn run(api: &Api, path: &str, s: &Shared) {
    let fail = |msg: String| *s.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
    let mut sink = match rodio::DeviceSinkBuilder::open_default_sink() {
        Ok(sink) => sink,
        Err(e) => return fail(format!("Нет звукового устройства: {e}")),
    };
    sink.log_on_drop(false);
    let player = rodio::Player::connect_new(sink.mixer());
    let mut buf = vec![0u8; CHUNK];
    while !s.stop.load(Ordering::Relaxed) {
        let mut body = match api.stream(path, Duration::from_secs(5)) {
            Ok(b) => b,
            // the server refused (no access, no such channel): give up
            Err(e) if !e.starts_with("Нет связи") => return fail(e),
            Err(_) => {
                for _ in 0..10 {
                    if s.stop.load(Ordering::Relaxed) {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                continue;
            }
        };
        while !s.stop.load(Ordering::Relaxed) && body.read_exact(&mut buf).is_ok() {
            let samples = decode(&buf);
            s.level.store(level(&samples).to_bits(), Ordering::Relaxed);
            s.playing.store(true, Ordering::Relaxed);
            player.set_volume(f32::from_bits(s.volume.load(Ordering::Relaxed)));
            if player.len() < MAX_QUEUED {
                player.append(rodio::buffer::SamplesBuffer::new(
                    NonZero::new(CHANNELS).expect("channels"),
                    NonZero::new(RATE).expect("rate"),
                    samples,
                ));
            }
        }
        s.playing.store(false, Ordering::Relaxed);
    }
    player.stop();
}

/// s16le bytes → samples −1.0 … 1.0.
fn decode(bytes: &[u8]) -> Vec<f32> {
    bytes.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b) as f32 / 32768.0).collect()
}

/// Peak level for the meter: −60 … 0 dBFS → 0.0 … 1.0.
fn level(samples: &[f32]) -> f32 {
    let peak = samples.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    if peak <= 0.0 {
        return 0.0;
    }
    ((20.0 * peak.log10() + 60.0) / 60.0).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm_is_decoded_little_endian() {
        let s = decode(&[0x00, 0x40, 0x00, 0xC0, 0xFF, 0x7F]);
        assert_eq!(s, vec![0.5, -0.5, 32767.0 / 32768.0]);
    }

    #[test]
    fn level_follows_decibels() {
        assert_eq!(level(&[0.0; 8]), 0.0);
        assert!((level(&[1.0]) - 1.0).abs() < 1e-6);
        // −20 dBFS is two thirds of the way up
        assert!((level(&[-0.1]) - 2.0 / 3.0).abs() < 1e-3);
        assert_eq!(level(&[0.0001]), 0.0, "below −60 dBFS");
    }
}
