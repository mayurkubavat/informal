//! `Split-IC3` CEGAR solver coupling bit-level control IC3 with lazy
//! word-level relational predicate synthesis and concrete certification.

use crate::partition::{
    build_control_abstraction, partition_model, PartitionConfig, ProvedAxiom, SplitPartition,
};
use crate::refine::{
    check_concrete_cex_until, synthesize_interface_axioms_until, synthesize_word_invariants_until,
    WordInvariant,
};
use anyhow::Result;
use informal_aig::btor::from_btor2;
use informal_bmc::certify::{self, Clause, Trace};
use informal_bmc::ic3::Ic3;
use informal_engine::{RunContext, Verdict};
use informal_ir::Model;
use informal_sat::Sat;
use serde::Serialize;
use std::collections::BTreeSet;
use std::time::Duration;

/// Configuration for [`solve_split_ic3`].
#[derive(Debug, Clone)]
pub struct SplitConfig {
    /// Control/datapath state partitioning thresholds and overrides.
    pub partition: PartitionConfig,
    /// Maximum CEGAR refinement iterations before returning `Unknown`.
    pub max_refinements: usize,
    /// Per-call timeout budget (used when no parent [`RunContext`] is passed).
    pub timeout: Duration,
}

impl Default for SplitConfig {
    fn default() -> Self {
        Self {
            partition: PartitionConfig::default(),
            max_refinements: 16,
            timeout: Duration::from_secs(60),
        }
    }
}

/// Statistics and proof artifacts returned by [`solve_split_ic3`].
#[derive(Debug, Clone, Serialize)]
pub struct SplitReport {
    /// Number of states in the control partition `S_c`.
    pub control_states: usize,
    /// Number of states in the datapath partition `S_d`.
    pub datapath_states: usize,
    /// Number of 1-bit interface comparators `P_rel`.
    pub interface_preds: usize,
    /// Number of CEGAR refinement rounds executed.
    pub refinement_rounds: usize,
    /// Bit-level latch count of the initial abstract control AIG.
    pub abstract_latches_initial: usize,
    /// Bit-level latch count (or estimated total state bits) of the concrete model.
    pub concrete_latches: usize,
    /// Human-readable descriptions of proved word-level datapath invariants.
    pub word_invariants: Vec<String>,
    /// Human-readable descriptions of proved `(S_c, P_rel)` interface axioms.
    pub proved_axioms: Vec<String>,
    /// Datapath state IDs that had to be selectively concretized.
    pub concretized_states: Vec<u32>,
    /// True iff the final `Safe` or `Unsafe` verdict passed independent TCB certification.
    pub certified: bool,
}

/// Result of a [`solve_split_ic3`] run.
#[derive(Debug, Clone)]
pub struct SplitResult {
    /// Final verified verdict (`Safe`, `Unsafe`, or `Unknown`).
    pub verdict: Verdict,
    /// Control/datapath partition computed for the input model.
    pub partition: SplitPartition,
    /// Inductively proved word-level datapath invariants.
    pub word_invariants: Vec<WordInvariant>,
    /// Inductively proved interface axioms injected into the abstract model.
    pub proved_axioms: Vec<ProvedAxiom>,
    /// Concrete replay-verified counterexample trace when `verdict` is `Unsafe`.
    pub concrete_trace: Option<Trace>,
    /// Summary statistics and proof artifacts for reporting.
    pub report: SplitReport,
}

/// Internal accumulator avoiding long parameter lists when finalizing [`SplitResult`].
struct SplitState {
    partition: SplitPartition,
    word_invariants: Vec<WordInvariant>,
    proved_axioms: Vec<ProvedAxiom>,
    concretized_states: Vec<u32>,
    abstract_latches_initial: usize,
    concrete_latches: usize,
}

impl SplitState {
    fn finish(
        self,
        verdict: Verdict,
        concrete_trace: Option<Trace>,
        refinement_rounds: usize,
        certified: bool,
    ) -> SplitResult {
        let report = SplitReport {
            control_states: self.partition.control_sids.len(),
            datapath_states: self.partition.datapath_sids.len(),
            interface_preds: self.partition.interface_preds.len(),
            refinement_rounds,
            abstract_latches_initial: self.abstract_latches_initial,
            concrete_latches: self.concrete_latches,
            word_invariants: self
                .word_invariants
                .iter()
                .map(|w| w.label().to_string())
                .collect(),
            proved_axioms: self.proved_axioms.iter().map(|a| a.description()).collect(),
            concretized_states: self.concretized_states,
            certified,
        };
        SplitResult {
            verdict,
            partition: self.partition,
            word_invariants: self.word_invariants,
            proved_axioms: self.proved_axioms,
            concrete_trace,
            report,
        }
    }
}

/// Run `Split-IC3` on a word-level Btor2 `Model` using `cfg.timeout`.
pub fn solve_split_ic3<F>(model: &Model, cfg: &SplitConfig, make_sat: F) -> Result<SplitResult>
where
    F: Fn() -> Box<dyn Sat> + Copy + Sync + 'static,
{
    let ctx = RunContext::new(cfg.timeout);
    solve_split_ic3_ctx(model, cfg, make_sat, &ctx)
}

/// Run `Split-IC3` on a word-level Btor2 `Model`, honoring parent cancellation
/// and deadline via `ctx`.
pub fn solve_split_ic3_ctx<F>(
    model: &Model,
    cfg: &SplitConfig,
    make_sat: F,
    ctx: &RunContext,
) -> Result<SplitResult>
where
    F: Fn() -> Box<dyn Sat> + Copy + Sync + 'static,
{
    let partition = partition_model(model, &cfg.partition);
    // Do NOT fail eagerly on `from_btor2(model)` when the model contains arrays:
    // array datapath states are abstracted away in `build_control_abstraction` and
    // control-safe array models can still be proved and certified without bit-blasting arrays.
    let concrete_aig = from_btor2(model).ok();
    let concrete_latches = concrete_aig.as_ref().map_or_else(
        || partition.state_widths.values().map(|&w| w as usize).sum(),
        |aig| aig.latches.len(),
    );

    let mut abstract_sids: BTreeSet<u32> = partition.datapath_sids.iter().copied().collect();
    let mut state = SplitState {
        partition,
        word_invariants: Vec::new(),
        proved_axioms: Vec::new(),
        concretized_states: Vec::new(),
        abstract_latches_initial: concrete_latches,
        concrete_latches,
    };
    let mut templates_synthesized = false;
    let stop = || ctx.should_stop();

    for round in 0..=cfg.max_refinements {
        if stop() {
            return Ok(state.finish(
                Verdict::Unknown {
                    reason: ctx.stop_reason().into(),
                },
                None,
                round,
                false,
            ));
        }
        let abs = build_control_abstraction(model, &abstract_sids, &state.proved_axioms)?;
        let abs_aig = match from_btor2(&abs.model) {
            Ok(aig) => aig,
            Err(e) => {
                return Ok(state.finish(
                    Verdict::Unknown {
                        reason: format!("abstract model bit-blasting failed: {e:#}"),
                    },
                    None,
                    round,
                    false,
                ));
            }
        };
        if round == 0 {
            state.abstract_latches_initial = abs_aig.latches.len();
        }

        let Some(mut ic3) = Ic3::new(&abs_aig, Box::new(make_sat)) else {
            return Ok(state.finish(
                Verdict::Unknown {
                    reason: "abstract AIG contains Init::Expr latches unsupported by IC3".into(),
                },
                None,
                round,
                false,
            ));
        };
        let verdict = ic3.check(ctx);

        match verdict {
            Verdict::Safe => {
                // Certify the abstract invariant on the un-preprocessed abstract AIG.
                // Soundness: every injected axiom was independently proved inductive on
                // the concrete model, and abstracting S_d is a sound over-approximation.
                let clauses: Vec<Clause> = ic3
                    .invariant()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|cube| cube.into_iter().map(|l| l ^ 1).collect())
                    .collect();
                let certified = certify::check(&abs_aig, &clauses, &make_sat).is_ok();
                if certified {
                    return Ok(state.finish(Verdict::Safe, None, round, true));
                }
                // Do not loop identically when TCB certification rejects an abstract proof.
                return Ok(state.finish(
                    Verdict::Unknown {
                        reason: "abstract Safe invariant failed TCB certification".into(),
                    },
                    None,
                    round,
                    false,
                ));
            }
            Verdict::Unsafe { depth } => {
                let d = depth.unwrap_or(0);
                // Check concrete feasibility at depth `d` when bit-level model is available.
                if let Some(ref c_aig) = concrete_aig {
                    if let Some(trace) =
                        check_concrete_cex_until(c_aig, d as usize, &make_sat, &stop)
                    {
                        return Ok(state.finish(
                            Verdict::Unsafe { depth: Some(d) },
                            Some(trace),
                            round,
                            true,
                        ));
                    }
                    if stop() {
                        return Ok(state.finish(
                            Verdict::Unknown {
                                reason: ctx.stop_reason().into(),
                            },
                            None,
                            round,
                            false,
                        ));
                    }
                } else {
                    return Ok(state.finish(
                        Verdict::Unknown {
                            reason:
                                "abstract CEX cannot be concretized at bit level (model has arrays)"
                                    .into(),
                        },
                        None,
                        round,
                        false,
                    ));
                }

                // Spurious datapath CEX: lazily synthesize relational predicates!
                if !templates_synthesized {
                    state.word_invariants = synthesize_word_invariants_until(
                        model,
                        &state.partition,
                        &make_sat,
                        &stop,
                    )?;
                    let new_axioms = synthesize_interface_axioms_until(
                        model,
                        &state.partition,
                        &state.word_invariants,
                        &state.proved_axioms,
                        &make_sat,
                        &stop,
                    )?;
                    templates_synthesized = true;
                    if !new_axioms.is_empty() {
                        state.proved_axioms.extend(new_axioms);
                        continue;
                    }
                }

                // Fallback: if all templates were tried and CEX is still spurious,
                // selectively concretize one datapath state to guarantee progress.
                let next_to_concretize = state
                    .partition
                    .interface_preds
                    .iter()
                    .flat_map(|p| p.datapath_deps.iter().copied())
                    .find(|sid| abstract_sids.contains(sid))
                    .or_else(|| abstract_sids.iter().next().copied());

                if let Some(sid) = next_to_concretize {
                    abstract_sids.remove(&sid);
                    state.concretized_states.push(sid);
                    continue;
                }

                // Fully concrete yet concrete CEX check failed (should not happen).
                break;
            }
            Verdict::Unknown { reason } => {
                return Ok(state.finish(Verdict::Unknown { reason }, None, round, false));
            }
        }
    }

    Ok(state.finish(
        Verdict::Unknown {
            reason: "refinement budget or timeout exhausted".into(),
        },
        None,
        cfg.max_refinements,
        false,
    ))
}
