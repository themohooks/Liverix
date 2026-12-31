//! One jingle per junction. A junction is everything between two pieces of
//! content; jingle rules that fire at it take turns, whichever trigger
//! fired: the higher priority first, then the rule that has been silent
//! the longest.

use std::cmp::Reverse;

use crate::media::MediaKind;
use crate::rules::{InsertAction, InsertionRule, TimeConflict, Trigger};
use crate::rundown::{Origin, RundownItem};
use crate::{WallTime, add_ms};

use super::PlanState;
use super::context::{Inst, Planner};

/// What an item means for the junction it stands at.
pub(super) enum Mark<'i> {
    /// Content: the junction before it is over.
    Content,
    /// Placed by this rule or ad break ("" = a jingle of nobody's rule: a
    /// block's own intro / outro, one put on air by hand).
    Placed(&'i str),
    Nothing,
}

pub(super) fn mark(it: &RundownItem) -> Mark<'_> {
    match it.origin {
        Origin::Main | Origin::Filler => Mark::Content,
        Origin::Slate => Mark::Nothing,
        Origin::BlockBookend => Mark::Placed(""),
        Origin::Rule => it.rule.as_deref().map_or(Mark::Nothing, Mark::Placed),
        Origin::Manual => match it.kind {
            MediaKind::Jingle => Mark::Placed(it.rule.as_deref().unwrap_or("")),
            MediaKind::Ad | MediaKind::Promo => Mark::Nothing,
            _ => Mark::Content,
        },
    }
}

/// Queue state of a rule before it placed an item, to give the turn back.
pub(super) struct Turn {
    fired: Option<WallTime>,
    pick: Option<String>,
}

/// The tail of the plan and the queue before trying a main item.
pub(super) struct Snapshot {
    from: usize,
    tail: Vec<RundownItem>,
    rule_last_fired: std::collections::HashMap<String, WallTime>,
    last_pick: std::collections::HashMap<String, String>,
}

/// A jingle standing at the current junction: its index in the plan
/// (`None`: already aired) and its rule (`None`: nobody's).
struct Standing<'a> {
    index: Option<usize>,
    rule: Option<&'a InsertionRule>,
}

fn is_jingle(r: &InsertionRule) -> bool {
    matches!(r.action, InsertAction::Jingle { .. })
}

/// Airs at an exact time, cutting content.
fn interrupts(r: &InsertionRule) -> bool {
    r.time_conflict == TimeConflict::Truncate && matches!(r.trigger, Trigger::AtTimes { .. } | Trigger::Hourly { .. })
}

impl PlanState {
    /// Keep [`PlanState::jingles`] up to date with an item that aired.
    pub(super) fn mark_junction(&mut self, it: &RundownItem) {
        match mark(it) {
            Mark::Content => self.jingles.clear(),
            Mark::Placed(id) if !self.jingles.iter().any(|j| j == id) => self.jingles.push(id.to_string()),
            _ => {}
        }
    }
}

impl<'a, 'h> Planner<'a, 'h>
where
    'a: 'h,
{
    /// Order fired rules by priority; jingles of equal priority queue up
    /// (the longest silent first) in the places they hold in the list. One
    /// rule per group survives, but its jingles stay to take turns.
    pub(super) fn order_rules(&self, v: &mut Vec<&'a InsertionRule>) {
        v.sort_by_key(|r| Reverse(r.priority));
        for same in v.chunk_by_mut(|a, b| a.priority == b.priority) {
            let mut queue: Vec<&'a InsertionRule> = same.iter().copied().filter(|r| is_jingle(r)).collect();
            queue.sort_by_key(|r| self.st.rule_last_fired.get(&r.id));
            let places = same.iter_mut().filter(|r| is_jingle(r));
            for (place, r) in places.zip(queue) {
                *place = r;
            }
        }
        let mut groups: Vec<(&str, bool)> = Vec::new();
        v.retain(|r| {
            let Some(g) = r.group.as_deref() else { return true };
            match groups.iter().find(|(name, _)| *name == g) {
                Some((_, jingle)) => *jingle && is_jingle(r),
                None => {
                    groups.push((g, is_jingle(r)));
                    true
                }
            }
        });
    }

    /// Let a fired rule insert its media at `t` (advancing `t`). A jingle
    /// goes only where none stands yet, or takes the place of a planned one
    /// that is behind it in the queue.
    pub(super) fn apply_rule(&mut self, r: &'a InsertionRule, t: &mut WallTime, inst: Option<&Inst<'a>>) {
        if !is_jingle(r) {
            self.insert_rule(r, t, inst);
            return;
        }
        let standing = self.standing();
        if interrupts(r) {
            // it always airs; of several due at the same second, one does
            let taken = standing.iter().filter_map(|s| s.rule).any(|q| {
                q.id != r.id
                    && interrupts(q)
                    && self
                        .st
                        .rule_last_fired
                        .get(&q.id)
                        .is_some_and(|f| r.trigger.occurrence(add_ms(*f, -5_000), add_ms(*f, 1_000)).is_some())
            });
            if !taken {
                self.insert_jingle(r, t, inst);
            }
            return;
        }
        let closing = r.trigger == Trigger::BroadcastEnd;
        match standing.as_slice() {
            [] => {
                self.insert_jingle(r, t, inst);
            }
            [Standing { index: Some(i), rule: Some(q) }] if self.outranks(r, q, *i) => {
                let i = *i;
                if self.insert_jingle(r, t, inst) {
                    self.take_out(i, t);
                }
            }
            // the broadcast never ends without its closing jingle
            s if closing && !s.iter().any(|s| s.rule.is_some_and(|q| q.trigger == r.trigger)) => {
                self.insert_jingle(r, t, inst);
            }
            _ => {}
        }
    }

    /// Jingles at the current junction, the latest first.
    fn standing(&self) -> Vec<Standing<'a>> {
        let mut found = Vec::new();
        let mut add = |index: Option<usize>, id: &str| {
            let rule = self.inp.rules.rules.iter().find(|r| r.id == id);
            if id.is_empty() || rule.is_some_and(is_jingle) {
                found.push(Standing { index, rule });
            }
        };
        for (i, it) in self.out.iter().enumerate().rev() {
            match mark(it) {
                Mark::Content => return found,
                Mark::Placed(id) => add(Some(i), id),
                Mark::Nothing => {}
            }
        }
        for id in &self.st.jingles {
            add(None, id);
        }
        found
    }

    /// Whether `r` takes the place of the jingle of `q` planned at `i`.
    fn outranks(&self, r: &InsertionRule, q: &InsertionRule, i: usize) -> bool {
        // what stands before a fixed start, or is tied to the clock, stays
        let movable = i >= self.settled
            && self.out[i].fixed_start.is_none()
            && self.out[i + 1..].iter().all(|it| it.fixed_start.is_none() && it.end_at.is_none());
        let Some(turn) = self.turns.get(&self.out[i].uid).filter(|_| movable && !interrupts(q)) else { return false };
        if r.trigger == Trigger::BroadcastEnd && q.trigger != r.trigger {
            return true;
        }
        let fired = self.st.rule_last_fired.get(&r.id);
        r.priority > q.priority || (r.priority == q.priority && fired < turn.fired.as_ref())
    }

    fn turn_of(&self, rule: &str) -> Turn {
        Turn { fired: self.st.rule_last_fired.get(rule).copied(), pick: self.st.last_pick.get(rule).cloned() }
    }

    /// Remember whose turn it was before item `uid` of `rule` is committed.
    pub(super) fn remember_turn(&mut self, uid: &str, rule: &str) {
        let turn = self.turn_of(rule);
        self.turns.insert(uid.to_string(), turn);
    }

    fn insert_jingle(&mut self, r: &'a InsertionRule, t: &mut WallTime, inst: Option<&Inst<'a>>) -> bool {
        let turn = self.turn_of(&r.id);
        let placed = self.insert_rule(r, t, inst);
        if placed && let Some(it) = self.out.last() {
            self.turns.insert(it.uid.clone(), turn);
        }
        placed
    }

    /// Take the jingle at `i` out of the plan: what follows moves up, its
    /// rule gets the turn back.
    fn take_out(&mut self, i: usize, t: &mut WallTime) {
        let gone = self.out.remove(i);
        for it in &mut self.out[i..] {
            let start = add_ms(it.start, -gone.duration_ms);
            if let Some(f) = it.rule.as_ref().and_then(|r| self.st.rule_last_fired.get_mut(r)).filter(|f| **f == it.start) {
                *f = start;
            }
            it.start = start;
        }
        *t = add_ms(*t, -gone.duration_ms);
        let (Some(id), Some(turn)) = (gone.rule, self.turns.remove(&gone.uid)) else { return };
        match turn.fired {
            Some(f) => self.st.rule_last_fired.insert(id.clone(), f),
            None => self.st.rule_last_fired.remove(&id),
        };
        match turn.pick {
            Some(p) => self.st.last_pick.insert(id, p),
            None => self.st.last_pick.remove(&id),
        };
    }

    /// State to return to when a main item turns out not to fit.
    pub(super) fn snapshot(&self) -> Snapshot {
        let from = self.standing().iter().filter_map(|s| s.index).min().unwrap_or(self.out.len());
        Snapshot {
            from,
            tail: self.out[from..].to_vec(),
            rule_last_fired: self.st.rule_last_fired.clone(),
            last_pick: self.st.last_pick.clone(),
        }
    }

    pub(super) fn restore(&mut self, s: Snapshot) {
        self.out.truncate(s.from);
        self.out.extend(s.tail);
        self.st.rule_last_fired = s.rule_last_fired;
        self.st.last_pick = s.last_pick;
    }
}
