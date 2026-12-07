//! Alarms about the broadcast signal (silence, black, frozen picture),
//! from the encoder's analysis of its own output.

use std::collections::BTreeMap;
use std::time::Instant;

use lvx_core::config::MonitorConfig;
use lvx_core::media::MediaKind;
use lvx_core::rundown::Origin;
use lvx_media::progress::SignalLevels;

use super::super::events::{EventKind, Level, SignalProblem};
use super::Runtime;

/// Problems being reported and since when.
#[derive(Debug, Default)]
pub struct SignalWatch {
    active: BTreeMap<SignalProblem, Instant>,
}

impl SignalWatch {
    pub fn active(&self) -> Vec<SignalProblem> {
        self.active.keys().copied().collect()
    }

    /// New set of problems: (started, ended with duration in seconds).
    fn update(&mut self, now: &[SignalProblem]) -> (Vec<SignalProblem>, Vec<(SignalProblem, u64)>) {
        let started: Vec<_> = now.iter().copied().filter(|p| !self.active.contains_key(p)).collect();
        for p in &started {
            self.active.insert(*p, Instant::now());
        }
        let ended: Vec<_> = self.active.keys().copied().filter(|p| !now.contains(p)).collect();
        let ended = ended.into_iter().map(|p| (p, self.active.remove(&p).map_or(0, |t| t.elapsed().as_secs()))).collect();
        (started, ended)
    }
}

/// Problems in `levels` worth an alarm. A still picture is expected while
/// an image or the slate is on air, and black is reported only as black.
pub fn problems(levels: &SignalLevels, cfg: &MonitorConfig, still_expected: bool) -> Vec<SignalProblem> {
    let mut out = Vec::new();
    if !levels.monitored {
        return out;
    }
    if levels.silence {
        out.push(SignalProblem::Silence);
    }
    let black = levels.black_secs >= cfg.black_secs.max(0.5);
    if black {
        out.push(SignalProblem::Black);
    }
    if levels.frozen && !black && !still_expected {
        out.push(SignalProblem::Freeze);
    }
    out
}

impl Runtime {
    pub(super) fn check_signal(&mut self) {
        let (cfg, still) = {
            let data = self.shared.data.read().unwrap_or_else(|e| e.into_inner());
            let still = self.on_air.as_ref().is_some_and(|a| {
                a.item.origin == Origin::Slate
                    || a.item.kind == MediaKind::Image
                    || data.library.get(&a.item.media).is_some_and(|m| m.scene.is_some())
            });
            (data.config.monitor.clone(), still)
        };
        if !(cfg.enabled && self.running && self.output.running()) {
            // the encoder stop is an alarm of its own
            self.signal = SignalWatch::default();
            return;
        }
        let now = problems(&self.output.stats().signal, &cfg, still);
        let (started, ended) = self.signal.update(&now);
        for problem in started {
            self.emit(Level::Warning, EventKind::SignalProblem { problem });
        }
        for (problem, secs) in ended {
            self.emit(Level::Info, EventKind::SignalRestored { problem, secs });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alarms() {
        let cfg = MonitorConfig::default();
        let mut l = SignalLevels { monitored: true, silence: true, frozen: true, black_secs: 6.0, ..Default::default() };
        assert_eq!(problems(&l, &cfg, false), [SignalProblem::Silence, SignalProblem::Black]);
        l.black_secs = 1.0;
        assert_eq!(problems(&l, &cfg, false), [SignalProblem::Silence, SignalProblem::Freeze]);
        assert_eq!(problems(&l, &cfg, true), [SignalProblem::Silence]);
        l.monitored = false;
        assert!(problems(&l, &cfg, false).is_empty());
    }

    #[test]
    fn watch_reports_changes_once() {
        let mut w = SignalWatch::default();
        let (s, e) = w.update(&[SignalProblem::Silence]);
        assert_eq!((s, e.len()), (vec![SignalProblem::Silence], 0));
        let (s, e) = w.update(&[SignalProblem::Silence]);
        assert!(s.is_empty() && e.is_empty());
        let (s, e) = w.update(&[]);
        assert!(s.is_empty());
        assert_eq!(e[0].0, SignalProblem::Silence);
        assert!(w.active().is_empty());
    }
}
