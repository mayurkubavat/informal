//! First-UIP conflict analysis, recursive clause minimization, backtracking,
//! and decision branching for [`Mini`].

use super::{var, Mini, Val, Var};
use crate::Lit;

impl Mini {
    pub(super) fn bump_var(&mut self, v: Var) {
        self.activity[v] += self.var_inc;
        if self.activity[v] > 1e100 {
            for a in self.activity.iter_mut() {
                *a *= 1e-100;
            }
            self.var_inc *= 1e-100;
        }
        if self.restricted {
            self.heap_dirty = true;
        } else {
            self.heap.update(v, &self.activity);
        }
    }

    pub(super) fn bump_clause(&mut self, ci: usize) {
        let c = &mut self.clauses[ci];
        c.activity += self.cla_inc;
        if c.activity > 1e20 {
            for c in self.clauses.iter_mut().filter(|c| c.learnt) {
                c.activity *= 1e-20;
            }
            self.cla_inc *= 1e-20;
        }
    }

    /// First-UIP analysis into `self.ana_learnt` (asserting literal at `[0]`),
    /// returning the backjump level.
    pub(super) fn analyze(&mut self, mut confl: u32) -> u32 {
        self.ana_learnt.clear();
        self.ana_learnt.push(0);
        self.ana_clear.clear();
        let mut path = 0usize;
        let mut p: Lit = 0;
        let mut idx = self.trail.len();
        let cur_lvl = self.decision_level();
        loop {
            let hdr = self.clauses[confl as usize];
            if hdr.learnt {
                self.bump_clause(confl as usize);
            }
            let start = hdr.start as usize;
            let end = start + hdr.len as usize;
            for k in start..end {
                let q = self.lits[k];
                if q == p {
                    continue;
                }
                let v = var(q);
                if self.seen[v] == 0 && self.level[v] > 0 {
                    self.seen[v] = 1;
                    self.ana_clear.push(v);
                    self.bump_var(v);
                    if self.level[v] >= cur_lvl {
                        path += 1;
                    } else {
                        self.ana_learnt.push(q);
                    }
                }
            }
            loop {
                idx -= 1;
                if self.seen[var(self.trail[idx])] != 0 {
                    break;
                }
            }
            p = self.trail[idx];
            self.seen[var(p)] = 0;
            path -= 1;
            if path == 0 {
                break;
            }
            confl = self.reason[var(p)].expect("propagated literal has a reason");
        }
        self.ana_learnt[0] = -p;

        // Recursive clause minimization (MiniSat `litRedundant`) with level mask.
        let mut abstract_levels = 0u64;
        for i in 1..self.ana_learnt.len() {
            abstract_levels |= 1u64 << (self.level[var(self.ana_learnt[i])] & 63);
        }
        let mut write = 1usize;
        for read in 1..self.ana_learnt.len() {
            let l = self.ana_learnt[read];
            if self.reason[var(l)].is_none() || !self.lit_redundant(l, abstract_levels) {
                self.ana_learnt[write] = l;
                write += 1;
            }
        }
        self.ana_learnt.truncate(write);

        for &v in &self.ana_clear {
            self.seen[v] = 0;
        }
        self.ana_clear.clear();

        // Backjump level: the highest level among the rest; put it second.
        let mut bt = 0;
        if self.ana_learnt.len() > 1 {
            let mut max_i = 1;
            let mut max_lvl = self.level[var(self.ana_learnt[1])];
            for i in 2..self.ana_learnt.len() {
                let lv = self.level[var(self.ana_learnt[i])];
                if lv > max_lvl {
                    max_lvl = lv;
                    max_i = i;
                }
            }
            self.ana_learnt.swap(1, max_i);
            bt = max_lvl;
        }
        bt
    }

    /// Recursive minimization: `l` is redundant if every path through reason
    /// clauses terminates in literals already in `ana_learnt` (`seen == 1`),
    /// previously confirmed redundant (`seen == 2`), or fixed at level 0.
    fn lit_redundant(&mut self, l: Lit, abstract_levels: u64) -> bool {
        let top = self.ana_clear.len();
        self.ana_stack.clear();
        self.ana_stack.push(var(l));
        while let Some(v) = self.ana_stack.pop() {
            let Some(r) = self.reason[v] else {
                for &u in &self.ana_clear[top..] {
                    self.seen[u] = 3;
                }
                return false;
            };
            let hdr = self.clauses[r as usize];
            let start = hdr.start as usize;
            let end = start + hdr.len as usize;
            for k in start..end {
                let q = self.lits[k];
                let qv = var(q);
                if qv == v {
                    continue;
                }
                let lv = self.level[qv];
                if lv == 0 || self.seen[qv] == 1 || self.seen[qv] == 2 {
                    continue;
                }
                if self.seen[qv] == 3
                    || self.reason[qv].is_none()
                    || (abstract_levels & (1u64 << (lv & 63))) == 0
                {
                    for &u in &self.ana_clear[top..] {
                        self.seen[u] = 3;
                    }
                    return false;
                }
                self.seen[qv] = 2;
                self.ana_clear.push(qv);
                self.ana_stack.push(qv);
            }
        }
        true
    }

    /// The assumptions responsible for a conflict on `p` (MiniSat's
    /// analyzeFinal): stored negated in `self.conflict`.
    pub(super) fn analyze_final(&mut self, p: Lit) {
        self.conflict.clear();
        self.conflict.push(p);
        if self.decision_level() == 0 {
            return;
        }
        self.seen[var(p)] = 1;
        for i in (self.trail_lim[0]..self.trail.len()).rev() {
            let x = var(self.trail[i]);
            if self.seen[x] == 0 {
                continue;
            }
            match self.reason[x] {
                None => {
                    if self.level[x] > 0 {
                        self.conflict.push(-self.trail[i]);
                    }
                }
                Some(r) => {
                    let hdr = self.clauses[r as usize];
                    let start = hdr.start as usize;
                    let end = start + hdr.len as usize;
                    for k in start..end {
                        let q = self.lits[k];
                        let qv = var(q);
                        if qv != x && self.level[qv] > 0 {
                            self.seen[qv] = 1;
                        }
                    }
                }
            }
            self.seen[x] = 0;
        }
        self.seen[var(p)] = 0;
    }

    pub(super) fn cancel_until(&mut self, lvl: u32) {
        if self.decision_level() <= lvl {
            return;
        }
        self.dom_head = 0;
        let lim = self.trail_lim[lvl as usize];
        let reinsert = !self.restricted && !self.heap_dirty;
        for i in (lim..self.trail.len()).rev() {
            let v = var(self.trail[i]);
            self.phase[v] = self.trail[i] > 0;
            self.assign[v] = Val::Undef;
            self.reason[v] = None;
            if reinsert {
                self.heap.insert(v, &self.activity);
            }
        }
        self.trail.truncate(lim);
        self.trail_lim.truncate(lvl as usize);
        self.qhead = lim;
    }

    pub(super) fn pick(&mut self) -> Option<Lit> {
        if self.restricted {
            // IC3 queries make few decisions; a scan of the (small) domain
            // beats draining a heap of every variable in the solver.
            while self.dom_head < self.dom.len()
                && self.assign[self.dom[self.dom_head]] != Val::Undef
            {
                self.dom_head += 1;
            }
            let v = *self.dom.get(self.dom_head)? as Lit;
            return Some(if self.phase[v as usize] { v } else { -v });
        }
        while let Some(v) = self.heap.pop(&self.activity) {
            if self.assign[v] == Val::Undef {
                let v = v as Lit;
                return Some(if self.phase[v as usize] { v } else { -v });
            }
        }
        None
    }
}
