//! Automatic sound tracked-address memory abstraction fallback for
//! [`Session::check_one_with`].

use super::types::*;
use crate::progress::Tracker;
use informal_engine::{
    portfolio::{self, EngineRun},
    CheckRequest, Engine, LemmaHub, ModelFormat, Verdict,
};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Deferred generator for `prop_i.trace.btor2`: writes the unpruned target model
/// with `; informal-trace-outputs` only when a `Cex` or `Covered` witness needs it.
#[derive(Clone)]
pub(super) struct LazyTrace<'a> {
    pub full_btor: &'a str,
    pub keep: String,
    pub self_helpers: Vec<String>,
}

impl LazyTrace<'_> {
    pub(super) fn materialize(&self, model: &Path) {
        let mut per_trace = super::only_target(self.full_btor, &self.keep);
        if !self.self_helpers.is_empty() {
            per_trace = super::drop_assumptions(&per_trace, &self.self_helpers);
        }
        let is_liveness = per_trace
            .lines()
            .any(|l| l.split_whitespace().nth(1) == Some("justice"));
        let out_text = if is_liveness {
            informal_ir::parse(&per_trace)
                .map(|m| informal_ir::print(&informal_ir::prune_coi_with_comb_outputs(&m)))
                .unwrap_or(per_trace)
        } else {
            per_trace
        };
        let _ = std::fs::write(super::trace_model(model), out_text);
    }
}

/// Result returned by [`Session::check_one_with`] so parallel workers stay read-only on `Session`.
pub(super) struct CheckOneOutcome {
    pub status: Status,
    pub trace: Option<String>,
    pub runs: Vec<EngineRun>,
    pub stats: Option<crate::stats::ProofStats>,
    pub certificate: Option<informal_engine::Certificate>,
}

impl CheckOneOutcome {
    pub(super) fn simple(status: Status) -> Self {
        Self {
            status,
            trace: None,
            runs: Vec::new(),
            stats: None,
            certificate: None,
        }
    }
}

/// Parameters for a single-property portfolio check in [`Session::check_one_with`].
pub(super) struct CheckOneOpts<'a> {
    pub engines: &'a [Arc<dyn Engine>],
    pub tracker: Option<(&'a Tracker, usize)>,
    pub effort: Effort,
    pub timeout: Duration,
    pub allow_bounded_promote: bool,
    pub lemma_hub: Option<Arc<LemmaHub>>,
    pub lazy_trace: Option<LazyTrace<'a>>,
    pub max_slots_override: Option<usize>,
}

impl Session {
    /// Automatic sound 1-slot / 2-slot tracked-address memory abstraction
    /// fallback for safety assertions whose COI contains unblasted `Sort::Array`
    /// states and whose primary portfolio returned `Undetermined`.
    ///
    /// # Soundness contract
    /// - `Verdict::Safe` on the over-approximating abstracted model implies
    ///   `Safe` on the concrete model and is accepted as `Status::Proven`.
    /// - `Verdict::Unsafe` on the abstracted model is NEVER reported directly;
    ///   it is only accepted if [`crate::complexity::concretize_cex_with_witness`]
    ///   independently confirms `CexConcretization::Genuine` on the concrete
    ///   model. Otherwise the loop refines `1 -> 2` or returns `None`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_auto_memory_abstraction(
        &self,
        i: usize,
        model: &Path,
        concrete_btor: &str,
        engines: &[Arc<dyn Engine>],
        effort: Effort,
        budget: Duration,
        lazy_trace: Option<&LazyTrace<'_>>,
        max_slots_override: Option<usize>,
        t_start: Instant,
    ) -> Option<CheckOneOutcome> {
        let parsed = informal_ir::parse(concrete_btor).ok()?;
        let mut array_names: Vec<String> = Vec::new();
        for l in parsed.with_op(informal_ir::Op::State) {
            if matches!(
                l.sort.and_then(|sid| parsed.sort(sid)),
                Some(informal_ir::Sort::Array { .. })
            ) {
                let sym = l.symbol.as_deref()?;
                array_names.push(sym.to_string());
            }
        }
        if array_names.is_empty() {
            return None;
        }
        let deadline = Instant::now() + budget;
        let bit_engines: Vec<Arc<dyn Engine>> = engines
            .iter()
            .filter(|e| e.capabilities().domain == informal_engine::EngineDomain::BitLevel)
            .cloned()
            .collect();
        let fallback_engines = if bit_engines.is_empty() {
            engines
        } else {
            bit_engines.as_slice()
        };

        for (step_idx, slots) in [1usize, 2usize].into_iter().enumerate() {
            if self.stop.load(Ordering::SeqCst) {
                return None;
            }
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem < Duration::from_millis(80) {
                return None;
            }
            let remaining_rounds = (2 - step_idx) as u32;
            let round_budget = (rem / remaining_rounds).max(Duration::from_millis(80).min(rem));
            let abs_specs: Vec<crate::complexity::MemoryAbstraction> = array_names
                .iter()
                .map(|sig| crate::complexity::MemoryAbstraction {
                    signal: sig.clone(),
                    tracked_slots: slots,
                })
                .collect();
            let Ok(abs_btor) =
                crate::complexity::apply_memory_abstractions(concrete_btor, &abs_specs, None)
            else {
                continue;
            };
            let abs_path = self.workdir.join(format!("prop_{i}.memabs_{slots}.btor2"));
            if std::fs::write(&abs_path, &abs_btor).is_err() {
                continue;
            }
            let plan = informal_engine::selector::plan_for_btor_with_effort_and_slots(
                fallback_engines,
                &abs_btor,
                !self.engine_filter.is_empty(),
                effort,
                round_budget,
                max_slots_override,
            );
            let req = CheckRequest {
                model: abs_path.clone(),
                format: ModelFormat::Btor2,
                timeout: round_budget,
                effort,
                max_depth: self.max_trace_length,
            };
            let mut cfg = plan.config.with_require_cert(false);
            if let Some(cap) = max_slots_override {
                cfg.max_slots = if cfg.max_slots == 0 {
                    cap
                } else {
                    cfg.max_slots.min(cap)
                };
            }
            let before = crate::stats::Usage::now();
            let abs_o = portfolio::run_scheduled(
                &plan.schedule,
                &req,
                None,
                Some(self.stop.as_ref()),
                None,
                cfg,
            );
            let usage = before.zip(crate::stats::Usage::now());
            let _ = std::fs::remove_file(&abs_path);

            let winner_eng = abs_o
                .winner
                .as_ref()
                .map(|w| w.engine.as_str())
                .unwrap_or("informal-ic3");
            match portfolio::verdict(&abs_o) {
                Verdict::Safe => {
                    let eng = format!("{winner_eng}[mem-abs-{slots}slot]");
                    let ms = t_start.elapsed().as_millis();
                    let status = Status::Proven { engine: eng, ms };
                    self.note(&format!(
                        "{}: proved via automatic {slots}-slot memory abstraction ({winner_eng})",
                        self.props[i].name
                    ));
                    let stats =
                        crate::stats::ProofStats::of_run(&status, &abs_o.profile, ms, None, usage);
                    return Some(CheckOneOutcome {
                        status,
                        trace: None,
                        runs: abs_o.profile,
                        stats: Some(stats),
                        certificate: None,
                    });
                }
                Verdict::Unsafe { .. } => {
                    let conc_rem = deadline.saturating_duration_since(Instant::now());
                    if conc_rem >= Duration::from_millis(100) {
                        if let Some(abs_cert) =
                            abs_o.winner.as_ref().and_then(|w| w.certificate.as_ref())
                        {
                            if let Ok((
                                crate::complexity::CexConcretization::Genuine {
                                    depth,
                                    certificate,
                                },
                                concrete_witness,
                            )) = crate::complexity::concretize_cex_with_witness(
                                &abs_btor,
                                abs_cert,
                                concrete_btor,
                                engines,
                                &self.workdir,
                                conc_rem.min(Duration::from_secs(5)),
                                Some(self.stop.clone()),
                            ) {
                                if let Some(lt) = lazy_trace {
                                    lt.materialize(model);
                                }
                                let mut depth_opt = Some(depth as u32);
                                let mut trace = None;
                                if let Ok((path, d, _)) = self.write_trace_with_cert(
                                    &self.props[i].name,
                                    model,
                                    concrete_witness.as_deref(),
                                    depth_opt,
                                ) {
                                    depth_opt.get_or_insert(d as u32);
                                    trace = Some(path);
                                }
                                let eng = format!("{winner_eng}[mem-abs-{slots}slot->concrete]");
                                let ms = t_start.elapsed().as_millis();
                                let status = Status::Cex {
                                    engine: eng,
                                    depth: depth_opt,
                                    ms,
                                };
                                let stats = crate::stats::ProofStats::of_run(
                                    &status,
                                    &abs_o.profile,
                                    ms,
                                    Some(&certificate),
                                    usage,
                                );
                                return Some(CheckOneOutcome {
                                    status,
                                    trace,
                                    runs: abs_o.profile,
                                    stats: Some(stats),
                                    certificate: Some(certificate),
                                });
                            }
                        }
                    }
                }
                Verdict::Unknown { .. } => {}
            }
        }
        None
    }
}
