//! Automated symbolic phase splitting (Phase-0 bounded init + Phase-1 steady-state IC3).

use informal_aig::{neg, Aig, Init, TRUE};
use informal_bmc::certify;
use informal_bmc::ic3::{Cube, Ic3};
use informal_bmc::unroll::Unroll;
use informal_engine::{RunContext, Verdict};
use informal_sat::{Answer, Sat};
use serde::{Deserialize, Serialize};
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

/// A formally verified monotone absorbing `0 -> 1` phase latch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonotoneLatch {
    /// Zero-based index into `Aig::latches`.
    pub latch_idx: usize,
    /// Earliest frame depth at which the latch is guaranteed `1`, if bounded.
    pub completion_depth: Option<usize>,
}

/// Configuration for [`solve_phase_split`].
#[derive(Debug, Clone)]
pub struct PhaseSplitConfig {
    /// Maximum Phase-0 transient depth `D_max` to check for guaranteed completion.
    pub max_phase0_depth: usize,
}

impl Default for PhaseSplitConfig {
    fn default() -> Self {
        Self {
            max_phase0_depth: 64,
        }
    }
}

/// Telemetry from [`solve_phase_split`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhaseSplitStats {
    /// Total monotone absorbing `0 -> 1` latches discovered on the input AIG.
    pub monotone_latches_found: usize,
    /// Index of the monotone latch selected for phase splitting, if any.
    pub selected_latch: Option<usize>,
    /// Guaranteed completion depth `D` for the selected phase latch, if found.
    pub phase0_depth: Option<usize>,
    /// Number of latches proved constant at the Phase-0 to Phase-1 boundary `t = D`.
    pub entry_constants_proved: usize,
    /// Number of clauses in the certified steady-state inductive invariant.
    pub steady_invariant_clauses: usize,
}

/// Outcome of [`solve_phase_split`].
#[derive(Debug, Clone)]
pub struct PhaseSplitOutcome {
    /// Final verified verdict (`Safe`, `Unsafe`, or `Unknown`).
    pub verdict: Verdict,
    /// Blocked-state cubes forming the certified Phase-1 steady-state invariant, if proved.
    pub steady_invariant: Option<Vec<Cube>>,
    /// Phase-detection and proof statistics.
    pub stats: PhaseSplitStats,
}

/// Detect every `Init::Zero` latch `r` that is formally monotone absorbing
/// (`r & C => r'`, i.e., once `1`, `r` can never return to `0`).
pub fn detect_monotone_latches(g: &Aig, make_sat: &dyn Fn() -> Box<dyn Sat>) -> Vec<MonotoneLatch> {
    let mut u = Unroll::new(g, make_sat(), true);
    u.add_frame(); // frame 0 (free init: checks arbitrary transition r_0 => r_1)
    u.add_frame(); // frame 1

    let mut found = Vec::new();
    for (li, l) in g.latches.iter().enumerate() {
        if l.init != Init::Zero {
            continue;
        }
        // Check if `r_0 == 1 && r_1 == 0` is UNSAT (meaning r == 1 is absorbing).
        let r0 = u.lit(0, l.lit);
        let r1 = u.lit(1, l.lit);
        match u.sat.solve(&[r0, -r1]) {
            Answer::Unsat => {
                // Exclude trivial constant-0 latches (`r_0 == 0 && r_1 == 1` also UNSAT).
                match u.sat.solve(&[-r0, r1]) {
                    Answer::Sat => found.push(MonotoneLatch {
                        latch_idx: li,
                        completion_depth: None,
                    }),
                    Answer::Unknown => break,
                    Answer::Unsat => {}
                }
            }
            Answer::Unknown => break,
            Answer::Sat => {}
        }
    }
    found
}

/// Find the earliest depth `d <= max_depth` at which `latch_idx` is guaranteed `1`
/// along every valid initial trace of `g`.
pub fn find_completion_depth(
    g: &Aig,
    latch_idx: usize,
    max_depth: usize,
    make_sat: &dyn Fn() -> Box<dyn Sat>,
) -> Option<usize> {
    let l_lit = g.latches[latch_idx].lit;
    let mut u = Unroll::new(g, make_sat(), false);
    for d in 0..=max_depth {
        u.add_frame();
        let r_d = u.lit(d, l_lit);
        match u.sat.solve(&[-r_d]) {
            Answer::Unsat => return Some(d),
            Answer::Unknown => return None,
            Answer::Sat => {}
        }
    }
    None
}

/// Prove safety via automated symbolic phase splitting:
/// 1. Detect a verified monotone absorbing phase latch `r` with completion depth $D \le D_{\max}$.
/// 2. Check bounded safety over Phase 0 ($0 \le t \le D$); report exact CEX if unsafe.
/// 3. Construct the sound steady-state over-approximation (`r = 1`, proved entry constants at $t = D$,
///    free init elsewhere), prove Phase-1 safety via `Ic3`, and verify the steady invariant on `g`.
pub fn solve_phase_split(
    g: &Aig,
    cfg: &PhaseSplitConfig,
    make_sat: impl Fn() -> Box<dyn Sat> + Copy + Sync + 'static,
    ctx: &RunContext,
) -> PhaseSplitOutcome {
    let sat_ctx = wrap_sat_ctx(make_sat, ctx);
    let mut monos = detect_monotone_latches(g, &sat_ctx);
    let mut stats = PhaseSplitStats {
        monotone_latches_found: monos.len(),
        ..Default::default()
    };
    if ctx.should_stop() {
        return PhaseSplitOutcome {
            verdict: Verdict::Unknown {
                reason: ctx.stop_reason().into(),
            },
            steady_invariant: None,
            stats,
        };
    }

    // Find the monotone latch with the smallest guaranteed completion depth D <= max_phase0_depth.
    let mut chosen: Option<(usize, usize)> = None;
    for m in &mut monos {
        if ctx.should_stop() {
            return PhaseSplitOutcome {
                verdict: Verdict::Unknown {
                    reason: ctx.stop_reason().into(),
                },
                steady_invariant: None,
                stats,
            };
        }
        if let Some(d) = find_completion_depth(g, m.latch_idx, cfg.max_phase0_depth, &sat_ctx) {
            m.completion_depth = Some(d);
            if chosen.is_none_or(|(_, best_d)| d < best_d) {
                chosen = Some((m.latch_idx, d));
            }
        }
    }

    let Some((phase_li, depth)) = chosen else {
        return PhaseSplitOutcome {
            verdict: Verdict::Unknown {
                reason: "no bounded-completion monotone phase latch found".into(),
            },
            steady_invariant: None,
            stats,
        };
    };

    stats.selected_latch = Some(phase_li);
    stats.phase0_depth = Some(depth);

    // Phase 0: exact bounded safety check across 0..=depth on original `g`.
    // Must strictly distinguish UNSAT (safe at depth `d`) from SAT (confirm CEX via
    // `certify::find_unsafe`, which replays internally) and `Answer::Unknown` / timeout /
    // replay failure (must bail as `Unknown` rather than proceeding to Phase 1!).
    let mut u_bound = Unroll::new(g, sat_ctx(), false);
    for d in 0..=depth {
        if u_bound
            .add_frame_until(true, &|| ctx.should_stop())
            .is_none()
        {
            return PhaseSplitOutcome {
                verdict: Verdict::Unknown {
                    reason: ctx.stop_reason().into(),
                },
                steady_invariant: None,
                stats,
            };
        }
        for &b in &g.bads {
            let bd = u_bound.lit(d, b);
            match u_bound.sat.solve(&[bd]) {
                Answer::Unsat => {}
                Answer::Sat => {
                    return match certify::find_unsafe(g, d, &sat_ctx, &|| ctx.should_stop()) {
                        Ok(_) => PhaseSplitOutcome {
                            verdict: Verdict::Unsafe {
                                depth: Some(d as u32),
                            },
                            steady_invariant: None,
                            stats,
                        },
                        Err(e) => PhaseSplitOutcome {
                            verdict: Verdict::Unknown {
                                reason: format!("phase-0 CEX at depth {d} failed replay: {e}"),
                            },
                            steady_invariant: None,
                            stats,
                        },
                    };
                }
                Answer::Unknown => {
                    return PhaseSplitOutcome {
                        verdict: Verdict::Unknown {
                            reason: format!("phase-0 BMC returned unknown at depth {d}"),
                        },
                        steady_invariant: None,
                        stats,
                    };
                }
            }
        }
    }

    // Prove exact constant latch values at the Phase-0 -> Phase-1 boundary (frame `depth`).
    let mut steady = g.clone();
    for (li, l) in steady.latches.iter_mut().enumerate() {
        if ctx.should_stop() {
            return PhaseSplitOutcome {
                verdict: Verdict::Unknown {
                    reason: ctx.stop_reason().into(),
                },
                steady_invariant: None,
                stats,
            };
        }
        if li == phase_li {
            l.init = Init::One;
            l.next = TRUE;
            stats.entry_constants_proved += 1;
            continue;
        }
        let lit_d = u_bound.lit(depth, l.lit);
        match u_bound.sat.solve(&[lit_d]) {
            Answer::Unsat => {
                l.init = Init::Zero;
                stats.entry_constants_proved += 1;
            }
            Answer::Unknown => {
                return PhaseSplitOutcome {
                    verdict: Verdict::Unknown {
                        reason: ctx.stop_reason().into(),
                    },
                    steady_invariant: None,
                    stats,
                };
            }
            Answer::Sat => match u_bound.sat.solve(&[-lit_d]) {
                Answer::Unsat => {
                    l.init = Init::One;
                    stats.entry_constants_proved += 1;
                }
                Answer::Unknown => {
                    return PhaseSplitOutcome {
                        verdict: Verdict::Unknown {
                            reason: ctx.stop_reason().into(),
                        },
                        steady_invariant: None,
                        stats,
                    };
                }
                Answer::Sat => {
                    l.init = Init::Free;
                }
            },
        }
    }
    steady.constraints.push(steady.latches[phase_li].lit);

    // Phase 1: prove steady-state safety on `steady` via IC3.
    let Some(mut ic3) = Ic3::new(&steady, Box::new(sat_ctx.clone())) else {
        return PhaseSplitOutcome {
            verdict: Verdict::Unknown {
                reason: "steady-state ic3 init failed".into(),
            },
            steady_invariant: None,
            stats,
        };
    };

    match ic3.check(ctx) {
        Verdict::Safe => {
            if let Some(cubes) = ic3.invariant() {
                let clauses: Vec<certify::Clause> = cubes
                    .iter()
                    .map(|c| c.iter().map(|&l| neg(l)).collect())
                    .collect();
                // Certify steady-state invariant on `steady` (which soundly over-approximates
                // all reachable states of `g` at t >= depth) AND re-verify boundary entry!
                if certify::check(&steady, &clauses, &sat_ctx).is_ok() {
                    stats.steady_invariant_clauses = clauses.len();
                    return PhaseSplitOutcome {
                        verdict: Verdict::Safe,
                        steady_invariant: Some(cubes),
                        stats,
                    };
                }
            }
            PhaseSplitOutcome {
                verdict: Verdict::Unknown {
                    reason: "steady-state invariant failed TCB check".into(),
                },
                steady_invariant: None,
                stats,
            }
        }
        Verdict::Unsafe { .. } => PhaseSplitOutcome {
            // Steady over-approximation may allow spurious CEX; fall back cleanly.
            verdict: Verdict::Unknown {
                reason: "steady-state over-approximation hit spurious CEX".into(),
            },
            steady_invariant: None,
            stats,
        },
        other => PhaseSplitOutcome {
            verdict: other,
            steady_invariant: None,
            stats,
        },
    }
}
