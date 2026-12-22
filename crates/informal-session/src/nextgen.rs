//! Session-level bridges to the next-generation formal engines:
//! - **SEC / LEC → `PolySEC`** (`try_polysec_equiv` fast path over $\mathbb{Z}_{2^w}$ & $\text{GF}(2)$)
//! - **X-Prop / SPV → `TaintSlice`** (`slice_taint_cone` selective 2-copy miter)
//! - **COV / UNR → `Cone-IC3`** (`solve_unr_multi_target` COI-clustered reachability)
//! - **Incremental CI → `DiffRepair`** (`repair_session_invariant` path-keyed Houdini repair)
//! - **Debug & Proposals → `HotCut`** (`hotcut_helpers`, `cluster_env_assumes`)

use anyhow::Result;
use informal_aig::Aig;
use informal_cone::{solve_multi_target, ConeConfig, ConeOutcome};
use informal_engine::RunContext;
use informal_hotcut::{
    cluster_diverse_cex, prove_with_hotcut, CexClusterReport, HotCutProofResult,
};
use informal_polysec::{check_btor2_miter_until, PolySecConfig, PolySecVerdict};
use informal_repair::{repair_invariant, RepairOutcome, SvInvariant};
use informal_taint::{build_selective_two_copy, SlicedMiter, TaintSpec};

/// Attempt to prove a combinational LEC Btor2 miter equivalent via `PolySEC`
/// ($\mathbb{Z}_{2^w}$ Gröbner-basis or $\text{GF}(2)$ linear algebra).
///
/// Returns `Some(true)` only when `PolySEC` proves `Equivalent` with an
/// independently verified algebraic certificate. Returns `None` on non-equivalent
/// or unsupported cones so the caller falls through to the standard engine
/// portfolio (producing full side-by-side VCD traces on CEXs).
pub fn try_polysec_equiv(btor_text: &str) -> Option<bool> {
    try_polysec_equiv_until(btor_text, &|| false)
}

/// [`try_polysec_equiv`] with cooperative timeout/cancellation via `stop`.
pub fn try_polysec_equiv_until(btor_text: &str, stop: &dyn Fn() -> bool) -> Option<bool> {
    if stop() {
        return None;
    }
    let model = informal_ir::parse(btor_text).ok()?;
    let res = check_btor2_miter_until(&model, &PolySecConfig::default(), stop).ok()?;
    match res.verdict {
        PolySecVerdict::Equivalent if res.certificate.is_some_and(|c| c.verified) => Some(true),
        _ => None,
    }
}

/// Build a selective 2-copy X-Prop / SPV miter over a word-level Btor2 model,
/// duplicating only states statically reachable from `spec` (`TaintSlice`, RFC-007a).
pub fn slice_taint_cone(
    model: &informal_ir::Model,
    spec: &TaintSpec,
    observed_sids: &[u32],
) -> Result<SlicedMiter> {
    Ok(build_selective_two_copy(model, spec, observed_sids)?)
}

/// Batch-solve multi-target reachability / UNR properties using COI-clustered
/// shared-frame IC3 (`Cone-IC3`, RFC-007b).
pub fn solve_unr_multi_target(g: &Aig, cfg: &ConeConfig, ctx: &RunContext) -> ConeOutcome {
    solve_multi_target(g, cfg, informal_sat::best, ctx)
}

/// Repair a canonical path-keyed invariant across an RTL edit via Houdini
/// maximal-inductive-subset filtering + IC3 completion (`DiffRepair`, RFC-003).
pub fn repair_session_invariant(
    old_inv: &SvInvariant,
    new_aig: &Aig,
    ctx: &RunContext,
) -> RepairOutcome {
    repair_invariant(old_inv, new_aig, &informal_sat::best, ctx)
}

/// Synthesize certified inductive helper lemmas over hot-cut CTI latches and
/// prove via `Ic3::assume_invariant` (`HotCut`, RFC-008a).
pub fn hotcut_helpers(
    g: &Aig,
    seed_cubes: &[Vec<u32>],
    top_k: usize,
    ctx: &RunContext,
) -> HotCutProofResult {
    prove_with_hotcut(g, seed_cubes, top_k, informal_sat::best, ctx)
}

/// Sample diverse counterexamples and extract advisory missing `assume`
/// proposals (`auto_applied: false`, `HotCut`, RFC-008a).
pub fn cluster_env_assumes(
    g: &Aig,
    max_depth: usize,
    max_samples: usize,
) -> Result<CexClusterReport> {
    let (report, _traces) = cluster_diverse_cex(g, max_depth, max_samples, informal_sat::best)?;
    Ok(report)
}
