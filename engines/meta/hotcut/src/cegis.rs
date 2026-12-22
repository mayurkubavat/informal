//! Template-guided helper-invariant CEGIS synthesis over hot-cut latches,
//! zero-side-effect inductive soundness verification, and IC3 lemma injection.

use crate::hotcut::{rank_hot_cut, HotLatch};
use informal_aig::{is_neg, var, Aig, Lit};
use informal_bmc::certify::{self, Clause};
use informal_bmc::ic3::Ic3;
use informal_bmc::invariant::houdini;
use informal_bmc::unroll::Unroll;
use informal_engine::{RunContext, Verdict};
use informal_sat::{Answer, Sat};
use serde::Serialize;
use std::time::Instant;

fn wrap_sat_ctx<F>(
    make_sat: F,
    ctx: &RunContext,
) -> impl Fn() -> Box<dyn Sat> + Clone + Sync + 'static
where
    F: Fn() -> Box<dyn Sat> + Copy + Sync + 'static,
{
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

/// A synthesized and independently verified inductive helper invariant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HelperLemma {
    /// Blocked state cube `c` (IC3 representation: invariant is `!c`).
    pub cube: Vec<Lit>,
    /// Equivalent invariant clause `!c` (disjunction of negated cube literals).
    pub clause: Vec<Lit>,
    /// Human-readable SVA-like description over canonical latch names.
    pub description: String,
    /// True iff independently proved inductive (init + 1-step consecution).
    pub certified: bool,
}

/// Outcome of [`prove_with_hotcut`].
#[derive(Debug, Clone, Serialize)]
pub struct HotCutProofResult {
    /// Final verdict produced by helper-seeded IC3.
    pub verdict: Verdict,
    /// Top-ranked latches selected as the hot-cut seed set.
    pub hot_cut: Vec<HotLatch>,
    /// Certified inductive helper lemmas synthesized over `hot_cut`.
    pub helpers: Vec<HelperLemma>,
    /// True iff the final verdict passed independent TCB certification.
    pub certified: bool,
}

/// Generate candidate blocked cubes (`const`, `mutex`, `implies`, `at-least-one`)
/// over the latches in `hot_cut`.
pub fn generate_candidates(hot_cut: &[HotLatch]) -> Vec<Vec<Lit>> {
    let mut cands = Vec::new();
    // 1. Unit cubes: latch always 0 (block [l]) or always 1 (block [l^1]).
    for h in hot_cut {
        cands.push(vec![h.latch_lit]);
        cands.push(vec![h.latch_lit ^ 1]);
    }
    // 2. Pairwise 2-literal cubes: mutex, implications, and disjunctions.
    for i in 0..hot_cut.len() {
        for j in (i + 1)..hot_cut.len() {
            let a = hot_cut[i].latch_lit;
            let b = hot_cut[j].latch_lit;
            cands.push(vec![a, b]); // !(a && b)  [mutex]
            cands.push(vec![a, b ^ 1]); // a -> b
            cands.push(vec![a ^ 1, b]); // b -> a
            cands.push(vec![a ^ 1, b ^ 1]); // a || b
        }
    }
    cands
}

/// Independently verify that a set of blocked state cubes is jointly inductive
/// on `g` (Init: no initial state satisfies any cube; Consecution: from any
/// state blocking all cubes, no transition reaches a state satisfying any cube).
pub fn verify_inductive_cubes(
    g: &Aig,
    cubes: &[Vec<Lit>],
    make_sat: &(dyn Fn() -> Box<dyn Sat> + Sync),
) -> bool {
    if cubes.is_empty() {
        return true;
    }

    // 1. Init check: every cube must be UNSAT in frame 0 (free_init = false).
    {
        let mut u = Unroll::new(g, make_sat(), false);
        u.add_frame();
        for cube in cubes {
            let assume: Vec<i32> = cube.iter().map(|&l| u.lit(0, l)).collect();
            if u.sat.solve(&assume) != Answer::Unsat {
                return false;
            }
        }
    }

    // 2. Consecution check: block all cubes in frame 0 (free_init = true),
    //    check every cube is UNSAT in frame 1.
    {
        let mut u = Unroll::new(g, make_sat(), true);
        u.add_frame();
        u.add_frame();
        for cube in cubes {
            u.block_cube(0, cube);
        }
        for cube in cubes {
            let assume: Vec<i32> = cube.iter().map(|&l| u.lit(1, l)).collect();
            if u.sat.solve(&assume) != Answer::Unsat {
                return false;
            }
        }
    }

    true
}

fn describe_cube(g: &Aig, cube: &[Lit]) -> String {
    let name_of = |l: Lit| -> String {
        let v = var(l);
        g.names.get(&v).cloned().unwrap_or_else(|| format!("v{v}"))
    };
    match cube {
        [a] => {
            let n = name_of(*a);
            if is_neg(*a) {
                format!("{n} == 1")
            } else {
                format!("{n} == 0")
            }
        }
        [a, b] => {
            let na = name_of(*a);
            let nb = name_of(*b);
            match (is_neg(*a), is_neg(*b)) {
                (false, false) => format!("!({na} && {nb})"),
                (false, true) => format!("{na} -> {nb}"),
                (true, false) => format!("{nb} -> {na}"),
                (true, true) => format!("{na} || {nb}"),
            }
        }
        _ => {
            let terms: Vec<String> = cube
                .iter()
                .map(|&l| {
                    let n = name_of(l);
                    if is_neg(l) {
                        format!("!{n}")
                    } else {
                        n
                    }
                })
                .collect();
            format!("!({})", terms.join(" && "))
        }
    }
}

/// Synthesize and independently certify inductive helper lemmas over `hot_cut`
/// latches without mutating `g`.
pub fn synthesize_helpers<F>(
    g: &Aig,
    hot_cut: &[HotLatch],
    make_sat: F,
    ctx: &RunContext,
) -> Vec<HelperLemma>
where
    F: Fn() -> Box<dyn Sat> + Copy + Sync + 'static,
{
    if ctx.should_stop() {
        return Vec::new();
    }
    let candidates = generate_candidates(hot_cut);
    if candidates.is_empty() {
        return Vec::new();
    }
    let sat_ctx = wrap_sat_ctx(make_sat, ctx);
    let Some(inductive_cubes) = houdini(g, candidates, sat_ctx.clone(), ctx) else {
        return Vec::new();
    };
    if ctx.should_stop()
        || inductive_cubes.is_empty()
        || !verify_inductive_cubes(g, &inductive_cubes, &sat_ctx)
    {
        return Vec::new();
    }

    inductive_cubes
        .into_iter()
        .map(|cube| {
            let clause: Vec<Lit> = cube.iter().map(|&l| l ^ 1).collect();
            let description = describe_cube(g, &cube);
            HelperLemma {
                cube,
                clause,
                description,
                certified: true,
            }
        })
        .collect()
}

/// Full HotCut CEGIS flow: rank hot-cut latches from `seed_cubes`, synthesize
/// certified inductive helper lemmas, seed `Ic3::assume_invariant`, prove, and
/// independently certify the final `Safe` verdict.
pub fn prove_with_hotcut<F>(
    g: &Aig,
    seed_cubes: &[Vec<Lit>],
    top_k: usize,
    make_sat: F,
    ctx: &RunContext,
) -> HotCutProofResult
where
    F: Fn() -> Box<dyn Sat> + Copy + Sync + 'static,
{
    let hot_cut = rank_hot_cut(g, seed_cubes, top_k);
    let helpers = synthesize_helpers(g, &hot_cut, make_sat, ctx);
    if ctx.should_stop() {
        return HotCutProofResult {
            verdict: Verdict::Unknown {
                reason: ctx.stop_reason().into(),
            },
            hot_cut,
            helpers,
            certified: false,
        };
    }

    let sat_ctx = wrap_sat_ctx(make_sat, ctx);
    let Some(mut ic3) = Ic3::new(g, Box::new(sat_ctx.clone())) else {
        return HotCutProofResult {
            verdict: Verdict::Unknown {
                reason: "IC3 does not support Init::Expr latches on this AIG".into(),
            },
            hot_cut,
            helpers,
            certified: false,
        };
    };
    let helper_cubes: Vec<Vec<Lit>> = helpers.iter().map(|h| h.cube.clone()).collect();
    if !helper_cubes.is_empty() {
        ic3.assume_invariant(helper_cubes);
    }

    let raw_verdict = ic3.check(ctx);
    let certified = match &raw_verdict {
        Verdict::Safe => match ic3.invariant() {
            Some(cubes) => {
                let clauses: Vec<Clause> = cubes
                    .into_iter()
                    .map(|c| c.into_iter().map(|l| l ^ 1).collect())
                    .collect();
                certify::check(g, &clauses, &sat_ctx).is_ok()
            }
            None => false,
        },
        Verdict::Unsafe { depth: Some(d) } => {
            certify::find_unsafe(g, *d as usize, &sat_ctx, &|| ctx.should_stop()).is_ok()
        }
        _ => false,
    };
    let verdict = if certified {
        raw_verdict
    } else {
        match raw_verdict {
            Verdict::Unknown { reason } => Verdict::Unknown { reason },
            Verdict::Safe => Verdict::Unknown {
                reason: "hotcut SAFE verdict failed TCB certification".into(),
            },
            Verdict::Unsafe { .. } => Verdict::Unknown {
                reason: "hotcut UNSAFE verdict failed TCB certification".into(),
            },
        }
    };

    HotCutProofResult {
        verdict,
        hot_cut,
        helpers,
        certified,
    }
}
