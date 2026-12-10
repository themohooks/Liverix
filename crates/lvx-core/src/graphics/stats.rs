//! Live broadcast statistics for the stats element: what engineers watch
//! on the output (frame rate, bitrate, speed, dropped frames, loudness,
//! load of the computer), with a short history for its graphs.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

/// One figure of the stats element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatField {
    /// Frames per second the encoder makes.
    Fps,
    /// Output bitrate, kbit/s.
    Bitrate,
    /// Encoding speed (1.0× = real time).
    Speed,
    /// Frames encoded since the start.
    Frames,
    /// Frames dropped (encoder and synchronisation).
    Dropped,
    /// Frames repeated.
    Duplicated,
    /// Delay of the output behind real time, ms.
    Lag,
    /// Short-term loudness, LUFS.
    Loudness,
    /// Processor load of the computer, %.
    Cpu,
    /// Memory in use, MB.
    Memory,
    /// Time on air.
    Uptime,
    /// Picture size and frame rate of the profile.
    Resolution,
    /// Video codec of the output.
    Codec,
    /// Broadcast points: working of all.
    Outputs,
    /// Encoder restarts.
    Restarts,
}

impl StatField {
    pub const ALL: [StatField; 15] = [
        StatField::Fps,
        StatField::Bitrate,
        StatField::Speed,
        StatField::Frames,
        StatField::Dropped,
        StatField::Duplicated,
        StatField::Lag,
        StatField::Loudness,
        StatField::Cpu,
        StatField::Memory,
        StatField::Uptime,
        StatField::Resolution,
        StatField::Codec,
        StatField::Outputs,
        StatField::Restarts,
    ];

    /// Short caption on screen.
    pub fn label(self) -> &'static str {
        match self {
            StatField::Fps => "FPS",
            StatField::Bitrate => "BITRATE",
            StatField::Speed => "SPEED",
            StatField::Frames => "FRAMES",
            StatField::Dropped => "DROP",
            StatField::Duplicated => "DUP",
            StatField::Lag => "LAG",
            StatField::Loudness => "LUFS",
            StatField::Cpu => "CPU",
            StatField::Memory => "RAM",
            StatField::Uptime => "UPTIME",
            StatField::Resolution => "VIDEO",
            StatField::Codec => "CODEC",
            StatField::Outputs => "OUTPUTS",
            StatField::Restarts => "RESTARTS",
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            StatField::Fps => "fps",
            StatField::Bitrate => "bitrate",
            StatField::Speed => "speed",
            StatField::Frames => "frames",
            StatField::Dropped => "dropped",
            StatField::Duplicated => "duplicated",
            StatField::Lag => "lag",
            StatField::Loudness => "loudness",
            StatField::Cpu => "cpu",
            StatField::Memory => "memory",
            StatField::Uptime => "uptime",
            StatField::Resolution => "resolution",
            StatField::Codec => "codec",
            StatField::Outputs => "outputs",
            StatField::Restarts => "restarts",
        }
    }

    pub fn from_id(id: &str) -> Option<StatField> {
        StatField::ALL.into_iter().find(|f| f.id() == id)
    }

    /// The field changes over time and can be drawn as a graph.
    pub fn graphable(self) -> bool {
        matches!(
            self,
            StatField::Fps
                | StatField::Bitrate
                | StatField::Speed
                | StatField::Lag
                | StatField::Loudness
                | StatField::Cpu
                | StatField::Memory
                | StatField::Dropped
                | StatField::Duplicated
        )
    }
}

pub fn default_stat_fields() -> Vec<StatField> {
    vec![StatField::Fps, StatField::Bitrate, StatField::Speed, StatField::Dropped, StatField::Loudness, StatField::Cpu]
}

pub fn default_stat_graphs() -> Vec<StatField> {
    vec![StatField::Bitrate, StatField::Fps]
}

/// One reading (taken about once a second).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct StatSample {
    pub fps: f32,
    pub bitrate_kbps: f32,
    pub speed: f32,
    pub lag_ms: f32,
    pub loudness: Option<f32>,
    pub cpu: f32,
    pub memory_mb: f32,
    pub dropped: u64,
    pub duplicated: u64,
}

/// Readings of the channel the graphics thread draws from.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LiveStats {
    /// Oldest first; at most [`LiveStats::KEEP`].
    pub samples: VecDeque<StatSample>,
    pub frames: u64,
    pub uptime_s: u64,
    /// `1920×1080 25p`.
    pub resolution: String,
    pub codec: String,
    pub outputs_ok: usize,
    pub outputs_total: usize,
    pub restarts: u32,
}

impl LiveStats {
    /// Ten minutes of readings, one a second.
    pub const KEEP: usize = 600;

    pub fn push(&mut self, s: StatSample) {
        if self.samples.len() >= Self::KEEP {
            self.samples.pop_front();
        }
        self.samples.push_back(s);
    }

    pub fn last(&self) -> StatSample {
        self.samples.back().copied().unwrap_or_default()
    }

    /// Plausible figures for the editor preview (nothing on air).
    pub fn demo() -> LiveStats {
        let mut s = LiveStats {
            frames: 1_234_567,
            uptime_s: 3 * 3600 + 25 * 60 + 12,
            resolution: "1920×1080 25p".into(),
            codec: "h264".into(),
            outputs_ok: 2,
            outputs_total: 2,
            restarts: 0,
            ..Default::default()
        };
        for i in 0..120 {
            let t = i as f32;
            s.push(StatSample {
                fps: 25.0 - if i % 37 == 0 { 1.5 } else { 0.0 },
                bitrate_kbps: 4500.0 + 600.0 * (t / 7.0).sin() + 250.0 * (t / 2.3).cos(),
                speed: 1.0 + 0.01 * (t / 5.0).sin(),
                lag_ms: 40.0 + 15.0 * (t / 9.0).sin(),
                loudness: Some(-23.0 + 3.0 * (t / 4.0).sin()),
                cpu: 35.0 + 12.0 * (t / 11.0).sin(),
                memory_mb: 1800.0 + t,
                dropped: (i / 37) as u64,
                duplicated: 0,
            });
        }
        s
    }

    /// The figure as shown.
    pub fn value(&self, f: StatField) -> String {
        let s = self.last();
        match f {
            StatField::Fps => format!("{:.1}", s.fps),
            StatField::Bitrate => {
                if s.bitrate_kbps >= 10_000.0 {
                    format!("{:.1} Mb/s", s.bitrate_kbps / 1000.0)
                } else {
                    format!("{:.0} kb/s", s.bitrate_kbps)
                }
            }
            StatField::Speed => format!("{:.2}×", s.speed),
            StatField::Frames => self.frames.to_string(),
            StatField::Dropped => s.dropped.to_string(),
            StatField::Duplicated => s.duplicated.to_string(),
            StatField::Lag => format!("{:.0} ms", s.lag_ms),
            StatField::Loudness => s.loudness.map_or("—".into(), |l| format!("{l:.1}")),
            StatField::Cpu => format!("{:.0}%", s.cpu),
            StatField::Memory => format!("{:.0} MB", s.memory_mb),
            StatField::Uptime => {
                let t = self.uptime_s;
                format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
            }
            StatField::Resolution => or_dash(&self.resolution),
            StatField::Codec => or_dash(&self.codec),
            StatField::Outputs => format!("{}/{}", self.outputs_ok, self.outputs_total),
            StatField::Restarts => self.restarts.to_string(),
        }
    }

    /// The last `n` readings of a graphable field (oldest first).
    pub fn series(&self, f: StatField, n: usize) -> Vec<f32> {
        let skip = self.samples.len().saturating_sub(n);
        self.samples
            .iter()
            .skip(skip)
            .map(|s| match f {
                StatField::Fps => s.fps,
                StatField::Bitrate => s.bitrate_kbps,
                StatField::Speed => s.speed,
                StatField::Lag => s.lag_ms,
                StatField::Loudness => s.loudness.unwrap_or(-70.0),
                StatField::Cpu => s.cpu,
                StatField::Memory => s.memory_mb,
                StatField::Dropped => s.dropped as f32,
                StatField::Duplicated => s.duplicated as f32,
                _ => 0.0,
            })
            .collect()
    }

    /// Values that make the variables of templates (`{stats_fps}`, …).
    pub fn vars(&self) -> impl Iterator<Item = (String, String)> + '_ {
        StatField::ALL.into_iter().map(|f| (format!("stats_{}", f.id()), self.value(f)))
    }
}

fn or_dash(s: &str) -> String {
    if s.is_empty() { "—".into() } else { s.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_a_bounded_history_and_formats_values() {
        let mut s = LiveStats::default();
        for i in 0..(LiveStats::KEEP + 10) {
            s.push(StatSample { fps: i as f32, bitrate_kbps: 12_345.0, ..Default::default() });
        }
        assert_eq!(s.samples.len(), LiveStats::KEEP);
        assert_eq!(s.series(StatField::Fps, 3), vec![607.0, 608.0, 609.0]);
        assert_eq!(s.value(StatField::Bitrate), "12.3 Mb/s");
        assert_eq!(s.value(StatField::Loudness), "—");
        s.uptime_s = 3725;
        assert_eq!(s.value(StatField::Uptime), "1:02:05");
        assert_eq!(StatField::from_id("cpu"), Some(StatField::Cpu));
        assert!(s.vars().any(|(k, _)| k == "stats_fps"));
    }
}
