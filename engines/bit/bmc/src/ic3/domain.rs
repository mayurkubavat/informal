//! Query decision domains, init intersection checks, and relative-induction
//! queries for IC3 / PDR.

use super::{t, Cube, Ic3};
use crate::cnf::TLit;
use informal_aig::{is_neg, var, Lit};
use informal_sat::Answer;

/// Diagnostic counter: cumulative latch+input variables in computed SAT query
/// decision domains (populated when `INFORMAL_DIAG_DOM` is set).
pub static DIAG_LI: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Diagnostic counter: cumulative live variables in computed SAT query
/// decision domains (populated when `INFORMAL_DIAG_DOM` is set).
pub static DIAG_LIVE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Diagnostic counter: total SAT query decision domains computed (populated
/// when `INFORMAL_DIAG_DOM` is set).
pub static DIAG_N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl<'g> Ic3<'g> {
    /// Returns `true` if `cube` can be satisfied by at least one initial state.
    ///
    /// # Soundness invariant (IC3-INN with `Init::Free` latches)
    /// For pure latch cubes, latches are mutually independent in `Init` when
    /// `Init::Expr` is absent, so checking `init_of[var(l)]` component-wise is
    /// exact. In IC3-INN mode, however, a promoted internal AND node whose cone
    /// references `Init::Free` latches has `init_of[v] == None` yet correlates
    /// with those latches and sibling AND nodes. Whenever a cube contains such
    /// an AND literal, we confirm satisfiability against `F_0` via SAT so
    /// `block()` can never emit a spurious counterexample.
    pub(super) fn intersects_init(&mut self, cube: &[Lit]) -> bool {
        // Fast O(|cube|) rejection against known constant initial values.
        if !cube.iter().all(|&l| match self.init_of[var(l) as usize] {
            Some(v) => v != is_neg(l),
            None => true,
        }) {
            return false;
        }
        if self.has_inn
            && cube.iter().any(|&l| {
                let v = var(l) as usize;
                self.init_of[v].is_none()
                    && matches!(self.g.nodes.get(v), Some(informal_aig::Node::And(..)))
            })
        {
            let roots: Vec<TLit> = cube.iter().map(|&l| t(l)).collect();
            let dom = self.domain(&roots, 0);
            let mut assume = self.frame_assumptions(0);
            assume.extend(roots);
            if self.single {
                self.solvers[0].sat.set_active_groups_from(0);
            }
            let t0 = std::time::Instant::now();
            let ans = self.sol(0).sat.solve_domain(&assume, &dom);
            self.stats_queries += 1;
            self.stats_query_time += t0.elapsed();
            return !matches!(ans, Answer::Unsat);
        }
        true
    }

    /// Map each literal of `cube` to its next-state template literal.
    pub(super) fn primed(&self, cube: &[Lit]) -> Vec<TLit> {
        cube.iter()
            .map(|&l| {
                let n = self.next_of[&var(l)];
                if is_neg(l) {
                    -n
                } else {
                    n
                }
            })
            .collect()
    }

    /// Compute the GIP-SAT decision domain for a query rooted at `roots` on
    /// frame `level`: the combinational cone of `roots` and all constraints,
    /// closed under derived predicates and (when enabled) touching lemmas.
    ///
    /// # Epoch & completeness invariants
    /// - `self.epoch` stamps visited template variables in `self.mark` in O(1);
    ///   when `self.epoch` reaches `u32::MAX`, `self.mark` is cleared and
    ///   `self.epoch` resets to `1` so stale marks can never alias.
    /// - Variables outside the returned domain remain free and can be completed
    ///   by gate evaluation and an initial-state latch assignment (which every
    ///   lemma at `level >= 1` satisfies).
    pub(super) fn domain(&mut self, roots: &[TLit], level: usize) -> Vec<TLit> {
        if self.epoch == u32::MAX {
            self.mark.fill(0);
            self.epoch = 1;
        } else {
            self.epoch += 1;
        }
        let ep = self.epoch;
        let mut out = Vec::new();
        self.dom_stack.clear();
        self.dom_gates.clear();
        self.dom_stack
            .extend(roots.iter().map(|r| r.unsigned_abs()));
        self.dom_stack
            .extend(self.g.constraints.iter().map(|&c| var(c) + 1));
        if self.g.bads.len() > 1 && roots.contains(&self.bad) {
            self.dom_stack
                .extend(self.g.bads.iter().map(|&b| var(b) + 1));
        }
        let n = self.g.nodes.len();
        let nodes = &self.g.nodes;
        let live = &self.t.live;
        let aux_of = &self.aux_of;
        let aux = &self.aux;
        let aux_cap = self.aux_cap;
        let next_of = &self.next_of;
        let grow = |stack: &mut Vec<u32>,
                    mark: &mut Vec<u32>,
                    out: &mut Vec<TLit>,
                    gates: &mut Vec<TLit>| {
            while let Some(tv) = stack.pop() {
                let tv = tv as usize;
                if tv >= mark.len() || mark[tv] == ep {
                    continue;
                }
                mark[tv] = ep;
                if live.get(tv).copied().unwrap_or(true) {
                    if tv >= 1
                        && tv - 1 < n
                        && matches!(
                            nodes[tv - 1],
                            informal_aig::Node::Latch | informal_aig::Node::Input
                        )
                    {
                        out.push(tv as TLit);
                    } else {
                        gates.push(tv as TLit);
                    }
                }
                if tv >= 1 && tv - 1 < n {
                    if let informal_aig::Node::And(a, b) = nodes[tv - 1] {
                        stack.push(var(a) + 1);
                        stack.push(var(b) + 1);
                    }
                    if let Some(ks) = aux_of.get(tv - 1) {
                        stack.extend(ks.iter().map(|&k| n as u32 + 1 + k));
                    }
                } else if tv > n && tv - n - 1 < aux.len() {
                    // A derived predicate: its members.
                    stack.extend(aux[tv - n - 1].iter().map(|&m| var(m) + 1));
                } else if tv > n + aux_cap && tv - n - 1 - aux_cap < aux.len() {
                    // Its next-state copy: the members' next-state functions.
                    let k = tv - n - 1 - aux_cap;
                    stack.extend(aux[k].iter().map(|&m| next_of[&var(m)].unsigned_abs()));
                }
            }
        };
        grow(
            &mut self.dom_stack,
            &mut self.mark,
            &mut out,
            &mut self.dom_gates,
        );
        // In IC3-INN, an active lemma may reference cross-cone pure-state
        // internal AND nodes whose underlying latches are in `dom` even though
        // the AND nodes themselves are not syntactically inside `roots`. Bring
        // active INN lemma literals (and their defining gates) into `dom` so
        // `solve_domain` enforces every active INN lemma.
        if level >= 1 && self.has_inn {
            let mut added = false;
            for lemma in self.inf.iter().chain(self.frames[level..].iter().flatten()) {
                if lemma.iter().any(|&l| {
                    matches!(
                        nodes.get(var(l) as usize),
                        Some(informal_aig::Node::And(..))
                    )
                }) {
                    for &l in lemma {
                        let tv = var(l) + 1;
                        if self.mark[tv as usize] != ep {
                            self.dom_stack.push(tv);
                            added = true;
                        }
                    }
                }
            }
            if added {
                grow(
                    &mut self.dom_stack,
                    &mut self.mark,
                    &mut out,
                    &mut self.dom_gates,
                );
            }
        }
        // Closing over lemmas keeps predecessors inside F_i; without it a
        // predecessor may break a lemma outside the cone. Both are sound:
        // UNSAT on part of the clauses is UNSAT, the cone holds the whole
        // transition into the cube, and init units always propagate.
        if level >= 1 && self.cfg.lemma_domain {
            loop {
                let mut added = false;
                for lemma in self.frames[level..].iter().flatten() {
                    let touches = lemma.iter().any(|&l| self.mark[var(l) as usize + 1] == ep);
                    if touches {
                        for &l in lemma {
                            let tv = var(l) + 1;
                            if self.mark[tv as usize] != ep {
                                self.dom_stack.push(tv);
                                added = true;
                            }
                        }
                    }
                }
                if !added {
                    break;
                }
                grow(
                    &mut self.dom_stack,
                    &mut self.mark,
                    &mut out,
                    &mut self.dom_gates,
                );
            }
        }
        // Latches and inputs first (already in `out`), then live gates: Mini
        // decides in this order, and once latches/inputs are set gates mostly
        // follow by propagation — O(D) partition instead of O(D log D) sort.
        let li_count = out.len();
        out.extend_from_slice(&self.dom_gates);
        if std::env::var_os("INFORMAL_DIAG_DOM").is_some() {
            DIAG_LI.fetch_add(li_count as u64, std::sync::atomic::Ordering::Relaxed);
            DIAG_LIVE.fetch_add(out.len() as u64, std::sync::atomic::Ordering::Relaxed);
            DIAG_N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        out
    }

    /// Check whether `cube` is blocked at level `i` relative to `F_{i-1}`, i.e.
    /// whether `F_{i-1} & !cube & T & cube'` is UNSAT.
    ///
    /// Returns `Ok(core)` with a core-reduced cube still disjoint from `Init`,
    /// or `Err(Some(pred))` with a lifted predecessor when `want_pred` is set
    /// and the query is SAT, or `Err(None)` otherwise.
    pub(super) fn relative_inductive(
        &mut self,
        cube: &[Lit],
        i: usize,
        want_pred: bool,
    ) -> Result<Cube, Option<Cube>> {
        let primed = self.primed(cube);
        let roots: Vec<TLit> = primed
            .iter()
            .copied()
            .chain(cube.iter().map(|&l| t(l)))
            .collect();
        let dom = self.domain(&roots, i - 1);
        let mut assume = self.frame_assumptions(i - 1);
        let k = if self.single { 0 } else { i - 1 };
        let s = &mut self.solvers[k];
        if self.single {
            // F_0 is init alone (group 0); F_j is the lemmas from j up.
            s.sat
                .set_active_groups_from(if i == 1 { 0 } else { (i - 1) as u32 });
        }
        let clause: Vec<i32> = cube.iter().map(|&l| -t(l)).collect();
        let act = s.temp_clause(&clause);
        assume.push(act);
        assume.extend(&primed);
        let t0 = std::time::Instant::now();
        let r = s.sat.solve_domain(&assume, &dom);
        self.stats_queries += 1;
        self.stats_query_time += t0.elapsed();
        let out = match r {
            Answer::Unsat => Ok(cube
                .iter()
                .zip(&primed)
                .filter(|(_, &p)| s.sat.failed(p))
                .map(|(&l, _)| l)
                .collect::<Cube>()),
            Answer::Sat if want_pred => Err(Some(self.model(i - 1))),
            _ => Err(None),
        };
        self.sol(i - 1).retire(act);
        match out {
            Ok(core) => Ok(self.keep_out_of_init(core, cube)),
            Err(Some((latches, inputs))) => Err(Some(self.lift(latches, &inputs, &primed))),
            Err(None) => Err(None),
        }
    }

    /// Restore literal(s) from `orig` if `core` intersects initial states.
    pub(super) fn keep_out_of_init(&mut self, mut core: Cube, orig: &[Lit]) -> Cube {
        if core.is_empty() || self.intersects_init(&core) {
            // Fast path: a single literal of `orig` directly contradicts a
            // constant initial value.
            if let Some(&l) = orig
                .iter()
                .find(|&&l| matches!(self.init_of[var(l) as usize], Some(v) if v == is_neg(l)))
            {
                core.push(l);
                core.sort_unstable();
                core.dedup();
                return core;
            }
            // General fallback (e.g., correlated IC3-INN internal nodes over
            // `Init::Free` latches): add back literals of `orig` until `core`
            // is disjoint from `F_0`.
            for &l in orig {
                if core.binary_search(&l).is_err() {
                    core.push(l);
                    core.sort_unstable();
                    if !self.intersects_init(&core) {
                        return core;
                    }
                }
            }
        }
        core
    }
}
