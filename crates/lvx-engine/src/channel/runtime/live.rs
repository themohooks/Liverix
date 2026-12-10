//! Readings of the output for stats elements: a sample a second of the
//! encoder's figures and the computer's load, kept as a short history for
//! their graphs. Nothing is measured while no stats element exists.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lvx_core::graphics::{ElementKind, LiveStats, StatSample};

use super::Runtime;

const EVERY: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(super) struct Live {
    stats: LiveStats,
    at: Option<Instant>,
    sys: Option<sysinfo::System>,
    /// `stats_*` variables of the last reading.
    vars: Vec<(String, String)>,
}

impl Runtime {
    /// Take a reading when one is due and hand it to the graphics thread.
    pub(super) fn sample_stats(&mut self) {
        if self.live.at.is_some_and(|t| t.elapsed() < EVERY) {
            // the graphics variables are rebuilt on every tick
            if !self.live.vars.is_empty()
                && let Ok(mut g) = self.gfx.lock()
            {
                g.vars.extend(self.live.vars.iter().cloned());
            }
            return;
        }
        // a stats element, or `{stats_…}` in a text
        let wanted = self.gfx.lock().is_ok_and(|g| {
            g.cfg.elements.iter().any(|e| matches!(e.kind, ElementKind::Stats { .. }) || format!("{:?}", e.kind).contains("{stats_"))
        });
        if !wanted {
            // forget the history (and the system monitor) until one appears
            if self.live.sys.is_some() {
                self.live = Default::default();
                if let Ok(mut g) = self.gfx.lock() {
                    g.stats = None;
                }
            }
            return;
        }
        self.live.at = Some(Instant::now());
        let status = self.output.status();
        let e = &status.stats;
        let sys = self.live.sys.get_or_insert_with(|| {
            let mut s = sysinfo::System::new();
            s.refresh_cpu_usage();
            s
        });
        sys.refresh_cpu_usage();
        sys.refresh_memory();
        let running = status.running;
        let sample = StatSample {
            fps: if running { e.fps as f32 } else { 0.0 },
            bitrate_kbps: if running { e.bitrate_kbps as f32 } else { 0.0 },
            speed: if running { e.speed as f32 } else { 0.0 },
            lag_ms: e.lag_ms as f32,
            loudness: e.signal.short_lufs.or(e.signal.momentary_lufs).map(|l| l as f32),
            cpu: sys.global_cpu_usage(),
            memory_mb: (sys.used_memory() / (1024 * 1024)) as f32,
            dropped: e.drop_frames + e.sync_drop_frames,
            duplicated: e.dup_frames + e.sync_dup_frames,
        };
        let s = &mut self.live.stats;
        s.push(sample);
        s.frames = e.frame;
        s.codec = status.video_codec.clone();
        s.restarts = status.restarts;
        s.uptime_s = self.encoder_up_since.filter(|_| running).map_or(0, |t| t.elapsed().as_secs());
        {
            let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
            let v = &data.config.video;
            s.resolution = format!("{}×{} {}p", v.width, v.height, fmt_fps(v.fps));
            s.outputs_total = data.config.outputs.iter().filter(|o| o.enabled).count();
        }
        s.outputs_ok = if running { s.outputs_total.saturating_sub(status.problems.len()) } else { 0 };
        let snapshot = Arc::new(s.clone());
        self.live.vars = s.vars().collect();
        if let Ok(mut g) = self.gfx.lock() {
            g.vars.extend(self.live.vars.iter().cloned());
            g.stats = Some(snapshot);
        }
    }
}

fn fmt_fps(fps: f64) -> String {
    if (fps - fps.round()).abs() < 0.01 { format!("{}", fps.round() as i64) } else { format!("{fps:.2}") }
}
