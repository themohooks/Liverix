//! Programme guide: today's aired programmes from the as-run log plus a
//! fresh plan for the days ahead, written as XMLTV or JSON.

use std::path::PathBuf;

use chrono::{Local, Offset, TimeZone};

use lvx_core::config::EpgMode;
use lvx_core::epg::{self, EpgChannel, Lookup, Programme};
use lvx_core::planner::{self, PlanInput};
use lvx_core::project::ChannelData;
use lvx_core::rules::RuleSet;
use lvx_core::rundown::Rundown;
use lvx_core::schedule::ScheduleSet;
use lvx_core::{WallTime, add_ms};

use crate::error::Result;
use crate::persist::{asrun, state as rstate};

/// Plan `[from, to)` from the saved planning state, as the forecast does.
/// Draft `schedules` / `rules` replace the stored ones.
pub fn plan_window(d: &ChannelData, from: WallTime, to: WallTime, schedules: Option<&ScheduleSet>, rules: Option<&RuleSet>) -> Rundown {
    let saved = rstate::load(&d.state_dir());
    let hist = asrun::load_history(&d.asrun_dir(), from.date(), (d.config.planning.history.ms() / 86_400_000).max(1));
    let input = PlanInput {
        library: &d.library,
        playlists: &d.playlists,
        schedules: schedules.unwrap_or(&d.schedules),
        rules: rules.unwrap_or(&d.rules),
        history: &hist,
        mode: &d.config.planning.mode,
        seed: d.config.planning.seed,
        force_schedule: saved.force_schedule.as_deref(),
    };
    planner::plan(&input, &saved.plan, from, to)
}

/// Programmes from the start of today to `days` ahead of `now`.
pub fn build(d: &ChannelData, now: WallTime, days: u32, mode: Option<EpgMode>) -> Vec<Programme> {
    let days = days.clamp(1, 14) as i64;
    let today = now.date();
    let aired = asrun::read_range(&d.asrun_dir(), today, today);
    let planned = plan_window(d, now, add_ms(now, days * 86_400_000), None, None);
    let slots = epg::merge(&aired, &planned.items, now);
    let mode = epg::resolve_mode(mode.unwrap_or(d.config.epg.mode), &d.config.planning.mode);
    epg::programmes(&slots, mode, &Lookup { library: &d.library, schedules: &d.schedules })
}

/// UTC offset of a wall time in the computer's time zone, seconds.
pub fn local_offset(t: WallTime) -> i32 {
    Local.from_local_datetime(&t).earliest().map(|d| d.offset().fix().local_minus_utc()).unwrap_or(0)
}

/// Guide document; JSON or XMLTV.
pub fn render(d: &ChannelData, progs: &[Programme], json: bool) -> Vec<u8> {
    let name = if d.config.name.trim().is_empty() { d.id() } else { d.config.name.as_str() };
    let ch = EpgChannel { id: d.id(), name, lang: &d.config.epg.lang };
    if json {
        serde_json::to_vec_pretty(&epg::to_json(&ch, progs, local_offset)).unwrap_or_default()
    } else {
        epg::to_xmltv(&ch, progs, local_offset).into_bytes()
    }
}

/// Where the automatic export goes (relative paths are in the channel folder).
pub fn export_path(d: &ChannelData) -> PathBuf {
    let p = PathBuf::from(d.config.epg.path.trim());
    let p = if p.as_os_str().is_empty() { PathBuf::from("epg.xml") } else { p };
    if p.is_absolute() { p } else { d.dir.join(p) }
}

/// Write the guide file now.
pub fn export(d: &ChannelData, now: WallTime) -> Result<PathBuf> {
    let path = export_path(d);
    let json = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("json"));
    let progs = build(d, now, d.config.epg.days, None);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    lvx_core::project::files::write_atomic(&path, &render(d, &progs, json))?;
    Ok(path)
}
