//! Orbit-projecting IC3 solver driver (`solve_orbit`).

use crate::automorphism::{
    discover_indexed_candidates, verify_automorphism, AigPermutation, AutomorphismAudit,
};
use crate::orbit::OrbitProjector;
use informal_aig::{neg, Aig};
use informal_bmc::certify;
use informal_bmc::ic3::{Config, Cube, Ic3};
use informal_engine::{RunContext, Verdict};
use informal_sat::Sat;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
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

/// Configuration for [`solve_orbit`].
#[derive(Debug, Clone)]
pub struct OrbitConfig {
    /// Maximum cubes generated per single cube's symmetry orbit.
    pub max_orbit_size: usize,
    /// Optional explicit candidate permutations (if empty, auto-discovered from indexed names).
    pub explicit_candidates: Vec<AigPermutation>,
}

impl Default for OrbitConfig {
    fn default() -> Self {
        Self {
            max_orbit_size: 256,
            explicit_candidates: Vec::new(),
        }
    }
}

/// Telemetry returned by [`solve_orbit`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrbitStats {
    /// Total candidate symmetry generators considered.
    pub candidate_generators: usize,
    /// Candidate generators formally verified as exact automorphisms.
    pub verified_generators: usize,
    /// Candidate generators rejected by [`verify_automorphism`].
    pub rejected_generators: usize,
    /// Representative-slot invariant cubes discovered before orbit projection.
    pub seed_cubes: usize,
    /// Total cubes obtained after projecting `seed_cubes` across the symmetry orbit.
    pub projected_seed_cubes: usize,
    /// Clause count of the final TCB-certified inductive invariant.
    pub final_invariant_clauses: usize,
}

/// Complete certified outcome of `Orbit-IC3`.
#[derive(Debug, Clone)]
pub struct OrbitOutcome {
    /// Certified safety or reachability verdict.
    pub verdict: Verdict,
    /// Certified inductive invariant cubes when `verdict` is [`Verdict::Safe`].
    pub invariant_cubes: Option<Vec<Cube>>,
    /// Replay-verified counterexample trace when `verdict` is [`Verdict::Unsafe`].
    pub trace: Option<certify::Trace>,
    /// Verified and rejected symmetry generator audit log.
    pub audit: AutomorphismAudit,
    /// Symmetry projection and certification telemetry.
    pub stats: OrbitStats,
}

/// Solve `g` using verified symmetry orbit projection into `Ic3`, followed by
/// full un-preprocessed TCB certification (`informal_bmc::certify::check`).
pub fn solve_orbit(
    g: &Aig,
    cfg: &OrbitConfig,
    make_sat: impl Fn() -> Box<dyn Sat> + Clone + 'static,
    ctx: &RunContext,
) -> OrbitOutcome {
    if ctx.should_stop() {
        return OrbitOutcome {
            verdict: Verdict::Unknown {
                reason: ctx.stop_reason().into(),
            },
            invariant_cubes: None,
            trace: None,
            audit: AutomorphismAudit {
                verified: Vec::new(),
                rejected: Vec::new(),
            },
            stats: OrbitStats::default(),
        };
    }
    let ctx_sat = wrap_sat_ctx(make_sat, ctx);
    let candidates = if cfg.explicit_candidates.is_empty() {
        discover_indexed_candidates(g)
    } else {
        cfg.explicit_candidates.clone()
    };

    let mut verified = Vec::new();
    let mut rejected = Vec::new();
    for cand in candidates {
        if ctx.should_stop() {
            return OrbitOutcome {
                verdict: Verdict::Unknown {
                    reason: ctx.stop_reason().into(),
                },
                invariant_cubes: None,
                trace: None,
                audit: AutomorphismAudit { verified, rejected },
                stats: OrbitStats::default(),
            };
        }
        match verify_automorphism(g, &cand, &ctx_sat) {
            Ok(()) => verified.push(cand),
            Err(reason) => rejected.push((cand.label, reason)),
        }
    }

    let mut stats = OrbitStats {
        candidate_generators: verified.len() + rejected.len(),
        verified_generators: verified.len(),
        rejected_generators: rejected.len(),
        ..Default::default()
    };
    let projector = OrbitProjector::new(verified.clone(), cfg.max_orbit_size);

    // Phase 1: When exact symmetries exist and the bad state is a multi-slot disjunction
    // (or multiple bad outputs), solve ONE representative slot first and project its
    // proved invariant orbit across ALL N slots in a single step!
    let mut projected_seeds: Vec<Cube> = Vec::new();
    if !projector.is_trivial() && g.bads.len() >= 2 && !ctx.should_stop() {
        let mut rep = g.clone();
        rep.bads = vec![g.bads[0]];
        if let Some(mut rep_ic3) =
            Ic3::with_config_until(&rep, Box::new(ctx_sat.clone()), Config::default(), &|| {
                ctx.should_stop()
            })
        {
            if rep_ic3.check(ctx) == Verdict::Safe {
                if let Some(rep_inv) = rep_ic3.invariant() {
                    stats.seed_cubes = rep_inv.len();
                    projected_seeds = projector.project_all(&rep_inv);
                    stats.projected_seed_cubes = projected_seeds.len();

                    // Fast path: check whether the projected orbit ALREADY closes the full N-slot AIG!
                    let clauses = cubes_to_clauses(&projected_seeds);
                    if certify::check(g, &clauses, &ctx_sat).is_ok() {
                        stats.final_invariant_clauses = clauses.len();
                        return OrbitOutcome {
                            verdict: Verdict::Safe,
                            invariant_cubes: Some(projected_seeds),
                            trace: None,
                            audit: AutomorphismAudit { verified, rejected },
                            stats,
                        };
                    }
                }
            }
        }
    }

    // Phase 2: Run full IC3 seeded with verified projected orbit cubes (deduplicated).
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
        return OrbitOutcome {
            verdict: Verdict::Unknown {
                reason: reason.into(),
            },
            invariant_cubes: None,
            trace: None,
            audit: AutomorphismAudit { verified, rejected },
            stats,
        };
    };

    if !projected_seeds.is_empty() && !ctx.should_stop() {
        // Houdini-filter projected seeds on full `g` just in case the representative bad
        // wasn't G-symmetric on its own, then inject into IC3 F_inf.
        if let Some(inductive) =
            informal_bmc::invariant::houdini(g, projected_seeds, ctx_sat.clone(), ctx)
        {
            if !inductive.is_empty() {
                ic3.assume_invariant(inductive);
            }
        }
    }

    let verdict = ic3.check(ctx);
    let mut final_inv = None;
    let mut final_trace = None;
    let checked_verdict = match verdict {
        Verdict::Safe => {
            if let Some(cubes) = ic3.invariant() {
                // Attempt symmetry orbit closure when verified generators exist,
                // falling back to deduplicated raw cubes if `max_orbit_size`
                // truncated an orbit and broke inductive closure.
                let dedup_cubes: Vec<Cube> = cubes
                    .into_iter()
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                let orbit_ok = if !projector.is_trivial() {
                    let projected = projector.project_all(&dedup_cubes);
                    let proj_clauses = cubes_to_clauses(&projected);
                    if certify::check(g, &proj_clauses, &ctx_sat).is_ok() {
                        stats.final_invariant_clauses = proj_clauses.len();
                        final_inv = Some(projected);
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if orbit_ok {
                    Verdict::Safe
                } else {
                    let clauses = cubes_to_clauses(&dedup_cubes);
                    if certify::check(g, &clauses, &ctx_sat).is_ok() {
                        stats.final_invariant_clauses = clauses.len();
                        final_inv = Some(dedup_cubes);
                        Verdict::Safe
                    } else {
                        Verdict::Unknown {
                            reason: "orbit invariant failed TCB check".into(),
                        }
                    }
                }
            } else {
                Verdict::Unknown {
                    reason: "ic3 returned no invariant".into(),
                }
            }
        }
        Verdict::Unsafe { depth } => {
            let d = depth.unwrap_or(0) as usize;
            if let Ok(trace) = certify::find_unsafe(g, d, &ctx_sat, &|| ctx.should_stop()) {
                if certify::replay_unsafe(g, d, &trace).is_ok() {
                    final_trace = Some(trace);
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

    OrbitOutcome {
        verdict: checked_verdict,
        invariant_cubes: final_inv,
        trace: final_trace,
        audit: AutomorphismAudit { verified, rejected },
        stats,
    }
}

fn cubes_to_clauses(cubes: &[Cube]) -> Vec<certify::Clause> {
    cubes
        .iter()
        .map(|c| c.iter().map(|&l| neg(l)).collect())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use informal_aig::Init;
    use std::time::Duration;

    #[test]
    fn solve_orbit_honors_parent_cancellation() {
        let mut g = Aig::new();
        let a = g.latch(Init::Zero);
        g.set_next(a, a);
        g.bads.push(a);

        let ctx = RunContext::new(Duration::from_secs(10));
        ctx.cancel.cancel();
        let out = solve_orbit(&g, &OrbitConfig::default(), informal_sat::best, &ctx);
        assert!(matches!(out.verdict, Verdict::Unknown { .. }));
    }
}
