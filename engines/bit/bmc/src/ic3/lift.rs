//! Model extraction, ternary/controlling justification, and SAT-core
//! predecessor lifting for IC3 / PDR.

use super::{t, Cube, Ic3};
use crate::cnf::TLit;
use informal_aig::{is_neg, neg, var, Lit};
use informal_sat::Answer;

impl<'g> Ic3<'g> {
    /// Extract the state (latch + optional IC3-INN internal signal) cube and
    /// primary input assignment from solver `i`'s current SAT model.
    ///
    /// Must be called before adding any clauses to solver `i`, which invalidates
    /// the current model.
    pub(super) fn model(&self, i: usize) -> (Cube, Vec<TLit>) {
        let g = self.g;
        let s = &self.solvers[if self.single { 0 } else { i }].sat;
        let latches = self
            .state_lits
            .iter()
            .map(|&l| if s.value(t(l)) { l } else { neg(l) })
            .collect();
        let inputs = g
            .inputs
            .iter()
            .map(|&x| if s.value(t(x)) { t(x) } else { -t(x) })
            .collect();
        (latches, inputs)
    }

    /// Back-propagate controlling values through the simulated AIG to find
    /// template variables sufficient to justify `target` and all invariants /
    /// constraints under `(latches, inputs)`.
    ///
    /// # Justification invariant
    /// Every true AND gate marks both fanins; every false AND gate marks one
    /// controlling (false) fanin (preferring one already marked). Therefore any
    /// assignment agreeing on all marked latches and inputs evaluates every
    /// root in `target` and `g.constraints` to the same truth value.
    fn justify(&self, latches: &[Lit], inputs: &[TLit], target: &[TLit]) -> (Vec<bool>, Vec<bool>) {
        let g = self.g;
        let n = g.nodes.len();
        let mut val = vec![false; n];
        for &l in latches {
            val[var(l) as usize] = !is_neg(l);
        }
        for &x in inputs {
            val[x.unsigned_abs() as usize - 1] = x > 0;
        }
        let lv = |val: &[bool], l: Lit| val[var(l) as usize] ^ is_neg(l);
        for v in 0..n {
            if let informal_aig::Node::And(a, b) = g.nodes[v] {
                val[v] = lv(&val, a) && lv(&val, b);
            }
        }
        let mut need = vec![false; self.nvars + 2];
        // Roots: the target (or the bads that hold, for the extra bad
        // variable) and every constraint.
        let mut roots: Vec<u32> = Vec::new();
        for &x in target {
            let v = x.unsigned_abs() as usize;
            if v - 1 < n {
                roots.push(v as u32 - 1);
            } else if v > n + self.aux_cap && v - n - 1 - self.aux_cap < self.aux.len() {
                // The next-state copy of a derived predicate (an OR): one
                // member that holds justifies it true, all of them false.
                let nexts: Vec<Lit> = self.aux[v - n - 1 - self.aux_cap]
                    .iter()
                    .map(|&m| {
                        let nx = self.next_of[&var(m)];
                        let l = 2 * (nx.unsigned_abs() - 1) + u32::from(nx < 0);
                        if is_neg(m) {
                            neg(l)
                        } else {
                            l
                        }
                    })
                    .collect();
                if x > 0 {
                    let pick = nexts.iter().find(|&&l| lv(&val, l)).or(nexts.first());
                    roots.extend(pick.map(|&l| var(l)));
                } else {
                    roots.extend(nexts.iter().map(|&l| var(l)));
                }
            } else {
                roots.extend(g.bads.iter().filter(|&&b| lv(&val, b)).map(|&b| var(b)));
            }
        }
        roots.extend(g.constraints.iter().map(|&c| var(c)));
        let mut mark = vec![false; n];
        for r in roots {
            mark[r as usize] = true;
        }
        for v in (0..n).rev() {
            if !mark[v] {
                continue;
            }
            need[v + 1] = true;
            if let informal_aig::Node::And(a, b) = g.nodes[v] {
                let (va, vb) = (var(a) as usize, var(b) as usize);
                if val[v] {
                    mark[va] = true;
                    mark[vb] = true;
                } else {
                    let fa = !lv(&val, a);
                    let fb = !lv(&val, b);
                    // One controlling (false) input is enough.
                    let pick = match (fa, fb) {
                        (true, true) if mark[vb] && !mark[va] => vb,
                        (true, _) => va,
                        _ => vb,
                    };
                    mark[pick] = true;
                }
            }
        }
        (need, val)
    }

    /// Shrink predecessor state `latches` to a minimal cube that, under
    /// `inputs`, forces every literal in `target` and all design constraints.
    ///
    /// # Lifting invariant
    /// The lifting solver contains `T` without constraint units. Assuming
    /// `inputs & latches & (!target | !constraints)` must be UNSAT; the failed
    /// latch assumptions form a cube `c` such that `c & inputs => target & C`.
    /// On solver interruption or fallback, returns the full state `all`.
    pub(super) fn lift(&mut self, mut latches: Cube, inputs: &[TLit], target: &[TLit]) -> Cube {
        let g = self.g;
        // Justification first: only latches and inputs that some path of
        // controlling values needs go to the SAT core below.
        let (need, val) = self.justify(&latches, inputs, target);
        let in_cone = |x: TLit| need[x.unsigned_abs() as usize];
        let mut roots: Vec<TLit> = target.to_vec();
        let (all, latches) = if self.has_inn {
            // Sync every promoted internal signal with the simulated AIG value
            // `val[v]` (signals outside the previous query's decision domain
            // are left unassigned in `model()`).
            for l in &mut latches {
                let v = var(*l) as usize;
                if matches!(g.nodes[v], informal_aig::Node::And(..)) {
                    *l = if val[v] {
                        2 * v as Lit
                    } else {
                        neg(2 * v as Lit)
                    };
                }
            }
            let all = latches.clone();
            // Cross-cone pure-state internal signal recall: keep any promoted
            // pure-state AND node whose latch support is entirely in `need`,
            // even when it is not syntactically inside `next(target)` (e.g.,
            // from `bad` or a sibling cone), capped at 256 highest-var signals.
            const MAX_CROSS_CONE_INN: usize = 256;
            let n = g.nodes.len();
            let mut in_support = vec![false; n];
            for (v, node) in g.nodes.iter().enumerate() {
                in_support[v] = match *node {
                    informal_aig::Node::Const => true,
                    informal_aig::Node::Latch => need[v + 1],
                    informal_aig::Node::Input => false,
                    informal_aig::Node::And(a, b) => {
                        in_support[var(a) as usize] && in_support[var(b) as usize]
                    }
                };
            }
            let mut kept = Vec::new();
            let mut extra = Vec::new();
            for l in latches {
                let v = var(l) as usize;
                if need[v + 1] {
                    kept.push(l);
                } else if matches!(g.nodes[v], informal_aig::Node::And(..)) && in_support[v] {
                    extra.push(l);
                }
            }
            if extra.len() > MAX_CROSS_CONE_INN {
                let drop = extra.len() - MAX_CROSS_CONE_INN;
                extra.drain(..drop);
            }
            roots.extend(extra.iter().map(|&l| t(l)));
            kept.extend(extra);
            // Highest topological level (largest AIG node var) first so Mini
            // decides compact internal signals before raw latches, yielding
            // internal-signal UNSAT cores (Yu et al., FMCAD'24).
            kept.sort_unstable_by_key(|a| std::cmp::Reverse(var(*a)));
            (all, kept)
        } else {
            let all = latches.clone();
            let kept: Cube = latches.into_iter().filter(|&l| in_cone(t(l))).collect();
            (all, kept)
        };
        let dom = self.domain(&roots, 0);
        let mut clause: Vec<i32> = target.iter().map(|&x| -x).collect();
        clause.extend(g.constraints.iter().map(|&c| -t(c)));
        let act = self.lift.temp_clause(&clause);
        let mut assume = vec![act];
        assume.extend(inputs.iter().copied().filter(|&x| in_cone(x)));
        assume.extend(latches.iter().map(|&l| t(l)));
        let t0 = std::time::Instant::now();
        let r = self.lift.sat.solve_domain(&assume, &dom);
        self.stats_lift_time += t0.elapsed();
        let cube = if r == Answer::Unsat {
            let mut out: Cube = latches
                .iter()
                .copied()
                .filter(|&l| self.lift.sat.failed(t(l)))
                .collect();
            if self.has_inn {
                out.sort_unstable();
            }
            out
        } else {
            // Justification missed something (or the solver stopped):
            // keep the full state, which always reaches the target.
            self.stats_lift_fallbacks += 1;
            all
        };
        self.lift.retire(act);
        cube
    }
}
