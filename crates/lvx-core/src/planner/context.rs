//! Planner working state shared by all planning stages.

use crate::WallTime;
use crate::history::Overlay;
use crate::media::{MediaItem, MediaKind};
use crate::playlist::{Cursor, Playlist};
use crate::rng::Rng;
use crate::rules::{AdBreak, MatchCtx};
use crate::rundown::{PlanWarning, RundownItem, WarningKind};
use crate::schedule::Block;

use super::jingles::Turn;
use super::{PLAN_SEQ, PlanInput, PlanState};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::Ordering;

/// The planner: one instance per planning pass.
pub(super) struct Planner<'a, 'h> {
    pub(super) inp: &'a PlanInput<'a>,
    /// Working copy of the persisted state (cursors, rotations).
    pub(super) st: PlanState,
    /// Real history plus what was planned so far in this pass.
    pub(super) hist: Overlay<'h>,
    pub(super) rng: Rng,
    pub(super) out: Vec<RundownItem>,
    pub(super) warnings: Vec<PlanWarning>,
    pub(super) seq: u64,
    pub(super) uid_base: String,
    /// Start of the next fixed-time block after the one being filled.
    pub(super) next_fixed: Option<WallTime>,
    /// A video of its own: no slate ever pads it, and the grid is only
    /// looked at.
    pub(super) video: bool,
    /// Items before this index end at a fixed start: they do not move.
    pub(super) settled: usize,
    /// Whose turn it was before each planned rule item, by item uid.
    pub(super) turns: HashMap<String, Turn>,
    /// Playback orders worked out in this pass, by playlist (its address:
    /// the input does not move) and cycle.
    pub(super) orders: HashMap<(*const Playlist, u64), Rc<[usize]>>,
}

/// A block occurrence being planned.
#[derive(Clone)]
pub(super) struct Inst<'a> {
    /// `date:block_id`
    pub(super) key: String,
    pub(super) block: &'a Block,
    pub(super) fixed: Option<WallTime>,
}

/// Source iterator state for the block being filled.
pub(super) enum Src<'a> {
    Playlist { pl: &'a Playlist, cursor: Cursor },
    Media { items: &'a [String], pos: usize },
    Category { category: &'a str, kind: MediaKind },
    AdBreak { brk: &'a AdBreak },
    Scene { m: &'a MediaItem, duration: Option<crate::Dur> },
    Empty,
}

/// Owned match context (so it can outlive borrows of the planner).
pub(super) struct MatchCtxOwned {
    pub(super) at: WallTime,
    pub(super) category: Option<String>,
    pub(super) playlist: Option<String>,
    pub(super) block: Option<String>,
    pub(super) media: Option<String>,
    pub(super) kind: Option<MediaKind>,
}

impl MatchCtxOwned {
    pub(super) fn as_ctx(&self) -> MatchCtx<'_> {
        MatchCtx {
            at: Some(self.at),
            category: self.category.as_deref(),
            playlist: self.playlist.as_deref(),
            block: self.block.as_deref(),
            media: self.media.as_deref(),
            kind: self.kind,
        }
    }
}

impl<'a, 'h> Planner<'a, 'h>
where
    'a: 'h,
{
    /// A fresh pass; `seed` tells its random picks from those of others.
    pub(super) fn new(inp: &'a PlanInput<'a>, state: &PlanState, seed: &[&str], uid_base: String) -> Self {
        Planner {
            inp,
            st: state.clone(),
            hist: Overlay::new(inp.history),
            rng: Rng::derive(inp.seed, seed),
            out: Vec::new(),
            warnings: Vec::new(),
            seq: 0,
            next_fixed: None,
            video: false,
            settled: 0,
            turns: HashMap::new(),
            orders: HashMap::new(),
            uid_base: format!("{uid_base}-{}", PLAN_SEQ.fetch_add(1, Ordering::Relaxed)),
        }
    }

    pub(super) fn warn(&mut self, kind: WarningKind, at: Option<WallTime>, msg: impl Into<String>) {
        self.warnings.push(PlanWarning { kind, at, message: msg.into() });
    }

    pub(super) fn uid(&mut self) -> String {
        self.seq += 1;
        format!("{}-{:05}", self.uid_base, self.seq)
    }

    pub(super) fn playlist(&self, id: &str) -> Option<&'a Playlist> {
        self.inp.playlists.iter().find(|p| p.id == id)
    }

    pub(super) fn media(&self, id: &str) -> Option<&'a MediaItem> {
        self.inp.library.get(id)
    }
}
