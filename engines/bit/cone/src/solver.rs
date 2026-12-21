//! COI-clustered multi-property reachability driver with shared inductive frontier.

use crate::cluster::{cluster_targets, ConeCluster};
use crate::sim::sim_sweep_cluster;
use informal_aig::{Aig, Lit};
use informal_bmc::certify;
use informal_bmc::ic3::{Config, Cube, Ic3};
use informal_engine::{RunContext, Verdict};
use informal_sat::Sat;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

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

/// Configuration for [`solve_multi_target`].
#[derive(Debug, Clone)]
pub struct ConeConfig {
    /// Minimum Jaccard COI overlap (`0.0..=1.0`) to merge targets into one cluster.
    pub min_jaccard: f64,
    /// Maximum targets per COI cluster.
    pub max_cluster_size: usize,
    /// Number of 64-lane bit-parallel simulation cycles in Phase 0.
    pub sim_cycles: usize,
    /// Deterministic PRNG seed for Phase-0 simulation.
    pub sim_seed: u64,
    /// Per-target timeout budget inside Phase-1 IC3.
    pub per_target_timeout: Duration,
}

impl Default for ConeConfig {
    fn default() -> Self {
        Self {
            min_jaccard: 0.7,
            max_cluster_size: 64,
            sim_cycles: 128,
            sim_seed: 0xC0DE_1C30,
            per_target_timeout: Duration::from_secs(30),
        }
    }
}

/// Verified status of one target in `Aig::bads`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum TargetStatus {
    /// Target `bad` is reachable (witnessed at `depth`, verified on the un-preprocessed AIG).
    Reachable {
        /// Verified counterexample depth.
        depth: usize,
        /// `true` when Phase-0 simulation discovered the hit before IC3.
        via_sim: bool,
    },
    /// Target `bad` is unreachable (inductive invariant verified by `informal_bmc::certify::check`).
    Unreachable {
        /// Number of certified invariant clauses.
        invariant_clauses: usize,
    },
    /// Solver did not close within budget.
    Unknown {
        /// Human-readable abort/stop reason.
        reason: String,
    },
}

/// Result record for a single target index in `Aig::bads`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetResult {
    /// Index into `Aig::bads`.
    pub target_idx: usize,
    /// Index into [`ConeOutcome::clusters`].
    pub cluster_idx: usize,
    /// Certified status of this target.
    pub outcome: TargetStatus,
}

/// Aggregate result of running `Cone-IC3` on a multi-target AIG.
#[derive(Debug, Clone)]
pub struct ConeOutcome {
    /// COI clusters built for `Aig::bads`.
    pub clusters: Vec<ConeCluster>,
    /// Number of targets retired by Phase-0 simulation + bounded SAT confirmation.
    pub sim_retired: usize,
    /// Cumulative shared inductive cubes seeded into sibling targets' IC3 runs.
    pub shared_lemmas_reused: usize,
    /// Per-target results sorted by `target_idx`.
    pub results: Vec<TargetResult>,
}

fn single_target_aig(g: &Aig, bad: Lit) -> Aig {
    let mut sub = g.clone();
    sub.bads = vec![bad];
    sub
}

fn cubes_to_clauses(cubes: &[Cube]) -> Vec<certify::Clause> {
    cubes
        .iter()
        .map(|c| c.iter().map(|&l| informal_aig::neg(l)).collect())
        .collect()
}

/// Solve all `g.bads` targets using COI clustering, Phase-0 64-lane sim sweep, and
/// Phase-1 shared-invariant IC3 with per-target TCB verification.
pub fn solve_multi_target(
    g: &Aig,
    cfg: &ConeConfig,
    make_sat: impl Fn() -> Box<dyn Sat> + Clone + 'static,
    ctx: &RunContext,
) -> ConeOutcome {
    let clusters = cluster_targets(g, cfg.min_jaccard, cfg.max_cluster_size);
    let mut results = Vec::with_capacity(g.bads.len());
    let mut sim_retired = 0usize;
    let mut shared_lemmas_reused = 0usize;
    let parent_sat = wrap_sat_ctx(make_sat.clone(), ctx);

    for (cluster_idx, cluster) in clusters.iter().enumerate() {
        if ctx.should_stop() {
            for &tid in &cluster.targets {
                results.push(TargetResult {
                    target_idx: tid,
                    cluster_idx,
                    outcome: TargetStatus::Unknown {
                        reason: ctx.stop_reason().into(),
                    },
                });
            }
            continue;
        }

        // Phase 0: 64-lane bit-parallel simulation across all cluster targets at once.
        let sim_hits = sim_sweep_cluster(g, &cluster.targets, cfg.sim_cycles, cfg.sim_seed);

        // Cluster-shared proved inductive cubes (sound across all targets sharing (I, T, C)).
        let mut shared_set: BTreeSet<Cube> = BTreeSet::new();
        let mut shared_cubes: Vec<Cube> = Vec::new();

        for &tid in &cluster.targets {
            let sub = single_target_aig(g, g.bads[tid]);
            if let Some(&hit_depth) = sim_hits.get(&tid) {
                // Confirm sim hit with exact bounded SAT witness on the un-preprocessed model.
                if let Ok(trace) =
                    certify::find_unsafe(&sub, hit_depth, &parent_sat, &|| ctx.should_stop())
                {
                    if certify::replay_unsafe(&sub, hit_depth, &trace).is_ok() {
                        sim_retired += 1;
                        results.push(TargetResult {
                            target_idx: tid,
                            cluster_idx,
                            outcome: TargetStatus::Reachable {
                                depth: hit_depth,
                                via_sim: true,
                            },
                        });
                        continue;
                    }
                }
            }

            if ctx.should_stop() {
                results.push(TargetResult {
                    target_idx: tid,
                    cluster_idx,
                    outcome: TargetStatus::Unknown {
                        reason: ctx.stop_reason().into(),
                    },
                });
                continue;
            }

            // Phase 1: IC3 seeded with every inductive cube proved by earlier sibling targets.
            // Preserve parent `cancel` token and clamp deadline to parent `ctx.deadline`.
            let mut target_ctx = ctx.clone();
            target_ctx.deadline = ctx.deadline.min(Instant::now() + cfg.per_target_timeout);
            let target_sat = wrap_sat_ctx(make_sat.clone(), &target_ctx);
            let Some(mut ic3) = Ic3::with_config_until(
                &sub,
                Box::new(target_sat.clone()),
                Config::default(),
                &|| target_ctx.should_stop(),
            ) else {
                let reason = if target_ctx.should_stop() {
                    target_ctx.stop_reason()
                } else {
                    "ic3 init failed"
                };
                results.push(TargetResult {
                    target_idx: tid,
                    cluster_idx,
                    outcome: TargetStatus::Unknown {
                        reason: reason.into(),
                    },
                });
                continue;
            };
            if !shared_cubes.is_empty() {
                shared_lemmas_reused += shared_cubes.len();
                ic3.assume_invariant(shared_cubes.clone());
            }

            let outcome = match ic3.check(&target_ctx) {
                Verdict::Safe => {
                    if let Some(inv_cubes) = ic3.invariant() {
                        let clauses = cubes_to_clauses(&inv_cubes);
                        if certify::check(&sub, &clauses, &target_sat).is_ok() {
                            // Harvest newly proved inductive cubes into the shared cluster frontier.
                            for mut cube in inv_cubes {
                                cube.sort_unstable();
                                if shared_set.insert(cube.clone()) {
                                    shared_cubes.push(cube);
                                }
                            }
                            TargetStatus::Unreachable {
                                invariant_clauses: clauses.len(),
                            }
                        } else {
                            TargetStatus::Unknown {
                                reason: "invariant failed TCB check".into(),
                            }
                        }
                    } else {
                        TargetStatus::Unknown {
                            reason: "no invariant returned".into(),
                        }
                    }
                }
                Verdict::Unsafe { depth } => {
                    let d = depth.unwrap_or(0) as usize;
                    if let Ok(trace) =
                        certify::find_unsafe(&sub, d, &target_sat, &|| target_ctx.should_stop())
                    {
                        if certify::replay_unsafe(&sub, d, &trace).is_ok() {
                            TargetStatus::Reachable {
                                depth: d,
                                via_sim: false,
                            }
                        } else {
                            TargetStatus::Unknown {
                                reason: "CEX replay failed".into(),
                            }
                        }
                    } else {
                        TargetStatus::Unknown {
                            reason: if target_ctx.should_stop() {
                                target_ctx.stop_reason().into()
                            } else {
                                "CEX reconstruction failed".into()
                            },
                        }
                    }
                }
                Verdict::Unknown { reason } => TargetStatus::Unknown { reason },
            };

            results.push(TargetResult {
                target_idx: tid,
                cluster_idx,
                outcome,
            });
        }
    }

    results.sort_by_key(|r| r.target_idx);
    ConeOutcome {
        clusters,
        sim_retired,
        shared_lemmas_reused,
        results,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use informal_aig::Init;

    #[test]
    fn solve_multi_target_honors_parent_cancellation() {
        let mut g = Aig::new();
        let l = g.latch(Init::Zero);
        g.set_next(l, l);
        g.bads.push(l);

        let ctx = RunContext::new(Duration::from_secs(30));
        ctx.cancel.cancel();
        let out = solve_multi_target(&g, &ConeConfig::default(), informal_sat::best, &ctx);
        assert_eq!(out.results.len(), 1);
        assert!(matches!(
            out.results[0].outcome,
            TargetStatus::Unknown { .. }
        ));
    }
}
