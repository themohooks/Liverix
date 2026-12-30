//! Handing the broadcast over: what was on air and what aired lately, so the
//! other machine goes on from the same place and keeps to the repeat rules.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use lvx_core::WallTime;
use lvx_core::project::ChannelData;

use crate::channel::ChannelHandle;
use crate::channel::status::RunState;
use crate::engine::Engine;
use crate::error::{EngineError, Result};
use crate::persist::state::{self, RuntimeState};

/// Clocks further apart than this are different time zones or a wrong clock:
/// the schedule then goes by the clock of the machine on air.
pub const CLOCK_TOLERANCE_MS: i64 = 120_000;
/// Longest as-run history sent.
const MAX_DAYS: i64 = 60;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Air {
    pub state: RuntimeState,
    /// As-run files by name (`2026-12-30.jsonl`).
    #[serde(default)]
    pub asrun: BTreeMap<String, String>,
    /// Clock of the sending machine.
    pub now: WallTime,
}

/// Reads the disk: call from a blocking task.
pub fn read(d: &ChannelData) -> Air {
    let now = chrono::Local::now().naive_local();
    let days = (d.config.planning.history.ms() / 86_400_000 + 1).clamp(1, MAX_DAYS);
    let asrun = (0..=days)
        .filter_map(|n| {
            let file = crate::persist::asrun::file_for(&d.asrun_dir(), now.date() - chrono::Days::new(n as u64));
            Some((file.file_name()?.to_str()?.to_string(), std::fs::read_to_string(&file).ok()?))
        })
        .collect();
    Air { state: state::load(&d.state_dir()), asrun, now }
}

fn day_file(name: &str) -> bool {
    name.strip_suffix(".jsonl").is_some_and(|d| d.len() == 10 && d.parse::<chrono::NaiveDate>().is_ok())
}

/// The state as this machine's clock sees it.
fn adopt(air: &Air, now: WallTime) -> RuntimeState {
    let mut s = air.state.clone();
    s.running = false;
    s.saved_at = Some(now);
    let shift = lvx_core::diff_ms(now, air.now);
    if shift.abs() > CLOCK_TOLERANCE_MS {
        s.on_air = None;
        s.started = None;
        s.started_offset_ms = 0;
        s.block_items_done = 0;
    } else if let Some(t) = s.started.as_mut() {
        *t = lvx_core::add_ms(*t, shift);
    }
    s
}

impl Engine {
    /// Take over the state of the air. The channel must be stopped; its
    /// actor is started anew, as it reads the state only then.
    pub async fn adopt_air(&self, id: &str, air: Air) -> Result<ChannelHandle> {
        let h = self.channel(id)?;
        if h.status().state != RunState::Stopped {
            return Err(EngineError::Other("канал в эфире: сначала остановите его".into()));
        }
        if let Some(bad) = air.asrun.keys().find(|n| !day_file(n)) {
            return Err(EngineError::Other(format!("неверное имя журнала эфира: {bad}")));
        }
        let dir = h.read(|d| d.dir.clone());
        self.retire(&h).await;
        let from = dir.clone();
        let written = tokio::task::spawn_blocking(move || -> Result<()> {
            let d = from.join("asrun");
            for (name, text) in &air.asrun {
                let file = d.join(name);
                // the longer log of a day is the newer one
                if std::fs::metadata(&file).map_or(0, |m| m.len()) < text.len() as u64 {
                    lvx_core::project::files::write_atomic(&file, text.as_bytes())?;
                }
            }
            state::save(&from.join("state"), &adopt(&air, chrono::Local::now().naive_local()))
        })
        .await
        .map_err(|e| EngineError::Other(e.to_string()));
        // whatever happened, the channel is there again
        let h = self.register(ChannelData::load(&dir)?);
        written??;
        Ok(h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn air(started: WallTime, now: WallTime) -> Air {
        let state = RuntimeState { started: Some(started), started_offset_ms: 5, running: true, ..Default::default() };
        Air { state, asrun: BTreeMap::new(), now }
    }

    #[test]
    fn a_small_clock_difference_is_corrected_and_a_big_one_drops_the_item() {
        let t: WallTime = "2026-12-30T12:00:00".parse().unwrap();
        let started = lvx_core::add_ms(t, -60_000);
        let near = adopt(&air(started, t), lvx_core::add_ms(t, 3_000));
        assert_eq!(near.started, Some(lvx_core::add_ms(started, 3_000)));
        assert!(!near.running);
        let far = adopt(&air(started, t), lvx_core::add_ms(t, 3 * 3_600_000));
        assert_eq!((far.started, far.started_offset_ms), (None, 0));
    }

    #[test]
    fn only_day_logs_are_taken() {
        assert!(day_file("2026-12-30.jsonl"));
        assert!(!day_file("../2026-12-30.jsonl") && !day_file("x.jsonl") && !day_file("2026-12-30.txt"));
    }
}
