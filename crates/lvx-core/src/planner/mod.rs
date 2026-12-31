//! The broadcast planner: expands the grid (or a sequential playlist) into a
//! timed [`Rundown`], inserting jingles, ads and promos according to rules,
//! filling gaps and honouring fixed start times.
//!
//! Guarantees:
//! * Content is never cut unless the block sets `allow_truncate`, a timed
//!   rule explicitly selects `truncate`, or the media defines in/out points.
//! * Results are deterministic for the same inputs and seed.
//! * When the next block has a fixed start, the planner first drops optional
//!   interstitials, then truncates (if allowed), and only then delays the
//!   fixed block, reporting the delay as a warning.
//!
//! Module layout (all stages are `impl Planner` blocks):
//! * [`context`] — planner working state and basic helpers
//! * [`grid`] — walking block instances (grid / sequential modes)
//! * [`window`] — fitting content between fixed start times
//! * [`block`] — filling one block with main content
//! * [`source`] — block content sources and weighted picking
//! * [`rules`] — interstitial rules and media selection
//! * [`jingles`] — one jingle per junction, rules taking turns
//! * [`ads`], [`promos`], [`gap`] — ad breaks, promos, gap fillers
//! * [`items`] — rundown item constructors
//! * [`transitions`] — fades applied after planning

mod ads;
mod block;
mod context;
mod gap;
mod grid;
mod items;
mod jingles;
mod promos;
mod rules;
mod source;
mod transitions;
mod window;

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::AtomicU64;

use crate::history::PlayHistory;
use crate::media::Library;
use crate::playlist::{Cursor, Playlist};
use crate::rules::RuleSet;
use crate::rundown::{Origin, Rundown, RundownItem};
use crate::schedule::{Block, BlockSource, ScheduleSet};
use crate::{Ms, WallTime};

use context::Planner;

/// Minimum remaining play time for a truncated item to be worth starting.
pub(crate) const MIN_TRUNCATED_PLAY_MS: Ms = 10_000;
/// Makes item uids unique across planning passes.
static PLAN_SEQ: AtomicU64 = AtomicU64::new(1);
const STAMP: &str = "%Y%m%d%H%M%S";

/// Safety cap on items per plan.
pub(crate) const MAX_ITEMS: usize = 50_000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum PlanMode {
    /// Follow the broadcast grid with fixed start times.
    #[default]
    Grid,
    /// Play a playlist continuously; rules still apply, no fixed times.
    Sequential { playlist: String },
}

/// Static inputs for a planning pass.
pub struct PlanInput<'a> {
    pub library: &'a Library,
    pub playlists: &'a [Playlist],
    pub schedules: &'a ScheduleSet,
    pub rules: &'a RuleSet,
    pub history: &'a dyn PlayHistory,
    pub mode: &'a PlanMode,
    pub seed: u64,
    /// Operator-selected schedule (overrides activation times).
    pub force_schedule: Option<&'a str>,
}

/// Mutable planning state that the engine persists between passes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PlanState {
    #[serde(default)]
    pub cursors: HashMap<String, Cursor>,
    /// Last media picked per rule / ad break (sequential rotation, no-repeat).
    #[serde(default)]
    pub last_pick: HashMap<String, String>,
    /// Last time each rule fired.
    #[serde(default)]
    pub rule_last_fired: HashMap<String, WallTime>,
    /// The last main item that started, while only its own insertions
    /// followed it: a replan continuing its block still owes it the rules
    /// that fire after it (after a playlist pass, every N items…).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_main: Option<LastMain>,
    /// Rules that placed something since the last content on air ("" = a
    /// jingle of nobody's rule, such as a block's intro): while a jingle is
    /// among them, the junction needs no other.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub jingles: Vec<String>,
    /// The operator started the grid from its beginning at this moment: the
    /// first block of that day airs from here, and the blocks whose time had
    /// already passed follow it in order. Later fixed starts stay as they are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grid_start: Option<WallTime>,
}

/// See [`PlanState::last_main`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LastMain {
    pub media: String,
    pub block_key: String,
    pub start: WallTime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_after: Option<(String, Cursor)>,
}

impl PlanState {
    /// Advance state as if `item` aired (engine calls this on start).
    pub fn commit(&mut self, item: &RundownItem) {
        if let Some((pl, c)) = &item.cursor_after {
            self.cursors.insert(pl.clone(), *c);
        }
        match (item.origin, &item.block_key) {
            (Origin::Main, Some(key)) => {
                self.last_main = Some(LastMain {
                    media: item.media.clone(),
                    block_key: key.clone(),
                    start: item.start,
                    cursor_after: item.cursor_after.clone(),
                })
            }
            // insertions of the same block after it keep it owed
            (Origin::Rule, Some(key)) if self.last_main.as_ref().is_some_and(|l| &l.block_key == key) => {}
            _ => self.last_main = None,
        }
        self.mark_junction(item);
        if let Some(r) = &item.rule {
            if !item.media.is_empty() {
                self.last_pick.insert(r.clone(), item.media.clone());
            }
            self.rule_last_fired.insert(r.clone(), item.start);
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlanRequest {
    /// When the first planned item starts.
    pub from: WallTime,
    /// Plan at least until this moment.
    pub until: WallTime,
    /// Continue inside this block instance (`date:block_id`).
    pub current_block: Option<String>,
    /// Main items already aired in the current block.
    pub block_items_done: usize,
    /// Something of the current block already aired (its intro or a
    /// `block_start` rule): the block is not opened again.
    pub block_opened: bool,
    /// Already decided items placed first (retimed from `from`). Used when
    /// the engine keeps the rest of the current block and replans after it.
    pub prefix: Vec<RundownItem>,
    /// Start planning with the block instance following this one.
    pub after_block: Option<String>,
}

impl PlanRequest {
    pub fn new(from: WallTime, until: WallTime) -> Self {
        PlanRequest { from, until, current_block: None, block_items_done: 0, block_opened: false, prefix: vec![], after_block: None }
    }
}

/// Plan a rundown for `[from, until)`.
pub fn plan(input: &PlanInput, state: &PlanState, from: WallTime, until: WallTime) -> Rundown {
    plan_req(input, state, &PlanRequest::new(from, until))
}

/// Plan with full control over continuation.
pub fn plan_req(input: &PlanInput, state: &PlanState, req: &PlanRequest) -> Rundown {
    // smart playlists take their media from the library at planning time
    let expanded;
    let smart_input;
    let input = if input.playlists.iter().any(|p| p.smart.is_some()) {
        expanded = crate::smart::expand_all(input.playlists, input.library, req.from, input.history);
        smart_input = PlanInput { playlists: &expanded, ..*input };
        &smart_input
    } else {
        input
    };
    // Sequential mode is modelled as one endless follow block.
    let seq_block = match input.mode {
        PlanMode::Sequential { playlist } => {
            Some(Block::new("main", None, BlockSource::Playlist { playlist: playlist.clone(), restart: false }))
        }
        PlanMode::Grid => None,
    };
    let mut p = Planner::new(input, state, &[&req.from.to_string()], req.from.format(STAMP).to_string());
    p.push_prefix(req);
    match (input.mode, seq_block.as_ref()) {
        (PlanMode::Sequential { playlist }, Some(b)) => p.plan_sequential(playlist, b, req),
        _ => p.plan_grid(req),
    }
    let mut r = Rundown { items: p.out, warnings: p.warnings };
    transitions::apply_transitions(&mut r, input.rules);
    r
}

/// Plan a video of its own: `block` once, as if the channel went on air
/// with it at `from` and off air after it. All rules apply; what comes out
/// does not depend on when it is asked, unless a rule looks at the clock.
pub fn plan_video(input: &PlanInput, block: &Block, from: WallTime, until: WallTime) -> Rundown {
    let expanded = crate::smart::expand_all(input.playlists, input.library, from, input.history);
    let input = &PlanInput { playlists: &expanded, ..*input };
    let mut p = Planner::new(input, &PlanState::default(), &["video"], format!("video-{}", from.format(STAMP)));
    p.video = true;
    p.plan_video(block, from, until);
    let mut r = Rundown { items: p.out, warnings: p.warnings };
    transitions::apply_transitions(&mut r, input.rules);
    r
}

#[cfg(test)]
mod tests;

/// Build an unscheduled ad break starting at `at` (manual insertion).
pub fn ad_break_now(input: &PlanInput, state: &PlanState, ad_break: &str, at: WallTime) -> Vec<RundownItem> {
    let Some(brk) = input.rules.ad_break(ad_break) else { return vec![] };
    let mut p = Planner::new(input, state, &[&at.to_string(), ad_break], format!("manual-{}", at.format(STAMP)));
    let items = p.build_ad_break(brk, at, Some(ad_break), false, 0);
    p.push_ad_items(items, at, None, false);
    p.out
}

/// Opening / closing inserts are built only for an actual broadcast
/// lifecycle event, never as part of a rolling scheduling horizon.
pub fn broadcast_bookend(input: &PlanInput, state: &PlanState, at: WallTime, opening: bool) -> Vec<RundownItem> {
    let mut p = Planner::new(input, state, &[&at.to_string(), "broadcast"], format!("bookend-{}", at.format(STAMP)));
    p.broadcast_edge(&mut { at }, opening);
    let mut result = Rundown { items: p.out, warnings: p.warnings };
    transitions::apply_transitions(&mut result, input.rules);
    result.items
}
