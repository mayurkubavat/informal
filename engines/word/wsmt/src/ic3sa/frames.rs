//! Word-level IC3/PDR frame manager, CTI extraction, UNSAT-core + MIC
//! generalization, and clause propagation over Bitwuzla.
//!
//! # Solver Architecture & Delta-Frame Invariant
//! [`Ic3Solver`] keeps three persistent Bitwuzla instances:
//! 1. `sol_init`: encodes `Init(s) & C(s, i)` for depth-0 safety and init-disjointness
//!    queries with UNSAT-assumption extraction.
//! 2. `sol_state`: encodes 1-frame `C(s, i)` plus delta-encoded frame clauses gated
//!    by activation literals `state_acts[k]`, queried for `F_k & C & Bad_P`.
//! 3. `sol_trans`: encodes 2-frame `C(s, i) & T(s, i, s') & (p' == p) & C(s', i')`
//!    plus `trans_act_init => Init(s)` and delta-encoded frame activations `trans_acts[k]`,
//!    used for relative-induction queries `F_{level-1} & !cube(s) & T & cube(s')`.
//!
//! Delta-encoded frames store each blocked cube `c` ONLY at its highest proved frame
//! index `i >= 1`; frame `F_k` is therefore the conjunction of `frames[k..]` activated
//! by assuming `acts[k..]`. Fixpoint holds as soon as `frames[i]` empties after
//! propagation, yielding `frames[(i + 1)..]` as an inductive invariant.
//!
//! Non-timeout Bitwuzla errors propagate as `Err(...)` instead of being swallowed as
//! `Stopped`.

#[cfg(informal_bitwuzla)]
use crate::ffi::{build_sorts, Bz, T};
#[cfg(informal_bitwuzla)]
use crate::ic3sa::certify::{certify_cex, CexCheck};
#[cfg(informal_bitwuzla)]
use crate::ic3sa::frame_env::FrameEnv;
#[cfg(informal_bitwuzla)]
use crate::ic3sa::wts::{Atom, Cube, Lit, Wts};
#[cfg(informal_bitwuzla)]
use anyhow::anyhow;
#[cfg(informal_bitwuzla)]
use informal_engine::{Progress, RunContext};
#[cfg(informal_bitwuzla)]
use informal_ir::Model;
#[cfg(informal_bitwuzla)]
use std::cmp::Reverse;
#[cfg(informal_bitwuzla)]
use std::collections::{BinaryHeap, HashSet};
#[cfg(informal_bitwuzla)]
use std::sync::atomic::AtomicBool;
#[cfg(informal_bitwuzla)]
use std::time::Instant;

#[cfg(informal_bitwuzla)]
pub(crate) enum Ic3Outcome {
    Safe { invariant: Vec<Cube> },
    Unsafe { depth: u32, witness: Option<String> },
    Spurious,
    Stopped,
}

/// Result of an SMT query distinguishing timeout/cancellation (`Stopped`) from
/// real Bitwuzla/encoding failures (propagated via `anyhow::Result::Err`).
#[cfg(informal_bitwuzla)]
enum SolveStep<V> {
    Ready(V),
    Stopped,
}

#[cfg(informal_bitwuzla)]
#[derive(Clone, Eq, PartialEq)]
struct Obligation {
    level: usize,
    depth: usize,
    seq: usize,
    cube: Cube,
}

#[cfg(informal_bitwuzla)]
impl Ord for Obligation {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Min-heap via Reverse in caller; sort by (level, depth, seq).
        (self.level, self.depth, self.seq).cmp(&(other.level, other.depth, other.seq))
    }
}

#[cfg(informal_bitwuzla)]
impl PartialOrd for Obligation {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(informal_bitwuzla)]
pub(crate) struct Ic3Solver<'a> {
    m: &'a Model,
    wts: &'a Wts,
    ctx: &'a RunContext,
    cancel: &'a AtomicBool,
    name: &'a str,

    sol_init: Bz,
    env_init: FrameEnv,

    sol_state: Bz,
    env_state: FrameEnv,
    state_acts: Vec<T>,

    sol_trans: Bz,
    env_curr: FrameEnv,
    env_next: FrameEnv,
    trans_acts: Vec<T>,
    trans_act_init: T,

    /// Delta-encoded frames: `frames[i]` stores blocked cubes whose highest
    /// proven frame is `i` (`i >= 1`). `frames[0]` is unused (Init is `trans_act_init`).
    frames: Vec<Vec<Cube>>,
    seq: usize,
}

#[cfg(informal_bitwuzla)]
impl<'a> Ic3Solver<'a> {
    pub(crate) fn new(
        m: &'a Model,
        wts: &'a Wts,
        ctx: &'a RunContext,
        left_ms: i64,
        cancel: &'a AtomicBool,
        name: &'a str,
    ) -> anyhow::Result<Self> {
        // 1. Init solver: asserts Init(s) & C(s, i).
        let sol_init = Bz::new_ic3(left_ms, cancel)?;
        let sorts_i = build_sorts(m, &sol_init)?;
        let env_init = FrameEnv::encode(m, wts, &sol_init, &sorts_i, None, None, "i0")?;
        env_init.assert_init(m, wts, &sol_init)?;
        env_init.assert_constraints(m, &sol_init)?;

        // 2. 1-frame state solver: asserts C(s, i) + frame clauses for F_k & Bad_P checks.
        let sol_state = Bz::new_ic3(left_ms, cancel)?;
        let sorts_s = build_sorts(m, &sol_state)?;
        let env_state = FrameEnv::encode(m, wts, &sol_state, &sorts_s, None, None, "s0")?;
        env_state.assert_constraints(m, &sol_state)?;

        // 3. 2-frame transition solver: asserts C(s, i), T(s, i, s'), p' == p, C(s', i').
        let sol_trans = Bz::new_ic3(left_ms, cancel)?;
        let sorts_t = build_sorts(m, &sol_trans)?;
        let env_curr = FrameEnv::encode(m, wts, &sol_trans, &sorts_t, None, None, "t0")?;
        env_curr.assert_constraints(m, &sol_trans)?;
        let next_map = env_curr.next_state_terms(m, wts, &sol_trans, "t1")?;
        let env_next = FrameEnv::encode(
            m,
            wts,
            &sol_trans,
            &sorts_t,
            Some(&next_map),
            Some(&env_curr.prophecies),
            "t1",
        )?;
        env_next.assert_constraints(m, &sol_trans)?;
        let bv1_t = sol_trans.bv_sort(1)?;
        let trans_act_init = sol_trans.konst(bv1_t, "_act_init")?;

        // Guard Init(s) on `trans_act_init`: act_init => Init(s).
        for (&s, &v) in &wts.init {
            let st = env_curr.node(s)?;
            let v_node = v.unsigned_abs() as u32;
            let mut val = env_curr.node(v_node)?;
            if v < 0 {
                val = sol_trans.op("not", &[val], 0, 0)?;
            }
            let ss = m
                .line(s)
                .and_then(|l| l.sort)
                .ok_or_else(|| anyhow!("init state n{s} missing sort"))?;
            if matches!(m.sort(ss), Some(informal_ir::Sort::Array { .. }))
                && m.line(v_node)
                    .and_then(|l| l.sort)
                    .is_some_and(|vs| m.width(vs).is_some())
            {
                let arr_s = *env_curr
                    .sorts
                    .get(&ss)
                    .ok_or_else(|| anyhow!("init state n{s}: unknown sort {ss}"))?;
                val = sol_trans.const_array(arr_s, val)?;
            }
            let eq = sol_trans.op("eq", &[st, val], 0, 0)?;
            let imp = sol_trans.op("implies", &[trans_act_init, eq], 0, 0)?;
            sol_trans.assert(imp)?;
        }

        let mut solver = Ic3Solver {
            m,
            wts,
            ctx,
            cancel,
            name,
            sol_init,
            env_init,
            sol_state,
            env_state,
            state_acts: Vec::new(),
            sol_trans,
            env_curr,
            env_next,
            trans_acts: Vec::new(),
            trans_act_init,
            frames: Vec::new(),
            seq: 0,
        };
        // Frame 0 placeholder + Frame 1 initial frontier.
        solver.push_frame()?;
        solver.push_frame()?;
        Ok(solver)
    }

    fn left_ms(&self) -> i64 {
        self.ctx
            .deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .max(1) as i64
    }

    fn push_frame(&mut self) -> anyhow::Result<()> {
        let idx = self.frames.len();
        self.frames.push(Vec::new());
        let bv1_s = self.sol_state.bv_sort(1)?;
        let a_s = self.sol_state.konst(bv1_s, &format!("_fs_{idx}"))?;
        self.state_acts.push(a_s);
        let bv1_t = self.sol_trans.bv_sort(1)?;
        let a_t = self.sol_trans.konst(bv1_t, &format!("_ft_{idx}"))?;
        self.trans_acts.push(a_t);
        Ok(())
    }

    /// Run word-level IC3 until fixpoint (`Safe`), certified CEX (`Unsafe`),
    /// spurious abstraction failure (`Spurious`), or cancellation/timeout (`Stopped`).
    pub(crate) fn run(&mut self) -> anyhow::Result<Ic3Outcome> {
        // Depth 0 check: Init(s) & C(s, i) & Bad_P(s, p, i).
        match self.sol_init.solve(&[self.env_init.bad_p])? {
            10 => {
                return match certify_cex(self.m, 0, self.left_ms(), self.cancel)? {
                    CexCheck::Confirmed(witness) => Ok(Ic3Outcome::Unsafe { depth: 0, witness }),
                    CexCheck::Spurious => Ok(Ic3Outcome::Spurious),
                    CexCheck::Stopped => Ok(Ic3Outcome::Stopped),
                };
            }
            20 => {
                if self.wts.bv_states.is_empty() && self.wts.arr_states.is_empty() {
                    return Ok(Ic3Outcome::Safe {
                        invariant: Vec::new(),
                    });
                }
            }
            _ => return Ok(Ic3Outcome::Stopped),
        }

        let mut k = 1usize;
        loop {
            if self.ctx.should_stop() {
                return Ok(Ic3Outcome::Stopped);
            }
            self.ctx.report(Progress {
                engine: self.name.into(),
                bound: Some(k as u32),
                note: format!("ic3sa frame {k}"),
                output: None,
            });

            // Block all CTIs at frame k (`F_k & C & Bad_P`).
            loop {
                if self.ctx.should_stop() {
                    return Ok(Ic3Outcome::Stopped);
                }
                let mut assumes = Vec::with_capacity(self.state_acts.len() + 1);
                for &a in &self.state_acts[k..] {
                    assumes.push(a);
                }
                assumes.push(self.env_state.bad_p);

                match self.sol_state.solve(&assumes)? {
                    20 => break,
                    10 => {
                        let cti =
                            extract_cube(self.m, self.wts, &self.sol_state, &mut self.env_state)?;
                        if cti.is_empty() {
                            return Ok(Ic3Outcome::Spurious);
                        }
                        match self.is_init_blocked(&cti)? {
                            SolveStep::Stopped => return Ok(Ic3Outcome::Stopped),
                            SolveStep::Ready(false) => {
                                // Extracted cube intersects Init despite Init & Bad_P UNSAT:
                                // abstraction is too coarse (missing array prophecy).
                                return Ok(Ic3Outcome::Spurious);
                            }
                            SolveStep::Ready(true) => {}
                        }
                        match self.block_cube(cti, k)? {
                            BlockResult::Blocked => {}
                            BlockResult::Unsafe { depth, witness } => {
                                return Ok(Ic3Outcome::Unsafe { depth, witness });
                            }
                            BlockResult::Spurious => return Ok(Ic3Outcome::Spurious),
                            BlockResult::Stopped => return Ok(Ic3Outcome::Stopped),
                        }
                    }
                    _ => return Ok(Ic3Outcome::Stopped),
                }
            }

            // Open next frontier frame `k + 1` and propagate clauses.
            self.push_frame()?;
            match self.propagate(k)? {
                SolveStep::Stopped => return Ok(Ic3Outcome::Stopped),
                SolveStep::Ready(Some(inv)) => return Ok(Ic3Outcome::Safe { invariant: inv }),
                SolveStep::Ready(None) => {}
            }
            k += 1;
        }
    }

    fn is_init_blocked(&mut self, cube: &[Lit]) -> anyhow::Result<SolveStep<bool>> {
        let mut lits = Vec::with_capacity(cube.len());
        for l in cube {
            lits.push(self.env_init.encode_lit(self.m, &self.sol_init, l)?);
        }
        match self.sol_init.solve(&lits)? {
            20 => Ok(SolveStep::Ready(true)),
            10 => Ok(SolveStep::Ready(false)),
            _ => Ok(SolveStep::Stopped),
        }
    }

    /// Check `F_{level-1} & !cube(s) & T & cube(s')`.
    /// Returns `Ready(Some(core_indices))` when UNSAT (with indices of `cube`
    /// literals present in Bitwuzla's UNSAT assumptions), `Ready(None)` when SAT,
    /// or `Stopped` on timeout/cancellation.
    fn rel_inductive_query(
        &mut self,
        level: usize,
        cube: &[Lit],
    ) -> anyhow::Result<SolveStep<Option<Vec<usize>>>> {
        let mut assumes = Vec::with_capacity(self.trans_acts.len() + cube.len() + 2);
        if level <= 1 {
            assumes.push(self.trans_act_init);
        } else {
            for &a in &self.trans_acts[(level - 1)..] {
                assumes.push(a);
            }
        }

        // Self-strengthening `!cube(s)`.
        let not_cube = self.env_curr.encode_clause(self.m, &self.sol_trans, cube)?;
        assumes.push(not_cube);

        let mut next_lits = Vec::with_capacity(cube.len());
        for l in cube {
            let t = self.env_next.encode_lit(self.m, &self.sol_trans, l)?;
            next_lits.push(t);
            assumes.push(t);
        }

        match self.sol_trans.solve(&assumes)? {
            20 => {
                let mut core = Vec::new();
                for (i, &t) in next_lits.iter().enumerate() {
                    if self.sol_trans.is_unsat_assumption(t)? {
                        core.push(i);
                    }
                }
                Ok(SolveStep::Ready(Some(core)))
            }
            10 => Ok(SolveStep::Ready(None)),
            _ => Ok(SolveStep::Stopped),
        }
    }

    /// Generalize `cube` relative to `level` using Bitwuzla UNSAT-core shrinking
    /// followed by reverse-order MIC (dropping concrete `StateEqConst` /
    /// `ArrayReadEqConst` literals first so general syntax predicates survive).
    fn generalize(
        &mut self,
        level: usize,
        cube: Cube,
        initial_core: Vec<usize>,
    ) -> anyhow::Result<SolveStep<Cube>> {
        let mut cur = cube;

        // 1. Try UNSAT-core reduction first (keeping Init disjointness).
        if !initial_core.is_empty() && initial_core.len() < cur.len() {
            let mut sub: Cube = initial_core.iter().map(|&i| cur[i].clone()).collect();
            let init_ok = match self.is_init_blocked(&sub)? {
                SolveStep::Ready(b) => b,
                SolveStep::Stopped => return Ok(SolveStep::Stopped),
            };
            if init_ok {
                match self.rel_inductive_query(level, &sub)? {
                    SolveStep::Ready(Some(_)) => cur = sub,
                    SolveStep::Ready(None) => {}
                    SolveStep::Stopped => return Ok(SolveStep::Stopped),
                }
            } else {
                // Restore minimal Init-blocking literals from `cur` via sol_init's unsat core.
                let mut init_lits = Vec::with_capacity(cur.len());
                for l in &cur {
                    init_lits.push(self.env_init.encode_lit(self.m, &self.sol_init, l)?);
                }
                match self.sol_init.solve(&init_lits)? {
                    20 => {
                        let mut keep: HashSet<usize> = initial_core.into_iter().collect();
                        for (i, &t) in init_lits.iter().enumerate() {
                            if self.sol_init.is_unsat_assumption(t)? {
                                keep.insert(i);
                            }
                        }
                        if keep.len() < cur.len() {
                            sub = cur
                                .iter()
                                .enumerate()
                                .filter(|(i, _)| keep.contains(i))
                                .map(|(_, l)| l.clone())
                                .collect();
                            if !sub.is_empty() {
                                let sub_init = match self.is_init_blocked(&sub)? {
                                    SolveStep::Ready(b) => b,
                                    SolveStep::Stopped => return Ok(SolveStep::Stopped),
                                };
                                if sub_init {
                                    match self.rel_inductive_query(level, &sub)? {
                                        SolveStep::Ready(Some(_)) => cur = sub,
                                        SolveStep::Ready(None) => {}
                                        SolveStep::Stopped => return Ok(SolveStep::Stopped),
                                    }
                                }
                            }
                        }
                    }
                    10 => {}
                    _ => return Ok(SolveStep::Stopped),
                }
            }
        }

        // 2. Reverse-order MIC: drop concrete value literals first, then syntax literals.
        let mut idx = cur.len();
        while idx > 0 && cur.len() > 1 {
            if self.ctx.should_stop() {
                return Ok(SolveStep::Stopped);
            }
            idx -= 1;
            let mut cand = cur.clone();
            cand.remove(idx);
            let init_ok = match self.is_init_blocked(&cand)? {
                SolveStep::Ready(b) => b,
                SolveStep::Stopped => return Ok(SolveStep::Stopped),
            };
            if init_ok {
                match self.rel_inductive_query(level, &cand)? {
                    SolveStep::Stopped => return Ok(SolveStep::Stopped),
                    SolveStep::Ready(None) => {}
                    SolveStep::Ready(Some(core)) => {
                        cur = cand;
                        // Opportunistic core shrink inside MIC.
                        if !core.is_empty() && core.len() < cur.len() {
                            let shrunk: Cube = core.iter().map(|&i| cur[i].clone()).collect();
                            let shrunk_init = match self.is_init_blocked(&shrunk)? {
                                SolveStep::Ready(b) => b,
                                SolveStep::Stopped => return Ok(SolveStep::Stopped),
                            };
                            if shrunk_init {
                                match self.rel_inductive_query(level, &shrunk)? {
                                    SolveStep::Ready(Some(_)) => {
                                        cur = shrunk;
                                        idx = idx.min(cur.len());
                                    }
                                    SolveStep::Ready(None) => {}
                                    SolveStep::Stopped => return Ok(SolveStep::Stopped),
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(SolveStep::Ready(cur))
    }

    fn add_blocked_cube(&mut self, level: usize, cube: Cube) -> anyhow::Result<()> {
        // Subsumption check: if an existing clause at >= level already subsumes `cube`, skip.
        for f in &self.frames[level..] {
            if f.iter().any(|c| is_subset(c, &cube)) {
                return Ok(());
            }
        }
        // Drop clauses in frames <= level that `cube` subsumes.
        for f in &mut self.frames[1..=level] {
            f.retain(|c| !is_subset(&cube, c));
        }

        // Assert `act_level => !cube(s)` in both `sol_state` and `sol_trans`.
        let cl_s = self
            .env_state
            .encode_clause(self.m, &self.sol_state, &cube)?;
        let imp_s = self
            .sol_state
            .op("implies", &[self.state_acts[level], cl_s], 0, 0)?;
        self.sol_state.assert(imp_s)?;

        let cl_t = self
            .env_curr
            .encode_clause(self.m, &self.sol_trans, &cube)?;
        let imp_t = self
            .sol_trans
            .op("implies", &[self.trans_acts[level], cl_t], 0, 0)?;
        self.sol_trans.assert(imp_t)?;

        self.frames[level].push(cube);
        Ok(())
    }

    fn block_cube(&mut self, root_cube: Cube, k: usize) -> anyhow::Result<BlockResult> {
        let mut pq: BinaryHeap<Reverse<Obligation>> = BinaryHeap::new();
        self.seq += 1;
        pq.push(Reverse(Obligation {
            level: k,
            depth: 0,
            seq: self.seq,
            cube: root_cube,
        }));

        let mut steps = 0usize;
        while let Some(Reverse(ob)) = pq.pop() {
            if self.ctx.should_stop() {
                return Ok(BlockResult::Stopped);
            }
            steps += 1;
            if steps > 4096 {
                return Ok(BlockResult::Spurious);
            }
            if ob.level == 0 {
                return match certify_cex(self.m, ob.depth, self.left_ms(), self.cancel)? {
                    CexCheck::Confirmed(witness) => Ok(BlockResult::Unsafe {
                        depth: ob.depth as u32,
                        witness,
                    }),
                    CexCheck::Spurious => Ok(BlockResult::Spurious),
                    CexCheck::Stopped => Ok(BlockResult::Stopped),
                };
            }

            let res = match self.rel_inductive_query(ob.level, &ob.cube)? {
                SolveStep::Ready(r) => r,
                SolveStep::Stopped => return Ok(BlockResult::Stopped),
            };
            match res {
                Some(core) => {
                    let gen = match self.generalize(ob.level, ob.cube.clone(), core)? {
                        SolveStep::Ready(g) => g,
                        SolveStep::Stopped => return Ok(BlockResult::Stopped),
                    };
                    // Push generalized lemma as high as possible up to frame `k`.
                    let mut push = ob.level;
                    while push < k {
                        match self.rel_inductive_query(push + 1, &gen)? {
                            SolveStep::Ready(Some(_)) => push += 1,
                            SolveStep::Ready(None) => break,
                            SolveStep::Stopped => return Ok(BlockResult::Stopped),
                        }
                    }
                    self.add_blocked_cube(push, gen)?;
                    if push < k {
                        self.seq += 1;
                        pq.push(Reverse(Obligation {
                            level: push + 1,
                            depth: ob.depth,
                            seq: self.seq,
                            cube: ob.cube,
                        }));
                    }
                }
                None => {
                    let pred = extract_cube(self.m, self.wts, &self.sol_trans, &mut self.env_curr)?;
                    if pred.is_empty() {
                        return Ok(BlockResult::Spurious);
                    }
                    self.seq += 1;
                    pq.push(Reverse(Obligation {
                        level: ob.level - 1,
                        depth: ob.depth + 1,
                        seq: self.seq,
                        cube: pred,
                    }));
                    self.seq += 1;
                    pq.push(Reverse(Obligation {
                        level: ob.level,
                        depth: ob.depth,
                        seq: self.seq,
                        cube: ob.cube,
                    }));
                }
            }
        }
        Ok(BlockResult::Blocked)
    }

    fn propagate(&mut self, k: usize) -> anyhow::Result<SolveStep<Option<Vec<Cube>>>> {
        for i in 1..=k {
            if self.ctx.should_stop() {
                return Ok(SolveStep::Stopped);
            }
            let clauses = std::mem::take(&mut self.frames[i]);
            let mut kept = Vec::new();
            let mut stopped = false;
            for c in clauses {
                if stopped || self.ctx.should_stop() {
                    stopped = true;
                    kept.push(c);
                    continue;
                }
                match self.rel_inductive_query(i + 1, &c)? {
                    SolveStep::Ready(Some(_)) => self.add_blocked_cube(i + 1, c)?,
                    SolveStep::Ready(None) => kept.push(c),
                    SolveStep::Stopped => {
                        stopped = true;
                        kept.push(c);
                    }
                }
            }
            self.frames[i] = kept;
            if stopped {
                return Ok(SolveStep::Stopped);
            }
            if self.frames[i].is_empty() && !self.ctx.should_stop() {
                // Fixpoint: `F_i == F_{i+1}`; collect invariant clauses from frames > i.
                let mut inv = Vec::new();
                for f in &self.frames[(i + 1)..] {
                    inv.extend(f.iter().cloned());
                }
                return Ok(SolveStep::Ready(Some(inv)));
            }
        }
        Ok(SolveStep::Ready(None))
    }
}

#[cfg(informal_bitwuzla)]
enum BlockResult {
    Blocked,
    Unsafe { depth: u32, witness: Option<String> },
    Spurious,
    Stopped,
}

#[cfg(informal_bitwuzla)]
fn is_subset(small: &[Lit], big: &[Lit]) -> bool {
    small.len() <= big.len() && small.iter().all(|l| big.contains(l))
}

/// Extract a state-only word-level cube from the current SAT model in `bz`.
/// Syntax / relational predicates are placed first; concrete value equalities
/// (`state == val`, `read(mem, p) == val`) are placed last so reverse-order MIC
/// eliminates concrete values whenever general predicates suffice.
#[cfg(informal_bitwuzla)]
fn extract_cube(m: &Model, wts: &Wts, bz: &Bz, env: &mut FrameEnv) -> anyhow::Result<Cube> {
    let mut cube = Vec::new();
    let mut seen: HashSet<Atom> = HashSet::new();

    // 1. General syntax & relational predicates first.
    for atom in &wts.syntax_atoms {
        let t = env.encode_atom(m, bz, atom)?;
        let bits = bz.get_value_bits(t)?;
        let is_one = bits.ends_with('1');
        if seen.insert(atom.clone()) {
            cube.push(Lit {
                atom: atom.clone(),
                neg: !is_one,
            });
        }
    }

    // 2. Prophecy-projected array read concrete equalities.
    for &(arr_id, idx_sort, _) in &wts.arr_states {
        for (p_idx, p) in wts.prophecies.iter().enumerate() {
            if p.sort_id != idx_sort {
                continue;
            }
            let arr = env.node(arr_id)?;
            let r = bz.op("read", &[arr, env.prophecies[p_idx]], 0, 0)?;
            let bits = bz.get_value_bits(r)?;
            let atom = Atom::ArrayReadEqConst {
                arr_id,
                p_idx,
                bits,
            };
            if seen.insert(atom.clone()) {
                cube.push(Lit::pos(atom));
            }
        }
    }

    // 3. Concrete BV state value equalities last (shed first by MIC).
    for &(state_id, width) in &wts.bv_states {
        if width == 1 {
            // Already represented as `Atom::Syntax { node: state_id, subst: None }`.
            continue;
        }
        let st = env.node(state_id)?;
        let bits = bz.get_value_bits(st)?;
        let atom = Atom::StateEqConst { state_id, bits };
        if seen.insert(atom.clone()) {
            cube.push(Lit::pos(atom));
        }
    }

    // Ensure abstract literals precede concrete literals cleanly.
    cube.sort_by_key(|l| l.is_concrete());
    Ok(cube)
}
