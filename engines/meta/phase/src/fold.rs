//! Generalized period-p phase folding (`p >= 2`) and unfolded p-step verification.

use informal_aig::{is_neg, neg, var, Aig, Init, Lit, Node, FALSE, TRUE};
use informal_bmc::certify;
use informal_bmc::ic3::{Cube, Ic3};
use informal_bmc::unroll::Unroll;
use informal_engine::{RunContext, Verdict};
use informal_sat::{Answer, Sat};

/// Result of running period-p folded IC3 + unfolded p-step verification.
#[derive(Debug, Clone)]
pub struct PeriodFoldOutcome {
    /// Macro-step folding period `p >= 2`.
    pub period: usize,
    /// Independently verified verdict on the original unfolded AIG.
    pub verdict: Verdict,
    /// Number of clauses in the verified p-step inductive invariant (0 if not `Safe`).
    pub invariant_clauses: usize,
}

/// Compose `period` consecutive transition steps (`period >= 2`) of `g` into a single
/// macro-step [`Aig`] preserving original latch numbering (`0..g.latches.len()`).
///
/// - Primary inputs are replicated `period` times (one copy per substep `0..period`).
/// - Any [`Init::Expr`] latch initializer is remapped through substep-0 nodes in `out`.
/// - When `g` has constraints, a dead-end-safe `prefix_ok` latch (`Init::One`, appended at
///   index `g.latches.len()`) tracks whether all constraints held across prior macro-steps.
///   Substep `k`'s bad output is guarded ONLY by `prefix_ok & C(0..=k)` (never future
///   constraints `C(k+1..period)`), so dead-end constraints in later substeps cannot mask
///   real bugs at substep `k`.
pub fn fold_p_steps(g: &Aig, period: usize) -> Aig {
    assert!(period >= 2, "period must be >= 2");
    let mut out = Aig::new();

    // 1. Allocate original latches in identical order; defer `Init::Expr` until step-0
    //    node mapping is populated so literal IDs are remapped into `out`.
    let mut cur_latches: Vec<Lit> = Vec::with_capacity(g.latches.len());
    for l in &g.latches {
        let placeholder_init = match l.init {
            Init::Expr(_) => Init::Free,
            other => other,
        };
        let nl = out.latch(placeholder_init);
        if let Some(name) = g.names.get(&var(l.lit)) {
            out.names.insert(var(nl), name.clone());
        }
        cur_latches.push(nl);
    }
    let init_latches = cur_latches.clone();

    // Dead-end-safe constraint accumulator latch: stays `1` iff all prior macro-steps
    // satisfied every substep constraint `C(0..period)`. Avoids asserting future substep
    // constraints `C(k+1..period)` as global constraints on `out`.
    let prior_ok_latch = if g.constraints.is_empty() {
        None
    } else {
        Some(out.latch(Init::One))
    };

    let mut macro_bad: Lit = FALSE;
    let mut prefix_ok: Lit = prior_ok_latch.unwrap_or(TRUE);

    // 2. Unroll `period` substeps symbolically inside `out`.
    for step in 0..period {
        let mut map = vec![FALSE; g.nodes.len()];
        map[0] = FALSE;

        // Fresh inputs for this substep.
        let mut inp_idx = 0usize;
        let mut latch_idx = 0usize;
        for (v, node) in g.nodes.iter().enumerate().skip(1) {
            let lit = match *node {
                Node::Const => FALSE,
                Node::Input => {
                    let il = out.input();
                    if let Some(name) = g.names.get(&(v as u32)) {
                        out.names.insert(var(il), format!("{name}__p{step}"));
                    }
                    inp_idx += 1;
                    il
                }
                Node::Latch => {
                    let ll = cur_latches[latch_idx];
                    latch_idx += 1;
                    ll
                }
                Node::And(a, b) => {
                    let ma = map_lit(&map, a);
                    let mb = map_lit(&map, b);
                    out.and(ma, mb)
                }
            };
            map[v] = lit;
        }
        debug_assert_eq!(inp_idx, g.inputs.len());
        debug_assert_eq!(latch_idx, g.latches.len());

        // Remap `Init::Expr` literals once step-0 node table is populated.
        if step == 0 {
            for (li, l) in g.latches.iter().enumerate() {
                if let Init::Expr(expr) = l.init {
                    out.set_init(init_latches[li], Init::Expr(map_lit(&map, expr)));
                }
            }
        }

        // Conjoin this substep's constraints into the running prefix guard `C(0..=step)`.
        let mut step_c = TRUE;
        for &c in &g.constraints {
            let mc = map_lit(&map, c);
            step_c = out.and(step_c, mc);
        }
        prefix_ok = out.and(prefix_ok, step_c);

        // Disjoin this substep's bad outputs guarded ONLY by `prior_ok & C(0..=step)`.
        for &b in &g.bads {
            let mb = map_lit(&map, b);
            let guarded = out.and(prefix_ok, mb);
            macro_bad = out.or(macro_bad, guarded);
        }

        // Advance symbolic latch state to the next substep.
        cur_latches = g.latches.iter().map(|l| map_lit(&map, l.next)).collect();
    }

    for (li, &nl) in init_latches.iter().enumerate() {
        out.set_next(nl, cur_latches[li]);
    }
    if let Some(ok_l) = prior_ok_latch {
        out.set_next(ok_l, prefix_ok);
    }
    out.bads = vec![macro_bad];
    out
}

#[inline]
fn map_lit(map: &[Lit], lit: Lit) -> Lit {
    if lit <= TRUE {
        return lit;
    }
    let base = map[var(lit) as usize];
    if is_neg(lit) {
        neg(base)
    } else {
        base
    }
}

/// Independently verify a `period`-step inductive invariant `clauses` (over `orig`'s
/// latch literals) directly on the **original unfolded** AIG `orig`:
/// 1. Initiation: `init(s_0) => clauses(s_0)`
/// 2. Substep safety: for every `k in 0..period`, `clauses(s_0) & T^k & C(0..=k) => !bad(s_k)`
/// 3. Consecution: `clauses(s_0) & T^period & C(0..period) => clauses(s_period)`
pub fn verify_p_step_invariant(
    orig: &Aig,
    period: usize,
    clauses: &[certify::Clause],
    make_sat: &dyn Fn() -> Box<dyn Sat>,
) -> Result<(), String> {
    if period < 2 {
        return Err("period must be >= 2".into());
    }

    // 1. Initiation check at frame 0 (free_init = false -> enforce initial state).
    {
        let mut u = Unroll::new(orig, make_sat(), false);
        u.add_frame();
        for (ci, cl) in clauses.iter().enumerate() {
            let neg_cl: Vec<i32> = cl.iter().map(|&l| -u.lit(0, l)).collect();
            if u.sat.solve(&neg_cl) != Answer::Unsat {
                return Err(format!("p-step initiation failed on clause {ci}"));
            }
        }
    }

    // 2. Unroll frames incrementally with `free_init = true` assuming `clauses` at frame 0.
    //    Checking substep `k` BEFORE adding frames `k+1..=period` ensures ONLY `C(0..=k)`
    //    are asserted, so dead-end constraints in later substeps cannot mask bugs at `k`.
    let mut u = Unroll::new(orig, make_sat(), true);
    u.add_frame_with(true);
    for cl in clauses {
        let c0: Vec<i32> = cl.iter().map(|&l| u.lit(0, l)).collect();
        u.sat.add_clause(&c0);
    }

    // 2a. Safety across every substep k in 0..period (with only C(0..=k) asserted).
    for k in 0..period {
        if k > 0 {
            u.add_frame_with(true);
        }
        for (bi, &b) in orig.bads.iter().enumerate() {
            let bk = u.lit(k, b);
            if u.sat.solve(&[bk]) != Answer::Unsat {
                return Err(format!(
                    "p-step safety failed at substep {k} for bad output {bi}"
                ));
            }
        }
    }

    // 2b. Consecution from frame 0 to frame `period` under `C(0..period)` (do NOT assert
    //     `C(period)`, which could mask dead-end transitions into frame `period`).
    u.add_frame_with(false);
    for (ci, cl) in clauses.iter().enumerate() {
        let neg_cp: Vec<i32> = cl.iter().map(|&l| -u.lit(period, l)).collect();
        if u.sat.solve(&neg_cp) != Answer::Unsat {
            return Err(format!("p-step consecution failed on clause {ci}"));
        }
    }

    Ok(())
}

/// Fold `g` by `period`, solve the macro-step model with `Ic3`, and verify the
/// resulting `period`-step invariant directly on the original unfolded `g`.
pub fn solve_period_p(
    g: &Aig,
    period: usize,
    make_sat: impl Fn() -> Box<dyn Sat> + Copy + Sync + 'static,
    ctx: &RunContext,
) -> PeriodFoldOutcome {
    let folded = fold_p_steps(g, period);
    let Some(mut ic3) = Ic3::new(&folded, Box::new(make_sat)) else {
        return PeriodFoldOutcome {
            period,
            verdict: Verdict::Unknown {
                reason: "folded ic3 init failed".into(),
            },
            invariant_clauses: 0,
        };
    };

    match ic3.check(ctx) {
        Verdict::Safe => {
            if let Some(cubes) = ic3.invariant() {
                // Map folded latch literals back to `g`'s latch literals by identical latch index.
                let clauses = remap_folded_cubes_to_orig(&folded, g, &cubes);
                if verify_p_step_invariant(g, period, &clauses, &make_sat).is_ok() {
                    return PeriodFoldOutcome {
                        period,
                        verdict: Verdict::Safe,
                        invariant_clauses: clauses.len(),
                    };
                }
            }
            PeriodFoldOutcome {
                period,
                verdict: Verdict::Unknown {
                    reason: "p-step invariant failed unfolded verification".into(),
                },
                invariant_clauses: 0,
            }
        }
        Verdict::Unsafe { depth } => {
            // Confirm concrete CEX on original unfolded AIG within `(depth + 1) * period`.
            // `certify::find_unsafe` already replays and validates the trace internally.
            let max_d = (depth.unwrap_or(0) as usize + 1) * period;
            for d in 0..=max_d {
                if certify::find_unsafe(g, d, &make_sat, &|| ctx.should_stop()).is_ok() {
                    return PeriodFoldOutcome {
                        period,
                        verdict: Verdict::Unsafe {
                            depth: Some(d as u32),
                        },
                        invariant_clauses: 0,
                    };
                }
            }
            PeriodFoldOutcome {
                period,
                verdict: Verdict::Unknown {
                    reason: "folded CEX failed unfolded replay".into(),
                },
                invariant_clauses: 0,
            }
        }
        other => PeriodFoldOutcome {
            period,
            verdict: other,
            invariant_clauses: 0,
        },
    }
}

/// Map folded IC3 blocked cubes back to invariant clauses over `orig`'s latches.
///
/// When `folded` carries an extra dead-end-safe `prior_ok` latch at index `orig.latches.len()`,
/// substitute `prior_ok = 1` into every clause `!cube`:
/// - A cube containing `!prior_ok` makes `!cube` contain `prior_ok = 1` (tautology -> drop).
/// - A cube containing `prior_ok` makes `!cube` contain `!prior_ok = 0` (drop literal from cube).
fn remap_folded_cubes_to_orig(folded: &Aig, orig: &Aig, cubes: &[Cube]) -> Vec<certify::Clause> {
    let mut folded_var_to_orig_lit = std::collections::HashMap::new();
    for (i, orig_l) in orig.latches.iter().enumerate() {
        folded_var_to_orig_lit.insert(var(folded.latches[i].lit), orig_l.lit);
    }
    let ok_var = folded.latches.get(orig.latches.len()).map(|l| var(l.lit));

    let mut clauses = Vec::with_capacity(cubes.len());
    for cube in cubes {
        let mut clause = Vec::with_capacity(cube.len());
        let mut tautology = false;
        for &l in cube {
            let v = var(l);
            if Some(v) == ok_var {
                if is_neg(l) {
                    // Clause contains `prior_ok`; under `prior_ok = 1` the clause is trivially true.
                    tautology = true;
                    break;
                }
                // Clause contains `!prior_ok`; under `prior_ok = 1` this literal is false, drop it.
                continue;
            }
            if let Some(&orig_pos) = folded_var_to_orig_lit.get(&v) {
                // Cube literal `l` becomes clause literal `!l`.
                clause.push(if is_neg(l) { orig_pos } else { neg(orig_pos) });
            }
        }
        if !tautology {
            clauses.push(clause);
        }
    }
    clauses
}
