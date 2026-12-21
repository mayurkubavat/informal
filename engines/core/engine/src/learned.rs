//! Phase 3 learned engine selector (`Btor2-Select` / AIGER+Btor2 Ridge ranker).
//!
//! Zero-dependency, deterministic linear utility model over 10 scale-invariant
//! structural features extracted from [`informal_ir::Features`]. Trained offline
//! from `informal bench --each` JSONL records via `scripts/train_selector.py`
//! (L2-regularized Ridge regression, 5-fold cross-validated against the Virtual
//! Best Solver).
//!
//! Runtime controls:
//! - `INFORMAL_SELECTOR=rules`: bypass learned scores and use capability rules.
//! - `INFORMAL_SELECTOR_MODEL=<path>`: load a custom JSON model produced by
//!   `scripts/train_selector.py`.
//! - `INFORMAL_PORTFOLIO_SLOTS=<n>`: override the host/size-aware slot budget.
//! - `INFORMAL_PROFILE=core6|core6+2`: override the default portfolio profile.

use crate::portfolio::{self, ScheduleConfig, ScheduledEngine};
use crate::{Effort, Engine, EngineDomain, EngineKind};
use informal_ir::Features;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// Portfolio scheduling profile (CLI `--profile` / `INFORMAL_PROFILE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PortfolioProfile {
    /// Learned Ridge selector with full staged-wave portfolio.
    #[default]
    Default,
    /// Lean 6-engine Wave-0 core (`ic3-mt`, `kind-ic3`, `kind`, `bmc`, `bmc-10`, `bmc-65`).
    Core6,
    /// 6-engine Wave-0 core plus `gla` and `imc` delayed into Wave 1.
    Core6Plus2,
}

impl PortfolioProfile {
    /// Parse a CLI or env profile name (`default`, `core6`, `core6+2`).
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "default" => Ok(Self::Default),
            "core6" => Ok(Self::Core6),
            "core6+2" | "core6plus2" => Ok(Self::Core6Plus2),
            other => Err(format!(
                "unknown profile `{other}` (expected `default`, `core6`, or `core6+2`)"
            )),
        }
    }

    /// Canonical lowercase name for this portfolio profile.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Core6 => "core6",
            Self::Core6Plus2 => "core6+2",
        }
    }

    /// Resolve [`Self::Default`] against `INFORMAL_PROFILE=core6|core6+2`.
    pub fn resolve(self) -> Self {
        if self != Self::Default {
            return self;
        }
        std::env::var("INFORMAL_PROFILE")
            .ok()
            .and_then(|v| Self::parse(&v).ok())
            .unwrap_or(Self::Default)
    }
}

const CORE6_ENGINES: &[&str] = &[
    "informal-ic3-mt",
    "informal-kind-ic3",
    "informal-kind",
    "informal-bmc",
    "informal-bmc-10",
    "informal-bmc-65",
];

const PLUS2_WAVE1_ENGINES: &[&str] = &["informal-gla", "informal-imc"];

/// Build a [`PortfolioPlan`] according to `profile` (honoring `INFORMAL_PROFILE`
/// when `profile` is [`PortfolioProfile::Default`]).
///
/// - [`PortfolioProfile::Core6`]: runs only the 6 core engines in Wave 0
///   (falling back to `engines` if none match), still respecting mega-AND
///   (`>= 1.5M` nodes) slot caps and heavy-engine shedding.
/// - [`PortfolioProfile::Core6Plus2`]: runs the 6 core engines in Wave 0 plus
///   delays `informal-gla` and `informal-imc` into Wave 1 at
///   `(timeout / 20).clamp(2s, 15s)`, dropping zero-win engines.
/// - [`PortfolioProfile::Default`]: delegates to `plan_sequential_safety`.
pub fn apply_profile(
    engines: &[Arc<dyn Engine>],
    profile: PortfolioProfile,
    f: &Features,
    timeout: Duration,
    cap: usize,
) -> PortfolioPlan {
    match profile.resolve() {
        PortfolioProfile::Default => {
            plan_sequential_safety_default(engines, f, Effort::Standard, timeout, cap)
        }
        effective @ (PortfolioProfile::Core6 | PortfolioProfile::Core6Plus2) => {
            let mega_cone = f.nodes >= 1_500_000;
            let config = if mega_cone {
                let base_cap = if cap > 0 {
                    cap
                } else {
                    ScheduleConfig::default_for_host().max_slots
                };
                ScheduleConfig::with_slots(size_aware_slot_cap(base_cap, f, Effort::Standard))
            } else if std::env::var_os("INFORMAL_PORTFOLIO_SLOTS").is_some() {
                ScheduleConfig::with_slots(cap)
            } else {
                ScheduleConfig::unlimited()
            };

            let mut wave0: Vec<Arc<dyn Engine>> = Vec::new();
            for &name in CORE6_ENGINES {
                if let Some(e) = engines.iter().find(|e| e.name() == name) {
                    wave0.push(e.clone());
                }
            }
            if wave0.is_empty() {
                wave0 = engines.to_vec();
            } else if mega_cone {
                let lean: Vec<Arc<dyn Engine>> = wave0
                    .iter()
                    .filter(|e| {
                        let c = e.capabilities();
                        !c.multi_worker
                            && !c.deep_step
                            && !(c.kind == EngineKind::Bmc && c.min_effort > Effort::Low)
                    })
                    .cloned()
                    .collect();
                if !lean.is_empty() {
                    wave0 = lean;
                }
            }

            let mut schedule: Vec<ScheduledEngine> =
                wave0.into_iter().map(ScheduledEngine::immediate).collect();

            if effective == PortfolioProfile::Core6Plus2 {
                let seen: HashSet<String> = schedule
                    .iter()
                    .map(|s| s.engine.name().to_string())
                    .collect();
                let delay = (timeout / 20).clamp(Duration::from_secs(2), Duration::from_secs(15));
                for &name in PLUS2_WAVE1_ENGINES {
                    if seen.contains(name) {
                        continue;
                    }
                    if let Some(e) = engines.iter().find(|e| e.name() == name) {
                        if mega_cone && e.capabilities().kind == EngineKind::Interpolation {
                            continue;
                        }
                        schedule.push(ScheduledEngine::delayed(e.clone(), delay));
                    }
                }
            }

            PortfolioPlan { schedule, config }
        }
    }
}

/// Complete staged-wave execution plan: ordered Wave-0/Wave-1 engine schedule
/// plus the host- and model-size-aware concurrency cap.
#[derive(Clone)]
pub struct PortfolioPlan {
    /// Ordered list of immediate (Wave 0) and delayed (Wave 1+) engines.
    pub schedule: Vec<ScheduledEngine>,
    /// Concurrency slot cap and certification policy for this plan.
    pub config: ScheduleConfig,
}

/// Wave-1 delay derived from total timeout: short enough to rescue stalled
/// 10 s checks, long enough to keep fast (<10 s) runs free of Wave-1 reserve
/// startup overhead on long competition budgets.
pub(crate) fn wave1_delay(timeout: Duration) -> Duration {
    (timeout / 20).clamp(Duration::from_millis(750), Duration::from_millis(10_000))
}

/// Deterministic fallback priority rank ensuring prover + bug-finder diversity
/// when the learned selector is disabled or on liveness/array/combinational cones.
pub(crate) fn base_priority(e: &Arc<dyn Engine>, f: &Features) -> u8 {
    let c = e.capabilities();
    if f.justice > 0 {
        return match c.kind {
            EngineKind::Liveness => 0,
            EngineKind::Ic3 if c.multi_worker => 1,
            EngineKind::Bmc if !c.deep_step => 2,
            _ => 5,
        };
    }
    if f.array_states > 0 || f.has_arrays {
        return match (c.domain, c.kind) {
            (EngineDomain::WordLevel, EngineKind::Ic3) => 0,
            (EngineDomain::WordLevel, EngineKind::Bmc) => 1,
            (EngineDomain::WordLevel, EngineKind::KInduction) => 2,
            _ => 5,
        };
    }
    match (c.domain, c.kind, c.multi_worker, c.deep_step) {
        (EngineDomain::BitLevel, EngineKind::Ic3, true, _) => 0,
        (EngineDomain::BitLevel, EngineKind::Bmc, _, false) if c.min_effort <= Effort::Low => 1,
        (EngineDomain::BitLevel, EngineKind::Bdd, _, _) => 2,
        (EngineDomain::BitLevel, EngineKind::Hybrid, _, _) => 3,
        (EngineDomain::BitLevel, EngineKind::KInduction, _, _) => 4,
        (EngineDomain::BitLevel, EngineKind::Swarm, _, _) => 5,
        (EngineDomain::BitLevel, EngineKind::Bmc, _, false) => 6,
        (EngineDomain::BitLevel, EngineKind::Car, _, _) => 7,
        (EngineDomain::BitLevel, EngineKind::Interpolation, _, _) => 8,
        (EngineDomain::BitLevel, EngineKind::Bmc, _, true) => 9,
        (EngineDomain::BitLevel, EngineKind::Ic3, false, _) => 10,
        (EngineDomain::WordLevel, _, _, _) => 11,
        _ => 12,
    }
}

/// Assemble a [`PortfolioPlan`] using the learned Ridge selector for sequential
/// safety models (called by `selector::plan_for_features`), honoring
/// `INFORMAL_PROFILE=core6|core6+2` when set.
pub(crate) fn plan_sequential_safety(
    engines: &[Arc<dyn Engine>],
    f: &Features,
    effort: Effort,
    timeout: Duration,
    cap: usize,
) -> PortfolioPlan {
    match PortfolioProfile::Default.resolve() {
        PortfolioProfile::Default => {
            plan_sequential_safety_default(engines, f, effort, timeout, cap)
        }
        profile => apply_profile(engines, profile, f, timeout, cap),
    }
}

fn plan_sequential_safety_default(
    engines: &[Arc<dyn Engine>],
    f: &Features,
    effort: Effort,
    timeout: Duration,
    cap: usize,
) -> PortfolioPlan {
    let config = ScheduleConfig::with_slots(cap);
    let base: Vec<_> = engines
        .iter()
        .filter(|e| e.capabilities().kind != EngineKind::Liveness)
        .cloned()
        .collect();
    let keep = |pool: Vec<Arc<dyn Engine>>, pred: &dyn Fn(&Arc<dyn Engine>) -> bool| {
        let next: Vec<_> = pool.iter().filter(|e| pred(e)).cloned().collect();
        if next.is_empty() {
            pool
        } else {
            next
        }
    };
    let capped = keep(base, &|e| {
        e.capabilities()
            .max_state_bits
            .is_none_or(|max| f.state_bits <= max)
    });
    let max_eff = if effort == Effort::Standard {
        Effort::High
    } else {
        effort
    };
    let eff_ok = keep(capped, &|e| e.capabilities().min_effort <= max_eff);
    let arith_heavy = f.arith_ops >= 8 && f.max_width >= 16;
    let tiny_state = f.state_bits <= 16;
    let mega_cone = f.nodes >= 1_500_000;
    let has_multi_bit_ic3 = eff_ok.iter().any(|e| {
        let c = e.capabilities();
        c.domain == EngineDomain::BitLevel && c.kind == EngineKind::Ic3 && c.multi_worker
    });
    let pool = keep(eff_ok, &|e| {
        let c = e.capabilities();
        if c.deep_step && (tiny_state || arith_heavy || mega_cone) {
            return false;
        }
        // On multi-million-AND cones, shed secondary high-memory engines and
        // multi-worker IC3 so 2-3 lean engines stay inside the memory cap
        // instead of OOMing during initial unrolling.
        if mega_cone
            && (c.multi_worker
                || matches!(
                    c.kind,
                    EngineKind::Bdd
                        | EngineKind::Car
                        | EngineKind::Interpolation
                        | EngineKind::Swarm
                )
                || (c.kind == EngineKind::Bmc && c.min_effort > Effort::Low))
        {
            return false;
        }
        // When Wave 0 has >= 8 slots, shed redundant low-effort single-worker
        // bit-level IC3 so 4-slot multi-worker IC3 is not starved out of Wave 0.
        !(!mega_cone
            && (cap == 0 || cap >= 8)
            && has_multi_bit_ic3
            && c.domain == EngineDomain::BitLevel
            && c.kind == EngineKind::Ic3
            && !c.multi_worker
            && c.min_effort <= Effort::Low)
    });

    let (wave0, wave1) = default_model().rank_and_partition(&pool, f, cap);
    let mut schedule: Vec<ScheduledEngine> =
        wave0.into_iter().map(ScheduledEngine::immediate).collect();
    if portfolio::staged_enabled() {
        let delay = wave1_delay(timeout);
        for e in wave1 {
            schedule.push(ScheduledEngine::delayed(e, delay));
        }
    }
    PortfolioPlan { schedule, config }
}

/// Number of scale-invariant structural features consumed by [`SelectorModel`].
pub const NUM_FEATURES: usize = 10;

/// Owned list of boxed/shared engine handles.
pub type EngineList = Vec<Arc<dyn Engine>>;

/// Serialized Ridge utility ranker (compatible with `scripts/train_selector.py`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelectorModel {
    /// Model format version tag.
    pub version: u32,
    /// Per-feature training means used for z-score standardization.
    pub means: [f64; NUM_FEATURES],
    /// Per-feature training standard deviations used for z-score standardization.
    pub stds: [f64; NUM_FEATURES],
    /// Diversity penalty subtracted per already-picked sibling in the same bucket.
    pub redundancy_penalty: f64,
    /// Per-engine linear utility weights keyed by `Engine::name`.
    pub weights: HashMap<String, [f64; NUM_FEATURES]>,
}

/// Whether the learned selector is active (`INFORMAL_SELECTOR=rules` disables it).
pub fn enabled() -> bool {
    std::env::var("INFORMAL_SELECTOR").map_or(true, |v| !v.trim().eq_ignore_ascii_case("rules"))
}

/// Extract the 10 scale-invariant structural features used by [`SelectorModel`].
/// Matches `scripts/train_selector.py::raw_features` verbatim.
pub fn extract_features(f: &Features) -> [f64; NUM_FEATURES] {
    let states = f.states as f64;
    let state_bits = if f.state_bits > 0 {
        f.state_bits as f64
    } else {
        states
    };
    let nodes = f.nodes as f64;
    let inputs = f.inputs as f64;
    let constraints = f.constraints as f64;
    let arith_ops = f.arith_ops as f64;
    let max_width = f.max_width.max(1) as f64;
    [
        1.0,
        states.ln_1p(),
        state_bits.ln_1p(),
        nodes.ln_1p(),
        inputs.ln_1p(),
        constraints.ln_1p(),
        (nodes / states.max(1.0)).ln_1p(),
        (inputs / states.max(1.0)).ln_1p(),
        arith_ops / nodes.max(1.0),
        max_width.ln_1p(),
    ]
}

/// Size- and effort-aware concurrent thread-slot ceiling.
///
/// Multi-million-AND cones (`>= 1.5M` nodes) consume 2–5 GB per SAT solver
/// instance and OOM under wide parallelism; large chip-level cones (`>= 250k`
/// nodes or `>= 20k` state bits) saturate memory bandwidth above ~6 threads;
/// small/medium cones stay cache-resident and benefit from wider parallelism.
/// Explicit `INFORMAL_PORTFOLIO_SLOTS=<n>` overrides this scaling.
pub fn size_aware_slot_cap(base_cap: usize, f: &Features, effort: Effort) -> usize {
    if base_cap == 0 {
        return 0;
    }
    if std::env::var_os("INFORMAL_PORTFOLIO_SLOTS").is_some() {
        return base_cap;
    }
    let effort_bonus = match effort {
        Effort::Low | Effort::Standard => 0,
        Effort::High => 2,
        Effort::Max => 4,
    };
    let size_cap = if f.nodes >= 3_500_000 {
        1
    } else if f.nodes >= 2_000_000 {
        2 + effort_bonus.min(1)
    } else if f.nodes >= 1_500_000 {
        3 + effort_bonus.min(1)
    } else if f.nodes >= 250_000 || f.state_bits >= 20_000 {
        6 + effort_bonus
    } else if f.nodes >= 50_000 || f.state_bits >= 2_000 {
        8 + effort_bonus
    } else {
        10 + effort_bonus
    };
    base_cap.min(size_cap)
}

/// Capability-derived diversity bucket used to penalize redundant siblings
/// without suppressing complementary paradigms (bit vs word domain, step-1 vs
/// medium-jump vs deep-jump BMC, or CEGAR gate-level abstraction vs k-ind+IC3).
fn diversity_bucket(c: &crate::Capabilities) -> (EngineDomain, EngineKind, u8) {
    let sub = match c.kind {
        EngineKind::Bmc => u8::from(c.min_effort > Effort::Low) + u8::from(c.deep_step),
        EngineKind::Hybrid => u8::from(c.min_effort > Effort::Standard),
        _ => 0,
    };
    (c.domain, c.kind, sub)
}

/// Half-budget opportunity-cost penalty for multi-worker engines whose slot
/// footprint would exceed half of Wave 0's thread budget.
fn slot_pressure(slots: usize, wave0_slot_cap: usize) -> f64 {
    if wave0_slot_cap > 0 && slots > 1 && slots * 2 > wave0_slot_cap {
        0.08 * (slots - 1) as f64 / wave0_slot_cap as f64
    } else {
        0.0
    }
}

impl SelectorModel {
    /// Parse a JSON model file produced by `scripts/train_selector.py`.
    pub fn from_json_str(raw: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(raw)
    }

    /// Standardize a raw feature vector using the model's training statistics.
    pub fn standardize(&self, raw: &[f64; NUM_FEATURES]) -> [f64; NUM_FEATURES] {
        let mut out = [0.0; NUM_FEATURES];
        out[0] = 1.0;
        for i in 1..NUM_FEATURES {
            let s = if self.stds[i].abs() > 1e-9 {
                self.stds[i]
            } else {
                1.0
            };
            out[i] = (raw[i] - self.means[i]) / s;
        }
        out
    }

    /// Predict utility score for `engine` on standardized features `x`.
    /// Engines absent from the trained table (e.g., word-level SMT or external
    /// solvers) receive a capability-derived prior so they remain competitive.
    pub fn score(&self, engine: &Arc<dyn Engine>, x: &[f64; NUM_FEATURES], f: &Features) -> f64 {
        if let Some(w) = self.weights.get(engine.name()) {
            return w.iter().zip(x.iter()).map(|(a, b)| a * b).sum();
        }
        let c = engine.capabilities();
        let arith_heavy = f.arith_ops >= 8 && f.max_width >= 16;
        match (c.domain, c.kind) {
            (EngineDomain::WordLevel, EngineKind::Ic3) if arith_heavy || f.has_arrays => 0.34,
            (EngineDomain::WordLevel, EngineKind::Bmc) if arith_heavy || f.has_arrays => 0.28,
            (EngineDomain::WordLevel, EngineKind::KInduction) if arith_heavy || f.has_arrays => {
                0.26
            }
            (EngineDomain::WordLevel, _) => 0.14,
            (_, EngineKind::Ic3) if c.proves => 0.23,
            (_, EngineKind::KInduction | EngineKind::Hybrid | EngineKind::Interpolation) => 0.20,
            (_, EngineKind::Bmc) if !c.deep_step => 0.18,
            (_, EngineKind::Bdd | EngineKind::Car | EngineKind::Swarm) => 0.16,
            _ if c.proves => 0.19,
            _ => 0.12,
        }
    }

    /// Complementarity-aware greedy partitioning into `(wave0, wave1)` under a
    /// thread-slot budget `wave0_slot_cap` (`0` = all candidates in Wave 0).
    ///
    /// Guarantees Wave 0 includes at least one prover and up to two distinct-bucket
    /// dedicated bug-finders (when `wave0_slot_cap == 0 || wave0_slot_cap >= 6`)
    /// before filling remaining slots using predicted utility minus slot-pressure
    /// and `redundancy_penalty` per already-picked engine in the same
    /// capability diversity bucket.
    pub fn rank_and_partition(
        &self,
        candidates: &[Arc<dyn Engine>],
        f: &Features,
        wave0_slot_cap: usize,
    ) -> (EngineList, EngineList) {
        if candidates.is_empty() {
            return (Vec::new(), Vec::new());
        }
        let x = self.standardize(&extract_features(f));
        let scores: Vec<f64> = candidates.iter().map(|e| self.score(e, &x, f)).collect();
        let buckets: Vec<(EngineDomain, EngineKind, u8)> = candidates
            .iter()
            .map(|e| diversity_bucket(&e.capabilities()))
            .collect();

        let mut picked_idx: Vec<usize> = Vec::with_capacity(candidates.len());
        let mut picked_set: HashSet<usize> = HashSet::with_capacity(candidates.len());
        let mut used_slots = 0usize;
        let mut bucket_counts: HashMap<(EngineDomain, EngineKind, u8), usize> = HashMap::new();

        let fits = |idx: usize, used: usize| -> bool {
            let need = candidates[idx].capabilities().slots();
            used == 0 || wave0_slot_cap == 0 || used + need <= wave0_slot_cap
        };

        let eff =
            |idx: usize, counts: &HashMap<(EngineDomain, EngineKind, u8), usize>, pen: f64| {
                let need = candidates[idx].capabilities().slots();
                let dup = *counts.get(&buckets[idx]).unwrap_or(&0) as f64;
                scores[idx] - slot_pressure(need, wave0_slot_cap) - pen * dup
            };

        let pick =
            |idx: usize,
             picked_idx: &mut Vec<usize>,
             picked_set: &mut HashSet<usize>,
             used_slots: &mut usize,
             counts: &mut HashMap<(EngineDomain, EngineKind, u8), usize>| {
                picked_idx.push(idx);
                picked_set.insert(idx);
                *used_slots += candidates[idx].capabilities().slots();
                *counts.entry(buckets[idx]).or_insert(0) += 1;
            };

        // 1. Best prover that fits.
        if let Some(best_p) = (0..candidates.len())
            .filter(|&i| candidates[i].capabilities().proves && fits(i, used_slots))
            .max_by(|&a, &b| {
                eff(a, &bucket_counts, 0.0)
                    .total_cmp(&eff(b, &bucket_counts, 0.0))
                    .then_with(|| b.cmp(&a))
            })
        {
            pick(
                best_p,
                &mut picked_idx,
                &mut picked_set,
                &mut used_slots,
                &mut bucket_counts,
            );
        }

        // 2a. Best dedicated bug-finder (BMC/Swarm) that fits.
        if let Some(best_b) = (0..candidates.len())
            .filter(|&i| {
                let c = candidates[i].capabilities();
                !picked_set.contains(&i) && c.finds_bugs && !c.proves && fits(i, used_slots)
            })
            .max_by(|&a, &b| {
                eff(a, &bucket_counts, self.redundancy_penalty)
                    .total_cmp(&eff(b, &bucket_counts, self.redundancy_penalty))
                    .then_with(|| b.cmp(&a))
            })
        {
            pick(
                best_b,
                &mut picked_idx,
                &mut picked_set,
                &mut used_slots,
                &mut bucket_counts,
            );
        }

        // 2b. Second dedicated bug-finder from a distinct diversity bucket
        // (e.g., jump-step BMC alongside step-1 BMC, or bit-level BMC alongside
        // word-level BMC) when Wave 0 has >= 6 slots.
        if wave0_slot_cap == 0 || wave0_slot_cap >= 6 {
            if let Some(best_b2) = (0..candidates.len())
                .filter(|&i| {
                    let c = candidates[i].capabilities();
                    !picked_set.contains(&i)
                        && c.finds_bugs
                        && !c.proves
                        && *bucket_counts.get(&buckets[i]).unwrap_or(&0) == 0
                        && fits(i, used_slots)
                })
                .max_by(|&a, &b| {
                    eff(a, &bucket_counts, self.redundancy_penalty)
                        .total_cmp(&eff(b, &bucket_counts, self.redundancy_penalty))
                        .then_with(|| b.cmp(&a))
                })
            {
                pick(
                    best_b2,
                    &mut picked_idx,
                    &mut picked_set,
                    &mut used_slots,
                    &mut bucket_counts,
                );
            }
        }

        // 3. Greedily fill remaining Wave-0 slots with diversity penalty.
        loop {
            let next = (0..candidates.len())
                .filter(|&i| !picked_set.contains(&i) && fits(i, used_slots))
                .max_by(|&a, &b| {
                    eff(a, &bucket_counts, self.redundancy_penalty)
                        .total_cmp(&eff(b, &bucket_counts, self.redundancy_penalty))
                        .then_with(|| b.cmp(&a))
                });
            match next {
                Some(i) => pick(
                    i,
                    &mut picked_idx,
                    &mut picked_set,
                    &mut used_slots,
                    &mut bucket_counts,
                ),
                None => break,
            }
        }

        let wave0: Vec<Arc<dyn Engine>> =
            picked_idx.iter().map(|&i| candidates[i].clone()).collect();

        // Wave 1: remaining eligible engines ranked by utility with diversity.
        let mut rem_idx: Vec<usize> = (0..candidates.len())
            .filter(|i| !picked_set.contains(i))
            .collect();
        rem_idx.sort_by(|&a, &b| {
            let pa = eff(a, &bucket_counts, 0.5 * self.redundancy_penalty);
            let pb = eff(b, &bucket_counts, 0.5 * self.redundancy_penalty);
            pb.total_cmp(&pa).then_with(|| a.cmp(&b))
        });
        let wave1: Vec<Arc<dyn Engine>> =
            rem_idx.into_iter().map(|i| candidates[i].clone()).collect();
        (wave0, wave1)
    }
}

/// Process-wide selector model: loads `INFORMAL_SELECTOR_MODEL` when set and
/// valid, otherwise uses the built-in HWMCC'24 Ridge model (`lam = 50.0`).
pub fn default_model() -> &'static SelectorModel {
    static MODEL: OnceLock<SelectorModel> = OnceLock::new();
    MODEL.get_or_init(|| {
        if let Ok(path) = std::env::var("INFORMAL_SELECTOR_MODEL") {
            if let Ok(raw) = std::fs::read_to_string(&path) {
                match SelectorModel::from_json_str(&raw) {
                    Ok(m) => return m,
                    Err(e) => eprintln!("informal: ignoring invalid selector model {path}: {e}"),
                }
            }
        }
        builtin_model()
    })
}

/// Built-in default Ridge model (`lam = 50.0`, trained on 219 models: 179
/// HWMCC'24 AIGER + 40 word-level Btor2 BV/array, 18 safety engines; 5-fold CV
/// `119/219`, OOF PAR-2 `2149.8 s` vs `2131.3 s` VBS, Btor2 `33/40` `+0.2 s`).
pub fn builtin_model() -> SelectorModel {
    #[rustfmt::skip]
    let entries: &[(&str, [f64; NUM_FEATURES])] = &[
        ("informal-bcar",        [0.12159, -0.02437, -0.03241, -0.05494, -0.06946,  0.01272, -0.06058,  0.04238, -0.06868,  0.01414]),
        ("informal-bdd",         [0.09685, -0.02646, -0.03977, -0.04930, -0.05593, -0.00269, -0.04683, -0.03419, -0.09811,  0.02802]),
        ("informal-bmc",         [0.16362, -0.01746, -0.00815, -0.02281, -0.01003, -0.01824, -0.00695,  0.01472, -0.00181,  0.02196]),
        ("informal-bmc-10",      [0.15647, -0.01724, -0.00763, -0.02344, -0.01878, -0.01242, -0.00794,  0.00705,  0.00424,  0.02134]),
        ("informal-bmc-65",      [0.25531, -0.01965, -0.01143, -0.02806, -0.03194,  0.00359, -0.01269, -0.01199,  0.00111,  0.01858]),
        ("informal-car",         [0.11312, -0.02749, -0.02699, -0.05871, -0.08170, -0.01930, -0.05363,  0.03824, -0.07853,  0.03653]),
        ("informal-gla",         [0.27798, -0.03120, -0.03757, -0.06270, -0.07299,  0.02621, -0.05768,  0.03408, -0.09123,  0.01908]),
        ("informal-ic3",         [0.29972, -0.03004, -0.03333, -0.07438, -0.06027,  0.01048, -0.08188,  0.00753, -0.09052,  0.02356]),
        ("informal-ic3-cadical", [0.27983, -0.02824, -0.03385, -0.06430, -0.07162,  0.02066, -0.06642,  0.03602, -0.09213,  0.02095]),
        ("informal-ic3-inn",     [0.11121, -0.02363, -0.02604, -0.05418, -0.06647,  0.00913, -0.05713,  0.04481, -0.08213,  0.03017]),
        ("informal-ic3-mt",      [0.31702, -0.02656, -0.02888, -0.06665, -0.06245,  0.01853, -0.07247,  0.03654, -0.08948,  0.01510]),
        ("informal-ic3sa",       [0.53777, -0.01009, -0.04868, -0.01348,  0.00054,  0.00132, -0.00442,  0.00358, -0.08370, -0.03166]),
        ("informal-imc",         [0.24301, -0.02308, -0.02363, -0.05162, -0.04959,  0.00021, -0.05316,  0.04739, -0.06623,  0.03775]),
        ("informal-kind",        [0.28777, -0.03918, -0.04176, -0.07368, -0.07602,  0.00095, -0.06021,  0.01825, -0.07457,  0.02100]),
        ("informal-kind-ic3",    [0.30975, -0.03580, -0.04205, -0.07338, -0.06831,  0.01615, -0.06919,  0.02944, -0.08261,  0.01612]),
        ("informal-swarm",       [0.05221, -0.01746, -0.00655, -0.02558, -0.03594,  0.00879, -0.00792,  0.01332,  0.00074,  0.02742]),
        ("informal-wbmc",        [0.26132, -0.01819, -0.01978, -0.01443, -0.00944,  0.00429,  0.01195,  0.00038, -0.01303, -0.01389]),
        ("informal-wkind",       [0.63702, -0.01422, -0.00263, -0.01898, -0.01172,  0.00086, -0.00590, -0.01756, -0.04952, -0.03395]),
    ];
    SelectorModel {
        version: 1,
        means: [
            0.0, 7.30511, 7.64278, 10.08583, 6.33024, 1.44464, 2.93135, 0.67389, 0.01542, 1.13242,
        ],
        stds: [
            1.0, 3.75020, 3.34194, 3.71277, 3.05094, 1.59132, 1.66510, 0.95766, 0.05222, 1.06112,
        ],
        redundancy_penalty: 0.28,
        weights: entries.iter().map(|&(k, w)| (k.to_string(), w)).collect(),
    }
}

#[cfg(test)]
#[path = "learned_tests.rs"]
mod tests;
