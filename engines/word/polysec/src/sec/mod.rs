//! `PolySEC` combinational datapath equivalence checker over `Btor2` (`Model`)
//! and bit-level `Aig` cones: automatic `GF(2)` vs. `Z_{2^w}` dispatch,
//! algebraic rewrite certificate generation/verification, and concrete CEX replay.
//!
//! # Soundness Invariants
//! - **Multi-`bad` completeness:** [`check_btor2_miter`] inspects EVERY `Op::Bad`
//!   line in the model and returns `Equivalent` only if every bad miter is proved
//!   equivalent with a verified certificate.
//! - **Signed miter operands:** Negated `neq`/`xor`/`!eq` operands (`arg < 0`)
//!   preserve their bitwise negation through both `GF(2)` and `Z_{2^w}` paths and
//!   concrete CEX replay.
//! - **Constraint rejection:** Models containing `Op::Constraint` lines return
//!   [`PolySecVerdict::FallbackNeeded`] cleanly rather than risking spurious
//!   unconstrained counterexamples.
//! - **Width & slice safety:** Every node in the cone is checked to satisfy
//!   `1 <= width <= 128` before polynomial/concrete shifts or `mod_mask(w)`.

mod eval;
mod gf2_btor;
mod zmod;

pub use eval::eval_btor2_combinational;

use crate::poly::mod_mask;
use anyhow::{anyhow, bail, Result};
use informal_ir::{Line, Model, Op, Sort};
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};

/// Which algebraic domain closed the equivalence check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum AlgebraicDomain {
    /// Exact affine-linear algebra over `GF(2)` bit-vectors of width `width`.
    Gf2 {
        /// Bit-vector width of the compared outputs.
        width: u32,
    },
    /// Modular multivariate polynomial ring `Z_{2^width}` with boolean idempotence.
    ZMod2W {
        /// Bit-vector width defining modulus `2^width`.
        width: u32,
    },
}

/// One step in a checkable reverse-topological polynomial rewrite certificate.
#[derive(Debug, Clone, Serialize)]
pub struct RewriteStep {
    /// Btor2 line ID or AIG variable rewritten at this step.
    pub node_id: u32,
    /// Operator name of the eliminated gate.
    pub op: String,
    /// Number of non-zero monomials (or GF(2) variable terms) remaining after this step.
    pub remainder_terms: usize,
}

/// Replay-checkable algebraic proof trace for `Equivalent` verdicts.
#[derive(Debug, Clone, Serialize)]
pub struct PolyCertificate {
    /// Algebraic domain in which the reduction closed.
    pub domain: AlgebraicDomain,
    /// Ordered rewrite steps eliminating intermediate nodes.
    pub steps: Vec<RewriteStep>,
    /// True iff the final reduced remainder polynomial is identically zero.
    pub final_remainder_zero: bool,
    /// True iff independent certificate replay confirmed `remainder == 0`.
    pub verified: bool,
}

/// Concrete counterexample assignment over input names/IDs when `NotEquivalent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PolyCex {
    /// Input identifier (Btor2 line ID or AIG input/latch index) -> concrete value.
    pub inputs: BTreeMap<u32, u128>,
    /// Named input/latch values when symbol names exist.
    pub named_inputs: BTreeMap<String, u128>,
    /// Concrete evaluation of the spec cone under `inputs`.
    pub spec_value: u128,
    /// Concrete evaluation of the impl cone under `inputs`.
    pub impl_value: u128,
    /// Independently replayed on the original un-rewritten circuit.
    pub verified: bool,
}

/// Verdict returned by `PolySEC`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub enum PolySecVerdict {
    /// Spec and implementation outputs are algebraically equivalent modulo `2^w`.
    Equivalent,
    /// Concrete counterexample demonstrating `spec != impl`.
    NotEquivalent(PolyCex),
    /// Cone is outside the algebraic fragment, exceeded limits, or was cancelled.
    FallbackNeeded {
        /// Human-readable reason explaining why fallback to SAT/SMT is required.
        reason: String,
    },
}

/// Full report returned by `PolySEC`.
#[derive(Debug, Clone, Serialize)]
pub struct PolySecResult {
    /// Outcome of the algebraic equivalence check.
    pub verdict: PolySecVerdict,
    /// Algebraic domain attempted, if dispatch succeeded.
    pub domain: Option<AlgebraicDomain>,
    /// Total gate rewrite steps performed.
    pub rewrite_steps: usize,
    /// Peak intermediate polynomial/expression term count observed.
    pub peak_terms: usize,
    /// Independent algebraic certificate when `verdict == Equivalent`.
    pub certificate: Option<PolyCertificate>,
}

/// Configuration for `PolySEC` reductions.
#[derive(Debug, Clone)]
pub struct PolySecConfig {
    /// Maximum sparse monomials allowed during `Z_{2^w}` rewriting before
    /// cleanly yielding `FallbackNeeded`.
    pub max_terms: usize,
}

impl Default for PolySecConfig {
    fn default() -> Self {
        Self { max_terms: 100_000 }
    }
}

/// Auto-detect `bad = neq(spec, impl)`, `bad = xor(spec, impl)`, or
/// `bad = -eq(spec, impl)` across every `Op::Bad` line in a Btor2 combinational
/// miter `Model` and check algebraic equivalence.
pub fn check_btor2_miter(model: &Model, cfg: &PolySecConfig) -> Result<PolySecResult> {
    check_btor2_miter_until(model, cfg, &|| false)
}

/// [`check_btor2_miter`] with cooperative cancellation via `stop`.
pub fn check_btor2_miter_until(
    model: &Model,
    cfg: &PolySecConfig,
    stop: &dyn Fn() -> bool,
) -> Result<PolySecResult> {
    if stop() {
        return Ok(fallback("cancelled", None, 0, 0));
    }
    if model.with_op(Op::Constraint).next().is_some() {
        return Ok(fallback(
            "model contains Btor2 constraints (unsupported by unconstrained PolySEC)",
            None,
            0,
            0,
        ));
    }
    let bads: Vec<&Line> = model.with_op(Op::Bad).collect();
    if bads.is_empty() {
        bail!("btor2 miter has no `bad` line");
    }

    let mut total_steps = 0usize;
    let mut peak_terms = 0usize;
    let mut last_domain: Option<AlgebraicDomain> = None;
    let mut all_steps: Vec<RewriteStep> = Vec::new();
    let mut all_verified = true;

    for bad in bads {
        if stop() {
            return Ok(fallback("cancelled", last_domain, total_steps, peak_terms));
        }
        let root_arg = *bad
            .args
            .first()
            .ok_or_else(|| anyhow!("bad line {} has no operand", bad.id))?;
        let root_id = root_arg.unsigned_abs() as u32;
        let root = model
            .line(root_id)
            .ok_or_else(|| anyhow!("missing bad root line {root_id}"))?;
        let (spec_arg, impl_arg) = match (root.op, root_arg < 0) {
            (Op::Neq | Op::Xor, false) | (Op::Eq, true) if root.args.len() == 2 => {
                (root.args[0], root.args[1])
            }
            _ => {
                return Ok(fallback(
                    format!(
                        "bad root n{root_id} ({}) is not a direct neq/xor/!eq miter",
                        root.op.name()
                    ),
                    last_domain,
                    total_steps,
                    peak_terms,
                ));
            }
        };
        let res = check_btor2_signed_pair(model, spec_arg, impl_arg, cfg, stop)?;
        total_steps += res.rewrite_steps;
        peak_terms = peak_terms.max(res.peak_terms);
        last_domain = res.domain.clone();
        match res.verdict {
            PolySecVerdict::Equivalent => {
                if let Some(cert) = res.certificate {
                    all_verified &= cert.verified && cert.final_remainder_zero;
                    all_steps.extend(cert.steps);
                } else {
                    all_verified = false;
                }
            }
            PolySecVerdict::NotEquivalent(cex) => {
                return Ok(PolySecResult {
                    verdict: PolySecVerdict::NotEquivalent(cex),
                    domain: res.domain,
                    rewrite_steps: total_steps,
                    peak_terms,
                    certificate: None,
                });
            }
            PolySecVerdict::FallbackNeeded { reason } => {
                return Ok(fallback(reason, res.domain, total_steps, peak_terms));
            }
        }
    }

    let domain = last_domain.unwrap_or(AlgebraicDomain::ZMod2W { width: 1 });
    if !all_verified {
        return Ok(fallback(
            "aggregate equivalence certificate failed verification",
            Some(domain),
            total_steps,
            peak_terms,
        ));
    }
    let cert = PolyCertificate {
        domain: domain.clone(),
        steps: all_steps,
        final_remainder_zero: true,
        verified: true,
    };
    Ok(PolySecResult {
        verdict: PolySecVerdict::Equivalent,
        domain: Some(domain),
        rewrite_steps: total_steps,
        peak_terms,
        certificate: Some(cert),
    })
}

/// Check algebraic equivalence of two combinational word-level nodes `spec_id`
/// and `impl_id` inside `model`.
pub fn check_btor2_pair(
    model: &Model,
    spec_id: u32,
    impl_id: u32,
    cfg: &PolySecConfig,
) -> Result<PolySecResult> {
    if model.with_op(Op::Constraint).next().is_some() {
        return Ok(fallback(
            "model contains Btor2 constraints (unsupported by unconstrained PolySEC)",
            None,
            0,
            0,
        ));
    }
    check_btor2_signed_pair(model, i64::from(spec_id), i64::from(impl_id), cfg, &|| {
        false
    })
}

/// Internal pair equivalence check supporting signed Btor2 literal arguments
/// (`arg < 0` denotes bitwise negation of node `arg.unsigned_abs()`).
fn check_btor2_signed_pair(
    model: &Model,
    spec_arg: i64,
    impl_arg: i64,
    cfg: &PolySecConfig,
    stop: &dyn Fn() -> bool,
) -> Result<PolySecResult> {
    let spec_id = spec_arg.unsigned_abs() as u32;
    let impl_id = impl_arg.unsigned_abs() as u32;
    let spec_w = node_width(model, spec_id)?;
    let impl_w = node_width(model, impl_id)?;
    if spec_w != impl_w {
        bail!("spec width ({spec_w}) != impl width ({impl_w})");
    }
    let width = spec_w;
    if width == 0 || width > 128 {
        return Ok(fallback(
            format!("width {width} outside supported 1..=128 range"),
            None,
            0,
            0,
        ));
    }

    let cone = collect_cone(model, &[spec_id, impl_id]);
    // 1. Reject stateful/array ops or out-of-range intermediate widths (`> 128` bits).
    for &id in &cone {
        if stop() {
            return Ok(fallback("cancelled", None, 0, 0));
        }
        let Some(l) = model.line(id) else {
            bail!("missing cone node {id}");
        };
        if matches!(l.op, Op::State | Op::Read | Op::Write) {
            return Ok(fallback(
                format!("cone contains stateful/array op `{}` at n{id}", l.op.name()),
                None,
                0,
                0,
            ));
        }
        let nw = node_width(model, id)?;
        if nw == 0 || nw > 128 {
            return Ok(fallback(
                format!("intermediate node n{id} width {nw} outside supported 1..=128 range"),
                None,
                0,
                0,
            ));
        }
    }

    // 2. Fast GF(2) path when the entire cone is pure GF(2) linear/coding logic.
    if gf2_btor::is_pure_gf2_cone(model, &cone) {
        return gf2_btor::run_btor2_gf2(model, &cone, spec_arg, impl_arg, width, stop);
    }

    // 3. Modular arithmetic Gröbner-basis rewriting over Z_{2^w}.
    zmod::run_btor2_zmod2w(model, &cone, spec_arg, impl_arg, width, cfg, stop)
}

pub(crate) fn fallback(
    reason: impl Into<String>,
    domain: Option<AlgebraicDomain>,
    rewrite_steps: usize,
    peak_terms: usize,
) -> PolySecResult {
    PolySecResult {
        verdict: PolySecVerdict::FallbackNeeded {
            reason: reason.into(),
        },
        domain,
        rewrite_steps,
        peak_terms,
        certificate: None,
    }
}

pub(crate) fn node_width(model: &Model, id: u32) -> Result<u32> {
    let line = model.line(id).ok_or_else(|| anyhow!("missing node {id}"))?;
    let sort_id = line.sort.ok_or_else(|| anyhow!("node {id} has no sort"))?;
    match model.sort(sort_id) {
        Some(Sort::BitVec(w)) => Ok(w),
        _ => bail!("node {id} is not a bit-vector"),
    }
}

fn collect_cone(model: &Model, roots: &[u32]) -> Vec<u32> {
    let mut visited = HashSet::new();
    let mut stack: Vec<u32> = roots.to_vec();
    while let Some(id) = stack.pop() {
        if !visited.insert(id) {
            continue;
        }
        if let Some(line) = model.line(id) {
            for &arg in &line.args {
                stack.push(arg.unsigned_abs() as u32);
            }
        }
    }
    let mut ordered: Vec<u32> = visited.into_iter().collect();
    ordered.sort_unstable();
    ordered
}

pub(crate) fn parse_const_u128(line: &Line, width: u32) -> Result<u128> {
    if width == 0 || width > 128 {
        bail!("constant width {width} out of 1..=128");
    }
    let mask = mod_mask(width);
    match line.op {
        Op::Zero => Ok(0),
        Op::One => Ok(1 & mask),
        Op::Ones => Ok(mask),
        Op::Const => {
            let s = line
                .nums
                .first()
                .ok_or_else(|| anyhow!("missing const digits"))?;
            Ok(u128::from_str_radix(s, 2)? & mask)
        }
        Op::Constd => {
            let s = line
                .nums
                .first()
                .ok_or_else(|| anyhow!("missing constd digits"))?;
            if let Some(rest) = s.strip_prefix('-') {
                let mag: u128 = rest.parse()?;
                Ok(0u128.wrapping_sub(mag) & mask)
            } else {
                Ok(s.parse::<u128>()? & mask)
            }
        }
        Op::Consth => {
            let s = line
                .nums
                .first()
                .ok_or_else(|| anyhow!("missing consth digits"))?;
            Ok(u128::from_str_radix(s, 16)? & mask)
        }
        _ => bail!("not a constant op: {}", line.op.name()),
    }
}
