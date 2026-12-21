//! Forward lemma propagation, CTP blocking, Houdini invariant promotion (H2),
//! and coupled lower-blocker promotion (H3) for IC3 / PDR.

use super::{t, Cube, Ic3, Import};
use informal_aig::var;
use informal_engine::RunContext;

impl<'g> Ic3<'g> {
    /// Push lemmas forward across frames `1..top`; returns `true` when some
    /// frame `i` empties (establishing `F_i == F_{i+1}`, an inductive proof).
    ///
    /// # Propagation & H3 invariant
    /// A lemma `c` popped from `frames[i]` is either:
    /// - dropped if `level_of[c] > i` (already held at a higher frame or in
    ///   `inf`),
    /// - promoted to `inf` (`level_of[c] == usize::MAX`) by H3 micro-Houdini
    ///   during `push_lemma` (must NOT be demoted back to `i + 1`),
    /// - pushed to `frames[i + 1]` if `push_lemma` succeeds, or
    /// - retained in `frames[i]` (or expanded into its latch members if it
    ///   uses a derived predicate).
    pub(super) fn propagate(&mut self, ctx: &RunContext) -> bool {
        if self.trace.is_some() {
            let (sizes, q) = (self.frame_sizes(), self.stats_queries);
            self.tr(format_args!(
                "{{\"e\":\"F\",\"q\":{q},\"sizes\":{sizes:?}}}"
            ));
        }
        if self.single && self.aux_cap > 0 && self.cfg.derive {
            self.derive_groups();
        }
        for i in 1..self.top() {
            let mut lemmas: std::collections::VecDeque<Cube> =
                std::mem::take(&mut self.frames[i]).into();
            self.frame_sigs[i].clear();
            let mut stay = Vec::new();
            let mut stay_sigs = Vec::new();
            let mut consec_fails = 0usize;
            while let Some(c) = lemmas.pop_front() {
                if ctx.should_stop() {
                    let sig = self.sig_of(&c);
                    stay.push(c);
                    stay_sigs.push(sig);
                    continue;
                }
                if self.cfg.stall_push
                    && !stay.is_empty()
                    && consec_fails >= 48
                    && lemmas.len() > 64
                {
                    let sig = self.sig_of(&c);
                    stay.push(c);
                    stay_sigs.push(sig);
                    continue;
                }
                if self.level_of.get(&c).is_some_and(|&l| l > i) {
                    // The same cube is held higher up (an import, a
                    // promotion or a re-derivation): this copy is stale.
                    continue;
                }
                let pushed = self.push_lemma(&c, i, ctx);
                if !pushed && c.iter().any(|&l| self.is_aux(l)) {
                    // A group moves only as a whole; when it cannot, its
                    // members (still clauses of this frame) try alone.
                    lemmas.extend(self.expand(&c));
                    continue;
                }
                if self.trace.is_some() {
                    self.tr(format_args!(
                        "{{\"e\":\"P\",\"from\":{i},\"ok\":{pushed},\"lits\":{c:?}}}"
                    ));
                }
                if pushed {
                    consec_fails = 0;
                    // If H3 coupled promotion already moved `c` straight to
                    // `inf` (`usize::MAX`) or above `i + 1`, preserve that
                    // level instead of demoting it into `frames[i + 1]`.
                    if self.level_of.get(&c).is_some_and(|&l| l > i + 1) {
                        continue;
                    }
                    self.level_of.insert(c.clone(), i + 1);
                    self.publish(&c, i + 1);
                    let clause: Vec<i32> = c.iter().map(|&l| -t(l)).collect();
                    self.add_frame_clause(i + 1, &clause);
                    let sig = self.sig_of(&c);
                    self.frames[i + 1].push(c);
                    self.frame_sigs[i + 1].push(sig);
                } else {
                    consec_fails += 1;
                    let sig = self.sig_of(&c);
                    stay.push(c);
                    stay_sigs.push(sig);
                }
            }
            // Lemmas CTP added at level i while its list was taken.
            stay.append(&mut self.frames[i]);
            stay_sigs.append(&mut self.frame_sigs[i]);
            self.frames[i] = stay;
            self.frame_sigs[i] = stay_sigs;
            if self.frames[i].is_empty() {
                self.proof_level = Some(i);
                return true;
            }
        }
        false
    }

    /// Test whether lemma `c` of frame `i` holds in frame `i + 1`, optionally
    /// retrying via H3 coupled lower-blocker promotion or frontier CTP blocking.
    fn push_lemma(&mut self, c: &Cube, i: usize, ctx: &RunContext) -> bool {
        let mut ctps = 0;
        let mut coupled_tried = false;
        let eff_max_ctps = if self.cfg.parent_ctp {
            if self.parent_derived.contains(c) || c.len() <= 3 {
                self.cfg.max_ctps.max(2)
            } else {
                0
            }
        } else {
            self.cfg.max_ctps
        };
        loop {
            // Only at the frontier: lower down, CTP lemmas cost more than
            // the pushes they win (measured on the HWMCC'24 sample).
            let ctp = ctps < eff_max_ctps && i + 1 == self.top();
            let try_h3 =
                !self.has_inn && self.cfg.coupled_push && !coupled_tried && i >= 2 && c.len() <= 4;
            // Tracing (H3) and coupled lower-blocker promotion also ask for the predecessor.
            let want = ctp || try_h3 || self.trace.is_some();
            match self.relative_inductive(c, i + 1, want) {
                Ok(_) => return true,
                Err(None) => return false,
                Err(Some(p)) => {
                    if self.trace.is_some() {
                        // Is the state that breaks the push excluded by a
                        // lemma stuck below level i (H3)?
                        let low = (1..i)
                            .rev()
                            .find(|&j| self.frames[j].iter().any(|l| self.covers(l, &p)))
                            .unwrap_or(0);
                        let n = p.len();
                        self.tr(format_args!(
                            "{{\"e\":\"X\",\"from\":{i},\"low\":{low},\"n\":{n}}}"
                        ));
                    }
                    if try_h3 && !ctx.should_stop() {
                        coupled_tried = true;
                        if self.try_h3_coupled_promotion(c, &p, i, ctx) {
                            if self.level_of.get(c).is_some_and(|&l| l > i) {
                                return true;
                            }
                            continue;
                        }
                    }
                    if !ctp {
                        return false;
                    }
                    if ctx.should_stop() || self.intersects_init(&p) {
                        return false;
                    }
                    // Parent-lemma CTP fast path: if a lemma in frame `i - 1`
                    // already covers `p` and is inductive at `i`, promote it
                    // directly without paying full MIC generalization cost.
                    if self.cfg.parent_ctp && i >= 2 {
                        let par = self.frames[i - 1]
                            .iter()
                            .filter(|par| par.iter().all(|l| p.binary_search(l).is_ok()))
                            .min_by_key(|par| par.len())
                            .cloned();
                        if let Some(par_cube) = par {
                            if let Ok(core) = self.relative_inductive(&par_cube, i, false) {
                                ctps += 1;
                                self.stats_ctps += 1;
                                let mut lvl = i;
                                while lvl < self.top()
                                    && self.relative_inductive(&core, lvl + 1, false).is_ok()
                                {
                                    lvl += 1;
                                }
                                self.parent_derived.insert(core.clone());
                                self.trace_src = "ctp";
                                self.add_lemma(core, lvl);
                                self.trace_src = "po";
                                continue;
                            }
                        }
                    }
                    // Block the predecessor in frame i, if it is not
                    // reachable there; then the push may succeed.
                    match self.relative_inductive(&p, i, false) {
                        Ok(core) => {
                            ctps += 1;
                            self.stats_ctps += 1;
                            let g = self.generalize(core, i, 1, ctx);
                            // As high as it holds: left at level i it would
                            // keep frame i from emptying (convergence).
                            let mut lvl = i;
                            while lvl < self.top()
                                && self.relative_inductive(&g, lvl + 1, false).is_ok()
                            {
                                lvl += 1;
                            }
                            self.trace_src = "ctp";
                            self.add_lemma(g, lvl);
                            self.trace_src = "po";
                        }
                        Err(_) => return false,
                    }
                }
            }
        }
    }

    /// H2: run Houdini (within a tenth of remaining budget) over all current
    /// lemmas and move the mutually inductive subset to `self.inf` via
    /// [`Ic3::assume_invariant`], removing them from individual frames so they
    /// need no further pushing.
    pub(super) fn houdini_to_inf(&mut self, ctx: &RunContext) {
        let t0 = std::time::Instant::now();
        // The invariant so far is inductive on its own, so it survives and
        // helps the new lemmas through.
        let mut cands: Vec<Cube> = self.frames[1..]
            .iter()
            .flatten()
            .chain(&self.inf)
            .flat_map(|c| self.expand(c))
            .collect();
        if self.cfg.cti_mine && self.cti_samples.len() >= 4 {
            cands.extend(crate::mine::cti_candidates(self.g, &self.cti_samples, 256));
            cands.sort_unstable();
            cands.dedup();
        }
        let mut h = ctx.clone();
        let rest = ctx.deadline.saturating_duration_since(t0);
        h.deadline = t0 + rest / 10;
        let make = &self.make_sat;
        let Some(inv) = crate::invariant::houdini(self.g, cands, || make(), &h) else {
            return;
        };
        let keep: std::collections::HashSet<Cube> = inv.iter().cloned().collect();
        let mut moved = 0;
        for lvl in 1..self.frames.len() {
            let f = std::mem::take(&mut self.frames[lvl]);
            let s = std::mem::take(&mut self.frame_sigs[lvl]);
            let before = f.len();
            // A group goes when every member is in the invariant.
            let mut kept = Vec::with_capacity(before);
            let mut kept_sigs = Vec::with_capacity(before);
            for (c, sig) in f.into_iter().zip(s) {
                if !self.expand(&c).iter().all(|e| keep.contains(e)) {
                    kept.push(c);
                    kept_sigs.push(sig);
                }
            }
            moved += before - kept.len();
            self.frames[lvl] = kept;
            self.frame_sigs[lvl] = kept_sigs;
        }
        if self.trace.is_some() {
            let (n, q) = (inv.len(), self.stats_queries);
            self.tr(format_args!(
                "{{\"e\":\"H\",\"q\":{q},\"inv\":{n},\"moved\":{moved},\"ms\":{}}}",
                t0.elapsed().as_millis()
            ));
        }
        if std::env::var_os("INFORMAL_IC3_STATS").is_some() {
            eprintln!(
                "ic3 houdini at frame {}: {} lemmas inductive ({} moved), {:.2} s",
                self.top(),
                inv.len(),
                moved,
                t0.elapsed().as_secs_f64()
            );
        }
        let had: std::collections::HashSet<&Cube> = self.inf.iter().collect();
        let new: Vec<Cube> = inv.iter().filter(|c| !had.contains(c)).cloned().collect();
        if let Some(hub) = &self.hub {
            hub.publish_standing(&new);
        }
        for c in &new {
            self.level_of.insert(c.clone(), usize::MAX);
            if self.cfg.import != Import::Checked {
                // Other workers' frames must hold what ours rely on.
                self.publish(c, usize::MAX);
            }
        }
        self.assume_invariant(new);
    }

    /// Hypothesis H3: when pushing `c` out of frame `i` (`i >= 2`) fails on
    /// predecessor `p`, find a lemma `l_low` in `frames[i - 1]` covering `p`.
    /// First test whether `l_low` now promotes to `i`; otherwise run a bounded
    /// local-cone micro-Houdini (`<= 12` short clauses sharing variables with
    /// `{c, l_low}` plus `self.inf`) to move mutually inductive pairs straight
    /// to `self.inf`.
    fn try_h3_coupled_promotion(&mut self, c: &Cube, p: &Cube, i: usize, ctx: &RunContext) -> bool {
        let Some(l_low) = self.frames[i - 1]
            .iter()
            .filter(|l| {
                !l.iter().any(|&x| self.is_aux(x))
                    && l.iter().all(|lit| p.binary_search(lit).is_ok())
            })
            .min_by_key(|l| l.len())
            .cloned()
        else {
            return false;
        };

        // 1. Direct promotion of `l_low` from `i - 1` to `i` (and higher):
        if let Ok(core) = self.relative_inductive(&l_low, i, false) {
            let mut lvl = i;
            while lvl < self.top() && self.relative_inductive(&core, lvl + 1, false).is_ok() {
                lvl += 1;
            }
            self.stats_promoted += 1;
            self.add_lemma(core, lvl);
            return true;
        }

        // 2. Coupled local-cone micro-Houdini (`<= 12` clauses + `standing_inv`):
        if c.iter().any(|&x| self.is_aux(x)) {
            return false;
        }
        let mut cone_vars: std::collections::HashSet<u32> =
            c.iter().chain(&l_low).map(|&x| var(x)).collect();
        let mut local_cands: Vec<Cube> = vec![c.clone(), l_low];
        'gather: for lvl in (1..=i).rev() {
            for cand in &self.frames[lvl] {
                if cand.len() <= 3
                    && !cand.iter().any(|&x| self.is_aux(x))
                    && cand.iter().any(|&x| cone_vars.contains(&var(x)))
                    && !local_cands.contains(cand)
                {
                    for &x in cand {
                        cone_vars.insert(var(x));
                    }
                    local_cands.push(cand.clone());
                    if local_cands.len() >= 12 {
                        break 'gather;
                    }
                }
            }
        }
        let mut all_cands = local_cands;
        all_cands.extend(self.inf.iter().flat_map(|q| self.expand(q)));
        let mut sub_ctx = ctx.clone();
        let now = std::time::Instant::now();
        let budget = ctx
            .deadline
            .saturating_duration_since(now)
            .min(std::time::Duration::from_millis(25));
        sub_ctx.deadline = now + budget;
        let make = &self.make_sat;
        let Some(inv) = crate::invariant::houdini(self.g, all_cands, || make(), &sub_ctx) else {
            return false;
        };
        let had: std::collections::HashSet<&Cube> = self.inf.iter().collect();
        let new: Vec<Cube> = inv.into_iter().filter(|q| !had.contains(q)).collect();
        if new.is_empty() {
            return false;
        }
        if let Some(hub) = &self.hub {
            hub.publish_standing(&new);
        }
        for q in &new {
            self.level_of.insert(q.clone(), usize::MAX);
            if self.cfg.import != Import::Checked {
                self.publish(q, usize::MAX);
            }
        }
        self.assume_invariant(new);
        true
    }
}
