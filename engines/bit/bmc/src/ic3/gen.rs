//! Minimal inductive clause (MIC) generalization, CTG/EXCTG down-blocking,
//! lower-frame promotion (H12), and proof-obligation blocking for IC3 / PDR.

use super::{Cube, Ic3, Obligation};
use informal_aig::{neg, var, Lit};
use informal_engine::RunContext;
use std::collections::BinaryHeap;

impl<'g> Ic3<'g> {
    /// H12: try to promote an existing lemma below `level` that covers `cube`
    /// and is now inductive at `level` (or higher). Tests at most 3 candidates,
    /// highest frame first. Returns `true` if a lemma was promoted.
    fn promote_for(&mut self, cube: &[Lit], level: usize) -> bool {
        let mut cands: Vec<(usize, Cube)> = Vec::new();
        'levels: for j in (1..level).rev() {
            for l in &self.frames[j] {
                if l.len() <= cube.len()
                    && !l.iter().any(|&x| self.is_aux(x))
                    && self.covers(l, cube)
                {
                    cands.push((j, l.clone()));
                    if cands.len() == 3 {
                        break 'levels;
                    }
                }
            }
        }
        for (j, l) in cands {
            self.stats_promote_tried += 1;
            if self.relative_inductive(&l, level, false).is_err() {
                continue;
            }
            let mut lvl = level;
            while lvl < self.top() && self.relative_inductive(&l, lvl + 1, false).is_ok() {
                lvl += 1;
            }
            if let Some(pos) = self.frames[j].iter().position(|x| *x == l) {
                self.frames[j].swap_remove(pos);
                self.frame_sigs[j].swap_remove(pos);
            }
            self.stats_promoted += 1;
            self.trace_src = "promote";
            self.add_lemma(l, lvl);
            self.trace_src = "po";
            return true;
        }
        false
    }

    /// Generalize `cube` at frame `i` via MIC with CTG/EXCTG down-blocking
    /// (Hassan, Bradley & Somenzi, FMCAD'13).
    ///
    /// # Generalization invariant
    /// On entry `cube` is disjoint from `Init` and blocked at level `i`
    /// relative to `F_{i-1}`. Every accepted literal drop or EXCTG replacement
    /// preserves both properties (`!intersects_init` and `relative_inductive`
    /// at level `i`).
    pub(super) fn generalize(
        &mut self,
        mut cube: Cube,
        i: usize,
        depth: usize,
        ctx: &RunContext,
    ) -> Cube {
        let mut order = cube.clone();
        if self.cfg.dynamic_order {
            let ema = &self.drop_ema;
            if self.cfg.reverse_drop {
                order.reverse();
            }
            order.sort_by(|&a, &b| {
                let fa = ema.get(a as usize).copied().unwrap_or(0.25);
                let fb = ema.get(b as usize).copied().unwrap_or(0.25);
                fa.total_cmp(&fb)
            });
        } else if self.cfg.activity_order {
            // Least active first; reverse_drop breaks ties the other way.
            let act = &self.act;
            if self.cfg.reverse_drop {
                order.reverse();
            }
            order.sort_by(|&a, &b| act[var(a) as usize].total_cmp(&act[var(b) as usize]));
        } else if self.cfg.reverse_drop {
            order.reverse();
        }
        if depth == 0 {
            self.stats_mic += 1;
            self.stats_mic_in_len += cube.len();
        }
        // Parent lemma: a lemma of level i-1 whose literals all occur in
        // the cube. If it holds at level i too, it is the result (already
        // general); otherwise its literals are tried last.
        let mut parent: Option<Cube> = None;
        if self.cfg.parent_lemma && depth == 0 && i >= 2 {
            parent = self.frames[i - 1]
                .iter()
                .filter(|p| p.iter().all(|l| cube.binary_search(l).is_ok()))
                .min_by_key(|p| p.len())
                .cloned();
            if let Some(p) = &parent {
                if p.len() < cube.len() {
                    if let Ok(core) = self.relative_inductive(p, i, false) {
                        self.stats_parent_hits += 1;
                        self.stats_mic_len += core.len();
                        if self.cfg.parent_ctp {
                            self.parent_derived.insert(core.clone());
                        }
                        return core;
                    }
                }
            }
        }
        if let Some(p) = &parent {
            // Stable: literals outside the parent first.
            order.sort_by_key(|l| p.binary_search(l).is_ok());
        }
        for l in order {
            if ctx.should_stop() {
                break;
            }
            let Ok(pos) = cube.binary_search(&l) else {
                continue; // already gone with an earlier core
            };
            if self.drop_hist.len() <= l as usize {
                self.drop_hist.resize(l as usize + 1, (0, 0));
            }
            if self.drop_ema.len() <= l as usize {
                self.drop_ema.resize(l as usize + 1, 0.25);
            }
            let (streak, skips) = self.drop_hist[l as usize];
            if self.cfg.drop_skip > 0 && streak >= self.cfg.drop_skip && skips < 15 {
                self.drop_hist[l as usize].1 += 1;
                self.stats_drop_skipped += 1;
                continue;
            }
            let mut cand = cube.clone();
            cand.remove(pos);
            if let Some(core) = self.ctg_down(cand.clone(), i, depth, ctx) {
                cube = core;
                self.stats_drop_ok += 1;
                self.drop_hist[l as usize] = (0, 0);
                self.drop_ema[l as usize] *= 0.85;
            } else if self.cfg.exctg && depth == 0 && cand.len() >= 2 {
                if let Some(ex) = self.try_exctg(&cand, l, i) {
                    cube = ex;
                    self.stats_exctg += 1;
                    self.drop_hist[l as usize] = (0, 0);
                    self.drop_ema[l as usize] *= 0.9;
                } else {
                    self.stats_drop_fail += 1;
                    self.stats_drop_fail_streak += (streak >= 20) as usize;
                    self.drop_hist[l as usize] = (streak.saturating_add(1), 0);
                    self.drop_ema[l as usize] = 0.85 * self.drop_ema[l as usize] + 0.15;
                }
            } else {
                self.stats_drop_fail += 1;
                self.stats_drop_fail_streak += (streak >= 20) as usize;
                self.drop_hist[l as usize] = (streak.saturating_add(1), 0);
                self.drop_ema[l as usize] = 0.85 * self.drop_ema[l as usize] + 0.15;
            }
        }
        if depth == 0 {
            self.stats_mic_len += cube.len();
            if self.aux_cap > 0 && self.cfg.derive && !self.aux.is_empty() {
                cube = self.widen_with_predicate(cube, i);
            }
            if self.cfg.parent_ctp && parent.is_some() {
                self.parent_derived.insert(cube.clone());
            }
        }
        cube
    }

    fn block_ctg_rec(
        &mut self,
        cube: Cube,
        lvl: usize,
        depth: usize,
        limit: &mut usize,
        added: &mut usize,
        ctx: &RunContext,
    ) -> bool {
        if lvl == 0 || *limit == 0 || self.intersects_init(&cube) || ctx.should_stop() {
            return false;
        }
        *limit -= 1;
        loop {
            if ctx.should_stop() {
                return false;
            }
            if self.already_blocked(&cube, lvl) {
                return true;
            }
            let want_pred = *limit > 0 && lvl > 1;
            match self.relative_inductive(&cube, lvl, want_pred) {
                Ok(core) => {
                    *added += 1;
                    let g = self.generalize(core, lvl, depth + 1, ctx);
                    let mut push_lvl = lvl;
                    while push_lvl < self.top()
                        && self.relative_inductive(&g, push_lvl + 1, false).is_ok()
                    {
                        push_lvl += 1;
                    }
                    self.trace_src = "ctg";
                    self.add_lemma(g, push_lvl);
                    self.trace_src = "po";
                    return true;
                }
                Err(Some(pred)) => {
                    if !self.block_ctg_rec(pred, lvl - 1, depth, limit, added, ctx) {
                        return false;
                    }
                }
                Err(None) => return false,
            }
        }
    }

    fn ctg_down(
        &mut self,
        mut cube: Cube,
        i: usize,
        depth: usize,
        ctx: &RunContext,
    ) -> Option<Cube> {
        let mut ctgs = 0;
        let mut added = 0;
        let r = loop {
            if cube.is_empty() || self.intersects_init(&cube) || ctx.should_stop() {
                break None;
            }
            match self.relative_inductive(&cube, i, true) {
                Ok(core) => break (!self.intersects_init(&core)).then_some(core),
                Err(None) => break None,
                Err(Some(ctg)) => {
                    if depth < self.cfg.max_ctg_depth
                        && ctgs < self.cfg.max_ctgs
                        && i > 1
                        && !self.intersects_init(&ctg)
                    {
                        let mut limit = self.cfg.ctg_limit.max(1);
                        if self.block_ctg_rec(
                            ctg.clone(),
                            i - 1,
                            depth,
                            &mut limit,
                            &mut added,
                            ctx,
                        ) {
                            ctgs += 1;
                            continue;
                        }
                    }
                    // Join: keep only the literals the CTG state shares.
                    ctgs = 0;
                    let joined: Cube = cube
                        .iter()
                        .copied()
                        .filter(|l| ctg.binary_search(l).is_ok())
                        .collect();
                    if joined.len() == cube.len() {
                        break None;
                    }
                    cube = joined;
                }
            }
        };
        if r.is_some() {
            self.stats_ctg_ok += added;
        } else {
            self.stats_ctg_fail += added;
        }
        r
    }

    /// EXCTG literal-replacement generalization: when `cand = cube \ {dropped}`
    /// is not inductive at `i`, look for an existing lemma at `i` that shares
    /// `cand` except for a single replacement literal `m`
    /// (`var(m) != var(dropped)`), and test `cand U {!m}` for core reduction.
    fn try_exctg(&mut self, cand: &[Lit], dropped: Lit, i: usize) -> Option<Cube> {
        let mut repl: Option<Lit> = None;
        for lemma in &self.frames[i] {
            if lemma.len() != cand.len() + 1 {
                continue;
            }
            let mut diff = None;
            let mut sub_ok = true;
            for &ll in lemma {
                if cand.binary_search(&ll).is_err() {
                    if diff.is_none() && var(ll) != var(dropped) {
                        diff = Some(ll);
                    } else {
                        sub_ok = false;
                        break;
                    }
                }
            }
            if sub_ok {
                if let Some(d) = diff {
                    repl = Some(neg(d));
                    break;
                }
            }
        }
        let m = repl?;
        if cand.iter().any(|&x| var(x) == var(m)) {
            return None;
        }
        let mut trial = cand.to_vec();
        trial.push(m);
        trial.sort_unstable();
        if self.intersects_init(&trial) {
            return None;
        }
        let core = self.relative_inductive(&trial, i, false).ok()?;
        (core.len() < cand.len() + 1 && !self.intersects_init(&core)).then_some(core)
    }

    /// Recursively block a bad-state cube discovered at the top frame.
    ///
    /// Returns `Ok(true)` once blocked, `Ok(false)` when interrupted by `ctx`,
    /// or `Err(depth)` when a predecessor cube intersects `Init` (witnessing a
    /// real counterexample of length `depth`).
    pub(super) fn block(&mut self, cube: Cube, ctx: &RunContext) -> Result<bool, usize> {
        let mut q = BinaryHeap::new();
        q.push(Obligation {
            level: self.top(),
            depth: 0,
            branch_act: 0.0,
            cube,
        });
        while let Some(mut ob) = q.pop() {
            if ctx.should_stop() {
                return Ok(false);
            }
            self.import(ctx);
            if self.trace.is_some() {
                let (l, d, n) = (ob.level, ob.depth, ob.cube.len());
                self.tr(format_args!(
                    "{{\"e\":\"O\",\"lvl\":{l},\"d\":{d},\"n\":{n}}}"
                ));
            }
            // Every state of an obligation's cube reaches a bad state, so a
            // cube that meets the initial states is a real counterexample.
            if ob.level == 0 {
                return Err(ob.depth);
            }
            if self.intersects_init(&ob.cube) {
                if ctx.should_stop() {
                    return Ok(false);
                }
                return Err(ob.depth);
            }
            if self.already_blocked(&ob.cube, ob.level) {
                if ob.level < self.top() {
                    q.push(Obligation {
                        level: ob.level + 1,
                        ..ob
                    });
                }
                continue;
            }
            if self.cfg.promote && self.promote_for(&ob.cube, ob.level) {
                // The promoted lemma blocks the cube at this level (or
                // higher): the obligation is taken up again one level up.
                q.push(ob);
                continue;
            }
            ob.branch_act += 1.0;
            match self.relative_inductive(&ob.cube, ob.level, true) {
                Ok(core) => {
                    if self.cfg.cti_mine && !self.has_inn && self.cti_samples.len() < 128 {
                        self.cti_samples.push(ob.cube.clone());
                    }
                    let g = if self.cfg.dynamic_ctg {
                        let saved = (
                            self.cfg.max_ctgs,
                            self.cfg.max_ctg_depth,
                            self.cfg.ctg_limit,
                        );
                        let act = ob.branch_act;
                        let (max_ctgs, max_ctg_depth, ctg_limit) = if act >= 40.0 {
                            let lim = ((act - 40.0).powf(0.45) * 2.0 + 5.0).round() as usize;
                            (5, 1, lim.clamp(5, 25))
                        } else if act >= 10.0 {
                            ((((act - 10.0) as usize) / 10 + 2).min(5), 1, 1)
                        } else {
                            (0, 0, 1)
                        };
                        self.cfg.max_ctgs = max_ctgs;
                        self.cfg.max_ctg_depth = max_ctg_depth;
                        self.cfg.ctg_limit = ctg_limit;
                        let res = self.generalize(core, ob.level, 0, ctx);
                        (
                            self.cfg.max_ctgs,
                            self.cfg.max_ctg_depth,
                            self.cfg.ctg_limit,
                        ) = saved;
                        res
                    } else {
                        self.generalize(core, ob.level, 0, ctx)
                    };
                    // Push the lemma as high as it stays inductive.
                    let mut lvl = ob.level;
                    while lvl < self.top() && self.relative_inductive(&g, lvl + 1, false).is_ok() {
                        lvl += 1;
                    }
                    self.add_lemma(g, lvl);
                    if lvl < self.top() {
                        q.push(Obligation {
                            level: lvl + 1,
                            ..ob
                        });
                    }
                }
                Err(pred) => {
                    // A predecessor in F_{level-1}.
                    let Some(pred) = pred else { return Ok(false) };
                    let (lvl, depth, branch_act) = (ob.level, ob.depth, ob.branch_act);
                    q.push(ob);
                    q.push(Obligation {
                        level: lvl - 1,
                        depth: depth + 1,
                        branch_act,
                        cube: pred,
                    });
                }
            }
        }
        Ok(true)
    }
}
