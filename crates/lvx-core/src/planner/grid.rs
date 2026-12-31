//! Grid & sequential planning: walks block instances in time order.

use chrono::{Duration, NaiveDate};

use crate::rules::Trigger;
use crate::rundown::WarningKind;
use crate::schedule::{Block, BlockInstance};
use crate::{WallTime, diff_ms};

use super::context::{Inst, MatchCtxOwned, Planner};
use super::{MAX_ITEMS, PlanRequest};

impl<'a, 'h> Planner<'a, 'h>
where
    'a: 'h,
{
    /// Block instances covering `[from - 1 day, until + 1 day]`.
    pub(super) fn instances(&self, from: WallTime, until: WallTime) -> Vec<Inst<'a>> {
        self.instances_since(from.date() - Duration::days(1), until)
    }

    /// Block instances covering `[first, until + 1 day]`.
    fn instances_since(&self, first: NaiveDate, until: WallTime) -> Vec<Inst<'a>> {
        let mut out = Vec::new();
        let mut d = first;
        let last = until.date() + Duration::days(1);
        while d <= last {
            let restarted = self.st.grid_start.filter(|r| r.date() == d);
            for (n, bi) in self.inp.schedules.instances(d, self.inp.force_schedule).into_iter().enumerate() {
                let BlockInstance { date, block, fixed_start, .. } = bi;
                let fixed = match restarted {
                    Some(r) if n == 0 => Some(r),
                    Some(r) => fixed_start.filter(|f| *f > r),
                    None => fixed_start,
                };
                out.push(Inst { key: format!("{date}:{}", block.id), block, fixed });
            }
            d += Duration::days(1);
        }
        out
    }

    /// The instances to plan from. Blocks without a start time only follow
    /// each other, so the block on air may belong to a day long before
    /// yesterday: the grid then goes on from that day, unless a fixed block
    /// has started since.
    fn instances_for(&self, req: &PlanRequest) -> Vec<Inst<'a>> {
        let usual = self.instances(req.from, req.until);
        let Some(key) = req.after_block.as_ref().or(req.current_block.as_ref()) else { return usual };
        let day = key.split_once(':').and_then(|(d, _)| d.parse::<NaiveDate>().ok());
        let Some(day) = day.filter(|d| *d < req.from.date() - Duration::days(1)) else { return usual };
        let all = self.instances_since(day, req.until);
        match all.iter().position(|i| &i.key == key) {
            Some(p) if !all[p + 1..].iter().any(|i| i.fixed.is_some_and(|f| f <= req.from)) => all,
            _ => usual,
        }
    }

    pub(super) fn plan_grid(&mut self, req: &PlanRequest) {
        let (from, until) = (req.from, req.until);
        let insts = self.instances_for(req);
        if insts.is_empty() {
            self.warn(WarningKind::Gap, Some(from), "no schedule blocks for the planning period");
            self.slate(from, diff_ms(until, from), None);
            return;
        }
        // Continue the given block, else the latest fixed block already started.
        let after = req.after_block.as_ref().and_then(|k| insts.iter().position(|i| &i.key == k)).map(|i| i + 1);
        let start_idx = after
            .or_else(|| req.current_block.as_ref().and_then(|k| insts.iter().position(|i| &i.key == k)))
            .or_else(|| insts.iter().rposition(|i| i.fixed.is_some_and(|f| f <= from)))
            .unwrap_or(0);
        let mut t = self.out.last().map(|i| i.end()).unwrap_or(from);
        let continuing = after.is_some() || !self.out.is_empty();
        let mut items_done = if req.current_block.is_some() { req.block_items_done } else { 0 };
        let mut opened = req.current_block.is_some() && req.block_opened;
        let mut window_start = 0;
        let mut prev_block: Option<Inst<'a>> = None;

        for i in start_idx..insts.len() {
            if t >= until || self.out.len() >= MAX_ITEMS {
                break;
            }
            let inst = insts[i].clone();
            if let Some(fixed) = inst.fixed {
                // reached a fixed block: make the previous window end at `fixed`
                if i != start_idx || fixed > t || continuing {
                    if let Some(prev) = &prev_block {
                        self.between_blocks(prev, &mut t);
                    }
                    t = self.resolve_window(window_start, t, fixed, prev_block.as_ref());
                    window_start = self.out.len();
                }
                self.settled = self.out.len();
            } else if let Some(prev) = &prev_block {
                self.between_blocks(prev, &mut t);
            }
            let next_fixed = insts[i + 1..].iter().find_map(|x| x.fixed);
            let next_is_follow = insts.get(i + 1).is_some_and(|x| x.fixed.is_none());
            let first_idx = self.out.len();
            let resumed = opened && req.current_block.as_deref() == Some(inst.key.as_str());
            t = self.fill_block(&inst, t, next_fixed, next_is_follow, items_done, resumed, until);
            if let (Some(f), Some(first)) = (inst.fixed.filter(|f| *f >= from || i != start_idx), self.out.get_mut(first_idx)) {
                first.fixed_start = Some(f);
            }
            items_done = 0;
            opened = false;
            prev_block = Some(inst);
        }
    }

    pub(super) fn plan_sequential(&mut self, playlist: &str, block: &'a Block, req: &PlanRequest) {
        let (from, until) = (req.from, req.until);
        if self.playlist(playlist).is_none() {
            self.warn(WarningKind::Config, Some(from), format!("sequential playlist '{playlist}' not found"));
            self.slate(from, diff_ms(until, from), None);
            return;
        }
        let inst = Inst { key: "sequential:main".into(), block, fixed: None };
        let start = self.out.last().map(|i| i.end()).unwrap_or(from);
        let t = self.fill_block(&inst, start, None, false, req.block_items_done, req.block_opened, until);
        if t < until && self.out.is_empty() {
            self.slate(t, diff_ms(until, t), None);
        }
    }

    /// One block between the opening and the closing of the broadcast.
    pub(super) fn plan_video(&mut self, block: &'a Block, from: WallTime, until: WallTime) {
        let inst = Inst { key: format!("video:{}", block.id), block, fixed: None };
        let mut t = from;
        self.broadcast_edge(&mut t, true);
        t = self.fill_block(&inst, t, None, false, 0, false, until);
        if block.rules {
            self.between_blocks(&inst, &mut t);
        }
        self.broadcast_edge(&mut t, false);
    }

    /// Rules that open (`opening`) or close the broadcast.
    pub(super) fn broadcast_edge(&mut self, t: &mut WallTime, opening: bool) {
        let ctx = MatchCtxOwned { at: *t, category: None, playlist: None, block: None, media: None, kind: None };
        if opening {
            // whatever aired before the channel went off is another junction
            self.st.jingles.clear();
        }
        let edge = if opening { Trigger::BroadcastStart } else { Trigger::BroadcastEnd };
        for r in self.firing_rules(|r| r.trigger == edge, &ctx) {
            self.apply_rule(r, t, None);
        }
    }

    /// The next fixed start of the grid after `t`.
    pub(super) fn next_on_grid(&self, t: WallTime) -> Option<WallTime> {
        self.instances(t, t).into_iter().filter_map(|i| i.fixed).filter(|f| *f > t).min()
    }

    /// Rules with the `between_blocks` trigger.
    pub(super) fn between_blocks(&mut self, prev: &Inst<'a>, t: &mut WallTime) {
        let ctx = self.block_ctx(prev.block, *t);
        for r in self.firing_rules(|r| matches!(r.trigger, Trigger::BetweenBlocks), &ctx) {
            self.apply_rule(r, t, Some(prev));
        }
    }
}
