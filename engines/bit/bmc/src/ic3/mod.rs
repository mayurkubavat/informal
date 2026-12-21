//! IC3 / PDR (Bradley 2011; Een, Mishchenko, Brayton 2011) bit-level
//! reachability and invariant-synthesis core.
//!
//! # Architecture
//! The solver maintains a monotone sequence of frame over-approximations
//! `F_0, F_1, ..., F_k` over a single CNF transition-relation [`Template`]
//! (either guarded by per-frame activation literals in one SAT instance, or
//! one SAT instance per frame when `INFORMAL_IC3_PER_FRAME` is set):
//! - `config`: [`Config`], [`Import`], and [`Cube`] types.
//! - `domain`: GIP-SAT decision-domain construction, `Init` intersection
//!   checks (including exact `F_0` SAT checks for IC3-INN over `Init::Free`
//!   latches), and relative-induction queries.
//! - `lift`: model extraction, controlling-value justification, and SAT-core
//!   predecessor lifting.
//! - `gen`: MIC generalization with CTG/EXCTG down-blocking, H12 promotion,
//!   and proof-obligation queue blocking.
//! - `propagate`: forward frame propagation, frontier CTP blocking, periodic
//!   Houdini standing-invariant promotion (H2), and H3 coupled lower-blocker
//!   promotion.
//! - `derive`: H13 derived OR-predicate grouping and widening.
//! - `share`: multi-worker [`LemmaPool`] and cross-engine `LemmaHub` import.

mod config;
mod derive;
mod domain;
mod gen;
mod lift;
mod propagate;
mod share;

pub use config::{Config, Cube, Import};
pub use domain::{DIAG_LI, DIAG_LIVE, DIAG_N};
pub use share::LemmaPool;

use config::{LemmaGroup, AUX_MAX};
use share::Share;

use crate::cnf::{self, TLit, Template};
use informal_aig::{var, Aig, Init, Lit};
use informal_engine::{RunContext, Verdict};
use informal_sat::{Answer, Sat};

/// 64-bit Bloom signature of a sorted literal cube for O(1) subsumption rejection.
#[inline]
fn cube_sig(cube: &[Lit]) -> u64 {
    let mut s = 0u64;
    for &l in cube {
        s |= 1u64 << (u64::from(l).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 58);
    }
    s
}

#[inline]
fn t(l: Lit) -> TLit {
    cnf::tlit(l)
}

/// One SAT solver over the template: SAT variable = template variable.
struct Solver {
    sat: Box<dyn Sat>,
    next: i32,
    /// An activation variable the solver handed back for reuse
    /// ([`Sat::retire`]).
    spare_act: Option<i32>,
}

impl Solver {
    fn new_until(
        t: &Template,
        nvars: usize,
        mut sat: Box<dyn Sat>,
        stop: &dyn Fn() -> bool,
    ) -> Option<Self> {
        sat.reserve(nvars as i32 + 1);
        sat.add_clause(&[-1]); // template variable 1 is the AIG constant false
        for (i, c) in t.clauses.iter().enumerate() {
            if (i & 4095) == 0 && stop() {
                return None;
            }
            sat.add_clause(c);
        }
        Some(Solver {
            sat,
            next: nvars as i32 + 1,
            spare_act: None,
        })
    }

    /// Add `clause` for one query; returns the literal to assume.
    fn temp_clause(&mut self, clause: &[i32]) -> i32 {
        let act = match self.spare_act.take() {
            Some(a) => a,
            None => self.fresh(),
        };
        self.sat.add_temp_clause(clause, act);
        act
    }

    /// End the query of [`Solver::temp_clause`] (after reading its
    /// answer, core or model).
    fn retire(&mut self, act: i32) {
        if self.sat.retire(act) {
            self.spare_act = Some(act);
        }
    }

    fn fresh(&mut self) -> i32 {
        self.sat.reserve(1);
        let v = self.next;
        self.next += 1;
        v
    }
}

struct Obligation {
    level: usize,
    /// Steps from this state to a bad state.
    depth: usize,
    /// Cumulative recurrence activity along this proof-obligation chain (DynAMic).
    branch_act: f64,
    cube: Cube,
}

impl PartialEq for Obligation {
    fn eq(&self, o: &Self) -> bool {
        self.level == o.level && self.depth == o.depth
    }
}
impl Eq for Obligation {}
impl PartialOrd for Obligation {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Obligation {
    // Lowest level first (BinaryHeap is a max-heap), then deepest.
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        o.level.cmp(&self.level).then(self.depth.cmp(&o.depth))
    }
}

/// Core IC3 / PDR safety engine state over a borrowed [`Aig`].
///
/// Supports both single-solver activation-guarded frames (default) and
/// per-frame solvers (`INFORMAL_IC3_PER_FRAME`), optional IC3-INN internal
/// signals, derived OR-predicates (H13), multi-worker [`LemmaPool`] sharing,
/// and cross-engine [`crate::hub::HubBridge`] integration.
pub struct Ic3<'g> {
    g: &'g Aig,
    t: std::sync::Arc<Template>,
    nvars: usize,
    /// `solvers[i]` holds `F_i`: init for `i = 0`, else lemmas of level `>= i`.
    /// With `single`, there is one solver for every frame instead: a lemma of
    /// level `j` is guarded by `acts[j]`, init by `acts[0]`, and a query on
    /// `F_i` assumes the guards of the levels it needs.
    solvers: Vec<Solver>,
    single: bool,
    acts: Vec<i32>,
    /// Proved invariants given up front ([`Ic3::assume_invariant`]): in every
    /// frame `>= 1` and part of the final invariant.
    inf: Vec<Cube>,
    /// H13 derived predicates: predicate `k` is the OR of `aux[k]` (sorted
    /// latch literals), addressed as AIG variable `g.nodes.len() + k`.
    aux: Vec<Vec<Lit>>,
    aux_index: std::collections::HashMap<Vec<Lit>, usize>,
    aux_cap: usize,
    /// By AIG variable: derived predicates containing that latch.
    aux_of: Vec<Vec<u32>>,
    /// Number of H13 derived OR-predicates allocated.
    pub stats_aux: usize,
    /// Number of frame lemmas merged into H13 derived predicates.
    pub stats_aux_merged: usize,
    /// Number of H13 stage-B predicate widening attempts.
    pub stats_widen_tried: usize,
    /// Number of successful H13 stage-B predicate widenings.
    pub stats_widened: usize,

    /// Lemmas in the frames right after the last Houdini run (H2b).
    pool_after_houdini: usize,

    /// Lemmas indexed by the highest frame they are known to hold in.
    frames: Vec<Vec<Cube>>,
    /// Parallel 64-bit Bloom signatures for `frames` (`0` for aux lemmas).
    frame_sigs: Vec<Vec<u64>>,
    /// The frame that emptied when the proof closed (see [`Ic3::invariant`]).
    proof_level: Option<usize>,
    lift: Solver,
    bad: TLit,
    /// Latch (or IC3-INN / aux) variable -> template literal of next-state fn.
    next_of: std::collections::HashMap<u32, TLit>,
    /// Constant initial value by AIG variable (`None` for free/non-latch).
    init_of: Vec<Option<bool>>,
    /// State literals tracked in models/lifting (latches + IC3-INN nodes).
    state_lits: Vec<Lit>,
    /// True when `state_lits` includes internal signals (IC3-INN mode).
    has_inn: bool,
    make_sat: Box<dyn Fn() -> Box<dyn Sat>>,
    /// Epoch-stamped DFS marks for domain computation and reusable buffers.
    mark: Vec<u32>,
    epoch: u32,
    dom_stack: Vec<u32>,
    dom_gates: Vec<TLit>,
    cfg: Config,
    share: Option<Share>,
    /// Optional cross-engine [`crate::hub::HubBridge`].
    hub: Option<crate::hub::HubBridge>,
    /// Per AIG variable: exponentially decayed lemma occurrence activity.
    act: Vec<f64>,
    act_inc: f64,
    /// `INFORMAL_IC3_TRACE=<file>`: JSONL event log (suffixed `.w<id>` per
    /// worker when sharing via [`Ic3::share`]).
    trace: Option<std::io::BufWriter<std::fs::File>>,
    trace_opened: bool,
    trace_src: &'static str,
    /// H12 lower-frame promotion attempts.
    pub stats_promote_tried: usize,
    /// H12 and H3 successful lemma promotions.
    pub stats_promoted: usize,
    /// CTG lemmas added during literal drops that succeeded.
    pub stats_ctg_ok: usize,
    /// CTG lemmas added during literal drops that still failed.
    pub stats_ctg_fail: usize,
    /// Total lemmas added to frames.
    pub stats_lemmas: usize,
    /// Lemmas adopted from sibling workers or `LemmaHub`.
    pub stats_imported: usize,
    /// Pool/hub entries inspected for import.
    pub stats_import_seen: usize,
    /// SAT queries spent re-checking imported lemmas.
    pub stats_import_queries: usize,
    /// Fresh imported lemmas that failed re-check at their target level.
    pub stats_import_first_fail: usize,
    /// Fresh imported lemmas skipped as already held at or above target level.
    pub stats_import_dup: usize,
    /// Previously clamped pool lemmas raised after the frontier grew.
    pub stats_import_raised: usize,
    /// Previously clamped pool lemmas that failed validation on raise.
    pub stats_import_raise_fail: usize,
    /// Highest level at which each cube is held (`usize::MAX` for `inf`).
    level_of: std::collections::HashMap<Cube, usize>,
    /// Pool entries clamped by our frontier (`(cube, pool_level)`).
    cut: Vec<(Cube, usize)>,
    cut_top: usize,
    /// Frontier counterexamples to propagation (CTPs) blocked.
    pub stats_ctps: usize,
    /// Predecessor lift queries that fell back to the full state cube.
    pub stats_lift_fallbacks: usize,
    /// Top-level MIC generalization calls.
    pub stats_mic: usize,
    /// MIC calls short-circuited by an inductive parent lemma at `i - 1`.
    pub stats_parent_hits: usize,
    /// Cumulative literal count of MIC outputs.
    pub stats_mic_len: usize,
    /// Cumulative literal count of MIC inputs.
    pub stats_mic_in_len: usize,
    /// Successful MIC literal drops.
    pub stats_drop_ok: usize,
    /// Failed MIC literal drops.
    pub stats_drop_fail: usize,
    /// Failed drops of a literal whose previous 20 drops had also failed.
    pub stats_drop_fail_streak: usize,
    /// Literal drop attempts skipped by H19 `drop_skip`.
    pub stats_drop_skipped: usize,
    /// Per literal: `(failed drops in a row, skips since last try)`.
    drop_hist: Vec<(u32, u32)>,
    /// DynAMic per-literal drop-failure EMA in `[0.0, 1.0]`.
    drop_ema: Vec<f64>,
    /// Successful EXCTG single-literal replacement generalizations.
    pub stats_exctg: usize,
    /// Lemmas derived from a parent lemma at `i - 1` (for parent-lemma CTP).
    parent_derived: std::collections::HashSet<Cube>,
    /// Bounded sample of blocked CTI cubes for CTI-seeded Houdini mining.
    cti_samples: Vec<Cube>,
    /// Total SAT queries executed by `relative_inductive` / `intersects_init`.
    pub stats_queries: usize,
    /// Cumulative wall time spent inside SAT queries.
    pub stats_query_time: std::time::Duration,
    /// Cumulative wall time spent inside predecessor lifting queries.
    pub stats_lift_time: std::time::Duration,
}

impl<'g> Ic3<'g> {
    /// Construct an IC3 instance with [`Config::default`].
    ///
    /// Returns `None` when the model contains `Init::Expr` latches that this
    /// bit-level IC3 core cannot represent directly.
    pub fn new(g: &'g Aig, make_sat: Box<dyn Fn() -> Box<dyn Sat>>) -> Option<Self> {
        Self::with_config(g, make_sat, Config::default())
    }

    /// Construct an IC3 instance with an explicit [`Config`].
    ///
    /// Derived predicates (`cfg.derive`) reserve solver variables at
    /// construction, so `cfg` must be passed here rather than enabled later.
    pub fn with_config(
        g: &'g Aig,
        make_sat: Box<dyn Fn() -> Box<dyn Sat>>,
        cfg: Config,
    ) -> Option<Self> {
        Self::with_config_until(g, make_sat, cfg, &|| false)
    }

    /// Like [`Ic3::with_config`], aborting early and returning `None` if
    /// `stop()` triggers during initial CNF template ingestion.
    pub fn with_config_until(
        g: &'g Aig,
        make_sat: Box<dyn Fn() -> Box<dyn Sat>>,
        cfg: Config,
        stop: &dyn Fn() -> bool,
    ) -> Option<Self> {
        if g.latches.iter().any(|l| matches!(l.init, Init::Expr(_))) || stop() {
            return None;
        }
        let tpl = cnf::template(g);
        Self::build_ic3(g, tpl, Vec::new(), make_sat, cfg, stop)
    }

    /// Construct an IC3-INN instance over an augmented AIG `g` whose pre-built
    /// CNF template `tpl` keeps `inn_signals` (`(node_var, next_lit, init_val)`)
    /// frozen and live so cubes and lemmas can reference internal pure-state
    /// AND nodes directly (Yu et al., FMCAD'24).
    pub fn with_internal_signals_until(
        g: &'g Aig,
        tpl: std::sync::Arc<Template>,
        inn_signals: Vec<(u32, Lit, Option<bool>)>,
        make_sat: Box<dyn Fn() -> Box<dyn Sat>>,
        cfg: Config,
        stop: &dyn Fn() -> bool,
    ) -> Option<Self> {
        if g.latches.iter().any(|l| matches!(l.init, Init::Expr(_))) || stop() {
            return None;
        }
        Self::build_ic3(g, tpl, inn_signals, make_sat, cfg, stop)
    }

    fn build_ic3(
        g: &'g Aig,
        tpl: std::sync::Arc<Template>,
        inn_signals: Vec<(u32, Lit, Option<bool>)>,
        make_sat: Box<dyn Fn() -> Box<dyn Sat>>,
        cfg: Config,
        stop: &dyn Fn() -> bool,
    ) -> Option<Self> {
        let has_inn = !inn_signals.is_empty();
        // H13 reserves solver variables for derived predicates (none when
        // the feature is off, so variable numbering stays as it was).
        let aux_cap = if cfg.derive && !has_inn { AUX_MAX } else { 0 };
        let nvars = g.nodes.len() + 1 + 2 * aux_cap;
        let lift = Solver::new_until(&tpl, nvars, make_sat(), stop)?;
        if stop() {
            return None;
        }
        // One literal for "some bad output": `FALSE` when `bads` is empty,
        // the single bad literal when `bads.len() == 1`, or a fresh OR var.
        let bad = match g.bads.len() {
            0 => t(informal_aig::FALSE),
            1 => t(g.bads[0]),
            _ => nvars as i32 + 1,
        };
        let nvars = if g.bads.len() > 1 { nvars + 1 } else { nvars };
        let mut next_of: std::collections::HashMap<u32, TLit> =
            g.latches.iter().map(|l| (var(l.lit), t(l.next))).collect();
        let mut init_of = vec![None; g.nodes.len() + aux_cap];
        for l in &g.latches {
            init_of[var(l.lit) as usize] = match l.init {
                Init::Zero => Some(false),
                Init::One => Some(true),
                _ => None,
            };
        }
        let mut state_lits: Vec<Lit> = g.latches.iter().map(|l| l.lit).collect();
        for &(v, v_next, init_val) in &inn_signals {
            next_of.insert(v, t(v_next));
            init_of[v as usize] = init_val;
            state_lits.push(2 * v);
        }
        if has_inn {
            state_lits.sort_unstable();
        }
        let mut ic3 = Ic3 {
            g,
            t: tpl,
            nvars,
            solvers: Vec::new(),
            single: std::env::var_os("INFORMAL_IC3_PER_FRAME").is_none(),
            acts: Vec::new(),
            inf: Vec::new(),
            aux: Vec::new(),
            aux_index: std::collections::HashMap::new(),
            aux_cap,
            aux_of: if aux_cap > 0 {
                vec![Vec::new(); g.nodes.len()]
            } else {
                Vec::new()
            },
            stats_aux: 0,
            stats_aux_merged: 0,
            stats_widen_tried: 0,
            stats_widened: 0,
            pool_after_houdini: 0,
            frames: Vec::new(),
            frame_sigs: Vec::new(),
            proof_level: None,
            lift,
            bad,
            next_of,
            init_of,
            state_lits,
            has_inn,
            make_sat,
            mark: vec![0; nvars + 2],
            epoch: 0,
            dom_stack: Vec::new(),
            dom_gates: Vec::new(),
            cfg,
            share: None,
            hub: None,
            act: vec![0.0; g.nodes.len() + aux_cap],
            act_inc: 1.0,
            trace: None,
            trace_opened: false,
            trace_src: "po",
            stats_promote_tried: 0,
            stats_promoted: 0,
            stats_ctg_ok: 0,
            stats_ctg_fail: 0,
            stats_lemmas: 0,
            stats_imported: 0,
            stats_import_seen: 0,
            stats_import_queries: 0,
            stats_import_first_fail: 0,
            stats_import_dup: 0,
            stats_import_raised: 0,
            stats_import_raise_fail: 0,
            level_of: std::collections::HashMap::new(),
            cut: Vec::new(),
            cut_top: 0,
            stats_ctps: 0,
            stats_lift_fallbacks: 0,
            stats_mic: 0,
            stats_parent_hits: 0,
            stats_mic_len: 0,
            stats_mic_in_len: 0,
            stats_drop_ok: 0,
            stats_drop_fail: 0,
            stats_drop_fail_streak: 0,
            stats_drop_skipped: 0,
            drop_hist: Vec::new(),
            drop_ema: Vec::new(),
            stats_exctg: 0,
            parent_derived: std::collections::HashSet::new(),
            cti_samples: Vec::new(),
            stats_queries: 0,
            stats_query_time: Default::default(),
            stats_lift_time: Default::default(),
        };
        // The lifting solver has no constraint units: lifting must keep
        // states that satisfy the constraints.
        ic3.lift.next = ic3.nvars as i32 + 1;
        if g.bads.len() > 1 {
            let mut c = vec![-ic3.bad];
            c.extend(g.bads.iter().map(|&b| t(b)));
            ic3.lift.sat.add_clause(&c);
            for &b in &g.bads {
                ic3.lift.sat.add_clause(&[ic3.bad, -t(b)]);
            }
        }
        if !ic3.push_frame_until(stop) {
            return None;
        }
        for l in &g.latches {
            match l.init {
                Init::Zero => ic3.add_frame_clause(0, &[-t(l.lit)]),
                Init::One => ic3.add_frame_clause(0, &[t(l.lit)]),
                _ => {}
            }
        }
        for &(v, _, init_val) in &inn_signals {
            match init_val {
                Some(false) => ic3.add_frame_clause(0, &[-t(2 * v)]),
                Some(true) => ic3.add_frame_clause(0, &[t(2 * v)]),
                None => {}
            }
        }
        Some(ic3)
    }

    /// Lazily open `INFORMAL_IC3_TRACE`, suffixing `.w<id>` when running as a
    /// shared multi-worker instance so workers never clobber one another.
    fn open_trace_if_needed(&mut self) {
        if self.trace_opened {
            return;
        }
        self.trace_opened = true;
        let Some(mut path) = std::env::var_os("INFORMAL_IC3_TRACE") else {
            return;
        };
        if let Some(sh) = &self.share {
            path.push(format!(".w{}", sh.id));
        }
        self.trace = std::fs::File::create(path)
            .ok()
            .map(std::io::BufWriter::new);
    }

    /// Constraints and the bad definition on top of the template.
    fn base_solver_from(&self, mut s: Solver) -> Solver {
        if s.next < self.nvars as i32 + 1 {
            s.next = self.nvars as i32 + 1;
        }
        for &c in &self.g.constraints {
            s.sat.add_clause(&[t(c)]);
        }
        if self.g.bads.len() > 1 {
            let mut c = vec![-self.bad];
            c.extend(self.g.bads.iter().map(|&b| t(b)));
            s.sat.add_clause(&c);
            for &b in &self.g.bads {
                s.sat.add_clause(&[self.bad, -t(b)]);
            }
        }
        s
    }

    fn push_frame(&mut self) {
        let _ = self.push_frame_until(&|| false);
    }

    fn push_frame_until(&mut self, stop: &dyn Fn() -> bool) -> bool {
        if !self.single || self.solvers.is_empty() {
            let Some(s) = Solver::new_until(&self.t, self.nvars, (self.make_sat)(), stop) else {
                return false;
            };
            let mut s = self.base_solver_from(s);
            if !self.solvers.is_empty() {
                for c in &self.inf {
                    let clause: Vec<i32> = c.iter().map(|&l| -t(l)).collect();
                    s.sat.add_clause(&clause);
                }
            }
            self.solvers.push(s);
        }
        if self.single {
            let a = self.solvers[0].fresh();
            self.acts.push(a);
        }
        self.frames.push(Vec::new());
        self.frame_sigs.push(Vec::new());
        true
    }

    /// The solver that answers queries on `F_i`.
    fn sol(&mut self, i: usize) -> &mut Solver {
        let k = if self.single { 0 } else { i };
        &mut self.solvers[k]
    }

    /// Assumptions that make the solver of `F_i` hold exactly `F_i`.
    fn frame_assumptions(&self, i: usize) -> Vec<i32> {
        match (self.single, i) {
            (false, _) => Vec::new(),
            (true, 0) => vec![self.acts[0]],
            (true, _) => self.acts[i..].to_vec(),
        }
    }

    /// Add `clause` to frame `level` only (`level == 0`: init).
    fn add_frame_clause(&mut self, level: usize, clause: &[i32]) {
        if self.single {
            let mut c = clause.to_vec();
            c.push(-self.acts[level]);
            // One watch-list group per level: a query on F_i skips the
            // lemmas of lower levels (their guards are not assumed).
            self.solvers[0].sat.add_clause_grouped(&c, level as u32);
        } else {
            self.solvers[level].sat.add_clause(clause);
        }
    }

    fn top(&self) -> usize {
        self.frames.len() - 1
    }

    /// Replace the strategy configuration.
    ///
    /// Note: `cfg.derive` requires auxiliary variables reserved at construction
    /// ([`Ic3::with_config`]); enabling `derive` later on an instance built
    /// with `derive: false` has no effect unless variables were reserved.
    pub fn set_config(&mut self, cfg: Config) {
        self.cfg = cfg;
    }

    fn add_lemma(&mut self, cube: Cube, level: usize) {
        self.publish(&cube, level);
        self.add_lemma_quiet(cube, level);
    }

    fn tr(&mut self, line: std::fmt::Arguments) {
        if let Some(w) = &mut self.trace {
            use std::io::Write;
            let _ = writeln!(w, "{line}");
        }
    }

    fn add_lemma_quiet(&mut self, cube: Cube, level: usize) {
        if self.trace.is_some() {
            let sub = self.frames[1..=level]
                .iter()
                .flatten()
                .filter(|o| cube.iter().all(|l| o.binary_search(l).is_ok()))
                .count();
            let (src, top, q) = (self.trace_src, self.top(), self.stats_queries);
            self.tr(format_args!(
                "{{\"e\":\"L\",\"src\":\"{src}\",\"lvl\":{level},\"top\":{top},\"q\":{q},\"sub\":{sub},\"lits\":{cube:?}}}"
            ));
        }
        for &l in &cube {
            self.act[var(l) as usize] += self.act_inc;
        }
        self.act_inc *= 1.0 / 0.99;
        if self.act_inc > 1e100 {
            for a in &mut self.act {
                *a *= 1e-100;
            }
            self.act_inc *= 1e-100;
        }
        let clause: Vec<i32> = cube.iter().map(|&l| -t(l)).collect();
        if self.single {
            self.add_frame_clause(level, &clause);
        } else {
            for solver in &mut self.solvers[1..=level] {
                solver.sat.add_clause(&clause);
            }
        }
        let sig = self.sig_of(&cube);
        // Prune existing lemmas in frames 1..=level subsumed by `cube`.
        if sig != 0 {
            let clen = cube.len();
            for lvl in 1..=level {
                let f = &mut self.frames[lvl];
                let s = &mut self.frame_sigs[lvl];
                let mut idx = 0;
                while idx < f.len() {
                    if s[idx] != 0
                        && clen <= f[idx].len()
                        && (sig & !s[idx]) == 0
                        && cube.iter().all(|l| f[idx].binary_search(l).is_ok())
                    {
                        f.swap_remove(idx);
                        s.swap_remove(idx);
                    } else {
                        idx += 1;
                    }
                }
            }
        }
        let held = self.level_of.entry(cube.clone()).or_insert(0);
        if *held < level {
            *held = level;
        }
        self.frames[level].push(cube);
        self.frame_sigs[level].push(sig);
        self.stats_lemmas += 1;
    }

    /// Returns `true` if `cube` is already excluded by some lemma at `level` or
    /// above.
    fn already_blocked(&self, cube: &[Lit], level: usize) -> bool {
        let csig = cube_sig(cube);
        let clen = cube.len();
        for lvl in level..self.frames.len() {
            let sigs = &self.frame_sigs[lvl];
            let lemmas = &self.frames[lvl];
            debug_assert_eq!(sigs.len(), lemmas.len());
            for (idx, &lsig) in sigs.iter().enumerate() {
                if (lsig & !csig) == 0 {
                    let lemma = &lemmas[idx];
                    if lemma.len() <= clen && self.covers(lemma, cube) {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Run IC3 / PDR until it proves safety, finds a counterexample depth, or
    /// `ctx` requests termination.
    pub fn check(&mut self, ctx: &RunContext) -> Verdict {
        self.open_trace_if_needed();
        if self.g.bads.is_empty() {
            self.proof_level = Some(0);
            return Verdict::Safe;
        }
        // Depth 0: a bad initial state.
        let mut a0 = self.frame_assumptions(0);
        a0.push(self.bad);
        if self.single {
            self.solvers[0].sat.set_active_groups_from(0);
        }
        match self.sol(0).sat.solve(&a0) {
            Answer::Sat => return Verdict::Unsafe { depth: Some(0) },
            Answer::Unknown => {
                return Verdict::Unknown {
                    reason: ctx.stop_reason().into(),
                }
            }
            Answer::Unsat => {}
        }
        self.push_frame(); // F_1
        loop {
            // Block every bad state in the top frame.
            loop {
                if ctx.should_stop() {
                    return Verdict::Unknown {
                        reason: ctx.stop_reason().into(),
                    };
                }
                self.import(ctx);
                let k = self.top();
                let bad = self.bad;
                let dom = self.domain(&[bad], k);
                let mut ak = self.frame_assumptions(k);
                ak.push(bad);
                if self.single {
                    self.solvers[0].sat.set_active_groups_from(k as u32);
                }
                match self.sol(k).sat.solve_domain(&ak, &dom) {
                    Answer::Unknown => {
                        return Verdict::Unknown {
                            reason: ctx.stop_reason().into(),
                        }
                    }
                    Answer::Unsat => break,
                    Answer::Sat => {
                        let bad = self.bad;
                        let (latches, inputs) = self.model(k);
                        let cube = self.lift(latches, &inputs, &[bad]);
                        match self.block(cube, ctx) {
                            Err(depth) => {
                                return Verdict::Unsafe {
                                    depth: Some(depth as u32),
                                }
                            }
                            Ok(false) => {
                                return Verdict::Unknown {
                                    reason: ctx.stop_reason().into(),
                                }
                            }
                            Ok(true) => {}
                        }
                    }
                }
            }
            self.push_frame();
            if self.propagate(ctx) {
                return Verdict::Safe;
            }

            let pool: usize = self.frames[1..].iter().map(Vec::len).sum();
            let due = if self.cfg.houdini_grow {
                pool >= 100 && pool >= 2 * self.pool_after_houdini
            } else {
                self.cfg.houdini_every > 0 && self.top().is_multiple_of(self.cfg.houdini_every)
            };
            if due && !self.has_inn {
                self.houdini_to_inf(ctx);
                self.pool_after_houdini = self.frames[1..].iter().map(Vec::len).sum();
            }
            if ctx.should_stop() {
                return Verdict::Unknown {
                    reason: ctx.stop_reason().into(),
                };
            }
        }
    }

    /// Every lemma IC3 currently holds across all frames (expanded to latch
    /// literals). Run through [`crate::invariant::houdini`] before treating
    /// them as standing invariants.
    pub fn lemmas(&self) -> Vec<Cube> {
        self.frames
            .iter()
            .flatten()
            .flat_map(|c| self.expand(c))
            .collect()
    }

    /// The standing invariant (assumed or found by Houdini so far), as cubes
    /// over latch literals.
    pub fn standing_invariant(&self) -> Vec<Cube> {
        self.inf.iter().flat_map(|c| self.expand(c)).collect()
    }

    /// After [`Ic3::check`] returned [`Verdict::Safe`]: the inductive invariant
    /// as blocked cubes (lemmas above the emptied frame plus standing
    /// invariants). Returns `None` before proof closure.
    pub fn invariant(&self) -> Option<Vec<Cube>> {
        let i = self.proof_level?;
        Some(
            self.frames[i + 1..]
                .iter()
                .flatten()
                .chain(&self.inf)
                .flat_map(|c| self.expand(c))
                .collect(),
        )
    }

    /// Assume `cubes` blocked in every frame from 1 up.
    ///
    /// Callers must pass only proved inductive invariants (e.g. Houdini's
    /// output): they hold initially, so the single-solver layout adds them
    /// unguarded.
    pub fn assume_invariant(&mut self, cubes: Vec<Cube>) {
        for c in &cubes {
            let clause: Vec<i32> = c.iter().map(|&l| -t(l)).collect();
            let from = if self.single { 0 } else { 1 };
            for s in self.solvers.iter_mut().skip(from) {
                s.sat.add_clause(&clause);
            }
        }
        self.inf.extend(cubes);
    }

    /// Number of lemmas currently stored at each frame level `0..=depth()`.
    pub fn frame_sizes(&self) -> Vec<usize> {
        self.frames.iter().map(Vec::len).collect()
    }

    /// Current highest frame index `k`.
    pub fn depth(&self) -> usize {
        self.top()
    }
}

#[cfg(test)]
mod tests;
