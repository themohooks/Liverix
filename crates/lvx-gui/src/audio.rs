//! Sound output of the interface (rodio): the notification chime.
//!
//! The device is opened per sound on a short-lived thread: notifications
//! are rare, and an unplugged or switched device never stays stuck in a
//! long-lived handle.

use std::num::NonZero;

const RATE: u32 = 48_000;

/// Play the notification chime at `volume` (0.0 … 1.0) without blocking.
/// Errors (no audio device) are ignored: the card is still shown.
pub fn chime(volume: f32) {
    let volume = if volume.is_finite() { volume.clamp(0.0, 1.0) } else { 0.6 };
    if volume <= 0.0 {
        return;
    }
    let _ = std::thread::Builder::new().name("lvx-chime".into()).spawn(move || {
        let Ok(mut sink) = rodio::DeviceSinkBuilder::open_default_sink() else { return };
        sink.log_on_drop(false);
        let player = rodio::Player::connect_new(sink.mixer());
        player.set_volume(volume);
        player.append(rodio::buffer::SamplesBuffer::new(NonZero::<u16>::MIN, NonZero::new(RATE).expect("rate"), chime_samples()));
        player.sleep_until_end();
    });
}

/// Two short descending tones (880 Hz, 660 Hz) with soft edges, mono.
pub fn chime_samples() -> Vec<rodio::Sample> {
    let mut out = Vec::new();
    for (freq, ms) in [(880.0f32, 140u32), (660.0, 260)] {
        let n = RATE * ms / 1000;
        let fade = RATE / 100; // 10 ms
        for i in 0..n {
            let t = i as f32 / RATE as f32;
            let edge = (i.min(n - 1 - i) as f32 / fade as f32).min(1.0);
            // exponential decay like a struck bell, scaled below full level
            let env = edge * (-3.0 * t / (ms as f32 / 1000.0)).exp() * 0.5;
            out.push((t * freq * std::f32::consts::TAU).sin() * env);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn chime_is_short_quiet_and_starts_silent() {
        let s = super::chime_samples();
        assert_eq!(s.len(), (super::RATE as usize) * 400 / 1000);
        assert!(s.iter().all(|v| v.abs() <= 0.5));
        assert!(s[0].abs() < 1e-3 && s[s.len() - 1].abs() < 1e-2, "no clicks at the edges");
        assert!(s.iter().any(|v| v.abs() > 0.2), "audible");
    }
}
