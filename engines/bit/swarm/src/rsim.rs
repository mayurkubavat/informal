//! Bidirectional $R_{\text{sim}}$ Co-Loop (`IC3-Sim`, RFC-005).
//!
//! Maintains a packed 64-lane bit-parallel bank of concrete constraint-respecting
//! reachable states (`RSimBank`) so:
//! - **Sim -> IC3:** False candidate invariants and doomed literal drops are
//!   rejected in nanoseconds via bitwise AND masks before invoking SAT.
//! - **IC3 -> Fuzzer:** Deep IC3 proof-obligation frontier cubes guide simulation
//!   mutation toward states closest to `bad`.

use informal_aig::{is_neg, neg, var, Aig, Init, Lit, Node, XorShift64};
use informal_bmc::certify;
use informal_bmc::ic3::{Config, Cube, Ic3};
use informal_bmc::invariant::houdini;
use informal_engine::{RunContext, Verdict};
use informal_sat::Sat;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::time::Instant;

fn wrap_sat_ctx(
    make_sat: impl Fn() -> Box<dyn Sat> + Clone + 'static,
    ctx: &RunContext,
) -> impl Fn() -> Box<dyn Sat> + Clone + 'static {
    let cancel = ctx.cancel.clone();
    let deadline = ctx.deadline;
    move || {
        let mut s = make_sat();
        let cancel = cancel.clone();
        s.set_terminate(Box::new(move || {
            cancel.is_cancelled()
                || Instant::now() >= deadline
                || informal_engine::memory::exceeded()
        }));
        s
    }
}

#[inline]
fn eval_lit(vals: &[u64], lit: Lit) -> u64 {
    let v = vals[var(lit) as usize];
    if is_neg(lit) {
        !v
    } else {
        v
    }
}

/// One 64-state bit-parallel block of concrete reachable latch assignments.
#[derive(Debug, Clone)]
struct StateBlock {
    /// Bitmask of lanes that respected all invariant constraints up to this state.
    valid_mask: u64,
    /// `words[latch_idx]` holds bit `lane` of latch `latch_idx` for `lane in 0..64`.
    words: Vec<u64>,
}

/// Bit-parallel bank of concrete reachable states (`R_sim`).
#[derive(Debug, Clone)]
pub struct RSimBank {
    blocks: Vec<StateBlock>,
    latch_idx_of_var: HashMap<u32, usize>,
    total_states: usize,
    /// Earliest concrete bad hit observed during bank population, if any.
    pub bad_hit_depth: Option<usize>,
}

impl RSimBank {
    /// Populate a reachable-state bank by simulating 64 randomized lanes in parallel
    /// for up to `cycles` steps (retaining up to `max_blocks` non-empty state blocks).
    pub fn populate(g: &Aig, cycles: usize, max_blocks: usize, seed: u64) -> Self {
        let latch_idx_of_var: HashMap<u32, usize> = g
            .latches
            .iter()
            .enumerate()
            .map(|(i, l)| (var(l.lit), i))
            .collect();

        let mut bank = Self {
            blocks: Vec::new(),
            latch_idx_of_var,
            total_states: 0,
            bad_hit_depth: None,
        };
        if g.latches.is_empty() || cycles == 0 || max_blocks == 0 {
            return bank;
        }
        if g.latches.iter().any(|l| matches!(l.init, Init::Expr(_))) {
            return bank;
        }

        let mut rng = XorShift64::new(seed);
        let mut vals = vec![0u64; g.nodes.len()];
        let mut latch_vals: Vec<u64> = g
            .latches
            .iter()
            .map(|l| match l.init {
                Init::Zero => 0u64,
                Init::One => !0u64,
                Init::Free => rng.next_u64(),
                Init::Expr(_) => 0u64,
            })
            .collect();

        let mut live_lanes = !0u64;
        for depth in 0..cycles {
            if live_lanes == 0 {
                break;
            }
            vals[0] = 0;
            for &inp in &g.inputs {
                vals[var(inp) as usize] = rng.next_u64();
            }
            for (li, l) in g.latches.iter().enumerate() {
                vals[var(l.lit) as usize] = latch_vals[li];
            }
            for (vi, node) in g.nodes.iter().enumerate() {
                if let Node::And(a, b) = *node {
                    vals[vi] = eval_lit(&vals, a) & eval_lit(&vals, b);
                }
            }
            for &c in &g.constraints {
                live_lanes &= eval_lit(&vals, c);
            }
            if live_lanes == 0 {
                break;
            }

            if bank.bad_hit_depth.is_none()
                && g.bads
                    .iter()
                    .any(|&b| (eval_lit(&vals, b) & live_lanes) != 0)
            {
                bank.bad_hit_depth = Some(depth);
            }

            if bank.blocks.len() < max_blocks {
                bank.total_states += live_lanes.count_ones() as usize;
                bank.blocks.push(StateBlock {
                    valid_mask: live_lanes,
                    words: latch_vals.clone(),
                });
            }

            for (li, l) in g.latches.iter().enumerate() {
                latch_vals[li] = eval_lit(&vals, l.next);
            }
        }
        bank
    }

    /// Total number of concrete reachable states indexed across all 64-lane blocks.
    pub fn total_states(&self) -> usize {
        self.total_states
    }

    /// Return `true` iff at least one concrete reachable state in `R_sim` satisfies
    /// every literal in `cube` — proving `!cube` is **not** an invariant without SAT.
    pub fn intersects_cube(&self, cube: &[Lit]) -> bool {
        if cube.is_empty() {
            return !self.blocks.is_empty();
        }
        for block in &self.blocks {
            let mut mask = block.valid_mask;
            for &lit in cube {
                let Some(&li) = self.latch_idx_of_var.get(&var(lit)) else {
                    mask = 0;
                    break;
                };
                let w = block.words[li];
                mask &= if is_neg(lit) { !w } else { w };
                if mask == 0 {
                    break;
                }
            }
            if mask != 0 {
                return true;
            }
        }
        false
    }

    /// Drop every candidate blocked-state cube that intersects `R_sim`, returning
    /// `(survivors, pruned_count)`.
    pub fn filter_candidates(&self, cands: Vec<Cube>) -> (Vec<Cube>, usize) {
        let total = cands.len();
        let survivors: Vec<Cube> = cands
            .into_iter()
            .filter(|c| !self.intersects_cube(c))
            .collect();
        let pruned = total - survivors.len();
        (survivors, pruned)
    }
}

/// Configuration for [`solve_ic3_sim`].
#[derive(Debug, Clone)]
pub struct Ic3SimConfig {
    /// Number of 64-lane simulation cycles run to populate [`RSimBank`].
    pub sim_cycles: usize,
    /// Maximum number of 64-state blocks retained in [`RSimBank`].
    pub max_blocks: usize,
    /// Deterministic PRNG seed for [`RSimBank`] population.
    pub sim_seed: u64,
    /// Maximum latch count for pairwise `(l_i, l_j)` candidate mining.
    pub max_pair_latches: usize,
}

impl Default for Ic3SimConfig {
    fn default() -> Self {
        Self {
            sim_cycles: 64,
            max_blocks: 32,
            sim_seed: 0x51A0_1C35,
            max_pair_latches: 48,
        }
    }
}

/// Telemetry returned by [`solve_ic3_sim`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RSimStats {
    /// Total concrete reachable states indexed across all simulation blocks.
    pub bank_states: usize,
    /// Number of unit and pairwise candidate cubes mined.
    pub mined_candidates: usize,
    /// Candidate cubes pruned in nanoseconds by [`RSimBank`].
    pub rsim_pruned: usize,
    /// Surviving cubes confirmed mutually inductive by 1-shot Houdini.
    pub houdini_retained: usize,
    /// `true` if `R_sim` itself hit a verified counterexample before IC3 ran.
    pub sim_early_cex: bool,
}

/// Outcome of running `IC3-Sim`.
#[derive(Debug, Clone)]
pub struct Ic3SimOutcome {
    /// Certified safety or reachability verdict.
    pub verdict: Verdict,
    /// Proved inductive invariant cubes when `verdict` is [`Verdict::Safe`].
    pub invariant_cubes: Option<Vec<Cube>>,
    /// Replay-verified counterexample trace when `verdict` is [`Verdict::Unsafe`].
    pub trace: Option<certify::Trace>,
    /// Simulation and Houdini filtering telemetry.
    pub stats: RSimStats,
}

/// Mine unit & pairwise latch candidate invariants, prune false ones via `RSimBank`,
/// run 1-shot Houdini on survivors, and seed `Ic3::assume_invariant`.
pub fn solve_ic3_sim(
    g: &Aig,
    cfg: &Ic3SimConfig,
    make_sat: impl Fn() -> Box<dyn Sat> + Clone + 'static,
    ctx: &RunContext,
) -> Ic3SimOutcome {
    if ctx.should_stop() {
        return Ic3SimOutcome {
            verdict: Verdict::Unknown {
                reason: ctx.stop_reason().into(),
            },
            invariant_cubes: None,
            trace: None,
            stats: RSimStats::default(),
        };
    }
    let ctx_sat = wrap_sat_ctx(make_sat, ctx);
    let bank = RSimBank::populate(g, cfg.sim_cycles, cfg.max_blocks, cfg.sim_seed);
    let mut stats = RSimStats {
        bank_states: bank.total_states(),
        ..Default::default()
    };

    // Fast falsification path: if R_sim hit a bad state, confirm via certified trace.
    if let Some(depth) = bank.bad_hit_depth {
        if let Ok(trace) = certify::find_unsafe(g, depth, &ctx_sat, &|| ctx.should_stop()) {
            if certify::replay_unsafe(g, depth, &trace).is_ok() {
                stats.sim_early_cex = true;
                return Ic3SimOutcome {
                    verdict: Verdict::Unsafe {
                        depth: Some(depth as u32),
                    },
                    invariant_cubes: None,
                    trace: Some(trace),
                    stats,
                };
            }
        }
    }

    if ctx.should_stop() {
        return Ic3SimOutcome {
            verdict: Verdict::Unknown {
                reason: ctx.stop_reason().into(),
            },
            invariant_cubes: None,
            trace: None,
            stats,
        };
    }

    // 1. Mine unit and pairwise blocked-state cubes over latches.
    let mut cands = Vec::new();
    for l in &g.latches {
        cands.push(vec![l.lit]);
        cands.push(vec![neg(l.lit)]);
    }
    let pair_n = g.latches.len().min(cfg.max_pair_latches);
    for i in 0..pair_n {
        for j in (i + 1)..pair_n {
            let li = g.latches[i].lit;
            let lj = g.latches[j].lit;
            cands.push(vec![li, lj]);
            cands.push(vec![neg(li), neg(lj)]);
            cands.push(vec![li, neg(lj)]);
            cands.push(vec![neg(li), lj]);
        }
    }
    stats.mined_candidates = cands.len();

    // 2. Nanosecond R_sim filtering eliminates false candidates without touching SAT.
    let (survivors, pruned) = bank.filter_candidates(cands);
    stats.rsim_pruned = pruned;

    // 3. 1-shot Houdini retains the exact maximal inductive subset of survivors.
    let retained = if survivors.is_empty() {
        Vec::new()
    } else {
        houdini(g, survivors, ctx_sat.clone(), ctx).unwrap_or_default()
    };
    stats.houdini_retained = retained.len();

    // Check if the mined inductive subset already certifies the property immediately!
    if !retained.is_empty() {
        let clauses: Vec<certify::Clause> = retained
            .iter()
            .map(|c| c.iter().map(|&l| neg(l)).collect())
            .collect();
        if certify::check(g, &clauses, &ctx_sat).is_ok() {
            return Ic3SimOutcome {
                verdict: Verdict::Safe,
                invariant_cubes: Some(retained),
                trace: None,
                stats,
            };
        }
    }

    // 4. Seed IC3 with the R_sim + Houdini proved frontier and close the proof.
    let Some(mut ic3) =
        Ic3::with_config_until(g, Box::new(ctx_sat.clone()), Config::default(), &|| {
            ctx.should_stop()
        })
    else {
        let reason = if ctx.should_stop() {
            ctx.stop_reason()
        } else {
            "ic3 init failed"
        };
        return Ic3SimOutcome {
            verdict: Verdict::Unknown {
                reason: reason.into(),
            },
            invariant_cubes: None,
            trace: None,
            stats,
        };
    };
    if !retained.is_empty() {
        ic3.assume_invariant(retained);
    }

    let mut inv_out = None;
    let mut trace_out = None;
    let verdict = match ic3.check(ctx) {
        Verdict::Safe => {
            if let Some(cubes) = ic3.invariant() {
                let clauses: Vec<certify::Clause> = cubes
                    .iter()
                    .map(|c| c.iter().map(|&l| neg(l)).collect())
                    .collect();
                if certify::check(g, &clauses, &ctx_sat).is_ok() {
                    inv_out = Some(cubes);
                    Verdict::Safe
                } else {
                    Verdict::Unknown {
                        reason: "ic3-sim invariant failed TCB check".into(),
                    }
                }
            } else {
                Verdict::Unknown {
                    reason: "ic3-sim produced no invariant".into(),
                }
            }
        }
        Verdict::Unsafe { depth } => {
            let d = depth.unwrap_or(0) as usize;
            if let Ok(tr) = certify::find_unsafe(g, d, &ctx_sat, &|| ctx.should_stop()) {
                if certify::replay_unsafe(g, d, &tr).is_ok() {
                    trace_out = Some(tr);
                    Verdict::Unsafe { depth }
                } else {
                    Verdict::Unknown {
                        reason: "CEX replay failed".into(),
                    }
                }
            } else {
                Verdict::Unknown {
                    reason: if ctx.should_stop() {
                        ctx.stop_reason().into()
                    } else {
                        "CEX reconstruction failed".into()
                    },
                }
            }
        }
        other => other,
    };

    Ic3SimOutcome {
        verdict,
        invariant_cubes: inv_out,
        trace: trace_out,
        stats,
    }
}

/// IC3 -> Fuzzer guidance: evaluate a 64-lane simulation state vector against exported
/// IC3 frontier obligation cubes and return `(best_lane, max_matched_literals)`.
pub fn frontier_guided_search(
    g: &Aig,
    frontier_cubes: &[Cube],
    cycles: usize,
    seed: u64,
) -> Option<(usize, usize)> {
    if frontier_cubes.is_empty() || cycles == 0 {
        return None;
    }
    let bank = RSimBank::populate(g, cycles, cycles, seed);
    let mut best: Option<(usize, usize)> = None;
    for (bi, block) in bank.blocks.iter().enumerate() {
        if block.valid_mask == 0 {
            continue;
        }
        for cube in frontier_cubes {
            let mut exact_mask = block.valid_mask;
            for &lit in cube {
                let Some(&li) = bank.latch_idx_of_var.get(&var(lit)) else {
                    exact_mask = 0;
                    break;
                };
                let w = block.words[li];
                exact_mask &= if is_neg(lit) { !w } else { w };
                if exact_mask == 0 {
                    break;
                }
            }
            if exact_mask != 0 {
                let matched = cube.len();
                if best.is_none_or(|(_, prev)| matched > prev) {
                    best = Some((bi, matched));
                }
            }
        }
    }
    best
}
