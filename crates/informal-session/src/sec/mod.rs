//! Formal Sequential & Combinational Equivalence Checking (`check_sec`).
//!
//! Compiles two SystemVerilog designs (`spec` and `imp`) via `informal_svlang`
//! and constructs a unified 2-design word-level Btor2 miter:
//! - **Sequential Equivalence Checking (`SEC`)**: ties matched primary inputs
//!   (`shared.<port>`) and power-on uninitialized matched registers at step 0,
//!   steps both state machines under shared reset & environment assumptions,
//!   supports retimed/pipelined implementations via `-latency N` shift-register
//!   alignment, and proves `spec.<out>(t - N) == imp.<out>(t)` across all
//!   reachable post-reset cycles (`t >= reset_steps + N`).
//! - **Combinational Equivalence Checking (`LEC`, `-lec`)**: cuts matched state
//!   registers into shared free keypoint inputs (`keypoint.<reg>`) and checks
//!   1-step combinational equivalence of every matched next-state cone
//!   (`lec_reg_<reg>`) and primary output cone (`lec_out_<port>`).
//!
//! Falsified checks replay witnesses into side-by-side `shared.*` / `spec.*` /
//! `imp.*` VCD traces (`<workdir>/<check>.vcd`) and keep `<workdir>/<check>.trace.btor2`
//! so `why_cex` slices the exact diverging paths across both designs.

mod batch;
mod miter_2val;
mod miter_dual_rail;
mod prove;

pub use batch::{
    run_mutant_batch, run_mutant_batch_with_options, MutantBatchEntry, MutantBatchOptions,
    MutantBatchReport, MutantBatchSpec, MutantSecVerdict, SEC_BATCH_REPORT_SCHEMA_VERSION,
};
pub(crate) use prove::prove_sec_from_btor;
pub use prove::{format_report, prove_sec};

use crate::session::Session;
use informal_ir::{Model, Op, Sort};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

/// Verification status of one SEC or LEC output/state equivalence check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SecStatus {
    /// Check has not been proved yet.
    Unprocessed,
    /// Equivalence proved across all reachable post-reset cycles (or all combinational inputs for LEC).
    Proven,
    /// Counterexample demonstrating a mismatch between `spec` and `imp`.
    Cex {
        /// Counterexample depth in clock cycles, if known.
        depth: Option<u32>,
    },
    /// Solver did not reach a definitive verdict.
    Undetermined,
    /// Setup, compilation, or miter-construction error.
    Error(String),
}

impl SecStatus {
    /// Returns the short lowercase status word used in CLI tables and JSON.
    pub fn word(&self) -> &'static str {
        match self {
            Self::Unprocessed => "unprocessed",
            Self::Proven => "proven",
            Self::Cex { .. } => "cex",
            Self::Undetermined => "undetermined",
            Self::Error(_) => "error",
        }
    }
}

/// One paired output or next-state equivalence obligation and its latest result.
#[derive(Debug, Clone, Serialize)]
pub struct SecCheck {
    /// Unique check identifier (e.g. `sec_out_data` or `lec_reg_cnt`).
    pub name: String,
    /// `"sec_output"`, `"lec_state"`, or `"lec_output"`.
    pub kind: String,
    /// Specification-side signal path.
    pub spec_sig: String,
    /// Implementation-side signal path.
    pub imp_sig: String,
    /// Bit width of the compared signal.
    pub width: u32,
    /// Implementation latency offset relative to `spec`, in clock cycles.
    pub latency: u32,
    /// Latest verification verdict.
    pub status: SecStatus,
    /// Name of the deciding verification engine, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    /// Elapsed wall-clock time in milliseconds.
    pub ms: u128,
    /// Path to replayed side-by-side counterexample VCD when `status` is [`SecStatus::Cex`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace: Option<String>,
}

/// How X/Z constant bits (`'x`, out-of-range array reads, uninitialized flops) are modelled
/// in the equivalence miter.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SecXMode {
    /// Keep X/Z constant bits as independent free inputs on each side (default).
    #[default]
    Free,
    /// Lower X/Z constant bits as 0 on both `spec` and `imp`.
    Zero,
    /// Lower X/Z constant bits as 0 on `spec` only (checks that `imp` refines `spec`'s X sites to 0).
    GoldZero,
    /// Keep X/Z constant bits free, but share matching `<prefix>_x_<k>` inputs of equal width
    /// across `spec` and `imp` so identical designs agree even on X sites.
    Share,
    /// RTL X-as-don't-care mode via exact 4-state dual-rail `(val, xmask)` encoding:
    /// wherever `spec` is X, `imp` may take any deterministic 2-state value; wherever `spec`
    /// is known, `imp` must be known and equal to `spec`.
    CareSet,
    /// Strict 4-state dual-rail equivalence mode via exact `(val, xmask)` encoding:
    /// every output bit must match in both X-ness (`spec_x == imp_x`) and known value.
    DualRail,
}

impl SecXMode {
    /// Parses a `-x_mode` CLI string into a [`SecXMode`].
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "free" => Ok(Self::Free),
            "zero" => Ok(Self::Zero),
            "gold_zero" | "gold-zero" => Ok(Self::GoldZero),
            "share" => Ok(Self::Share),
            "care_set" | "care-set" | "x_care_set" | "x-care-set" | "dont_care" | "dont-care" => {
                Ok(Self::CareSet)
            }
            "dual_rail" | "dual-rail" | "strict_dual_rail" | "strict-dual-rail" => {
                Ok(Self::DualRail)
            }
            other => Err(format!(
                "check_sec: unknown -x_mode `{other}` (expected free, zero, gold_zero, share, care_set, or dual_rail)"
            )),
        }
    }

    /// Returns the canonical snake_case string representation of this X-handling mode.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Free => "free",
            Self::Zero => "zero",
            Self::GoldZero => "gold_zero",
            Self::Share => "share",
            Self::CareSet => "care_set",
            Self::DualRail => "dual_rail",
        }
    }
}

/// Configuration for a two-design SEC/LEC setup (`check_sec -setup`).
#[derive(Debug, Clone, Default, Serialize)]
pub struct SecSetup {
    /// Specification SystemVerilog source files.
    pub spec_files: Vec<PathBuf>,
    /// Specification top module name.
    pub spec_top: Option<String>,
    /// Preprocessor macros (`-D`) for compiling `spec`.
    pub spec_defines: Vec<(String, Option<String>)>,
    /// Include search directories (`-I`) for compiling `spec`.
    pub spec_incdirs: Vec<PathBuf>,
    /// Top-level parameter overrides (`-G`) for `spec`.
    pub spec_params: Vec<(String, String)>,
    /// Implementation SystemVerilog source files.
    pub imp_files: Vec<PathBuf>,
    /// Implementation top module name.
    pub imp_top: Option<String>,
    /// Preprocessor macros (`-D`) for compiling `imp`.
    pub imp_defines: Vec<(String, Option<String>)>,
    /// Include search directories (`-I`) for compiling `imp`.
    pub imp_incdirs: Vec<PathBuf>,
    /// Top-level parameter overrides (`-G`) for `imp`.
    pub imp_params: Vec<(String, String)>,
    /// Optional explicit clock signal name.
    pub clock: Option<String>,
    /// Optional explicit reset expression.
    pub reset: Option<String>,
    /// True for combinational keypoint LEC (`-lec`); false for sequential SEC.
    pub lec: bool,
    /// Default implementation latency offset relative to `spec`, in clock cycles.
    pub latency: u32,
    /// X/Z modeling mode for the equivalence miter.
    #[serde(default)]
    pub x_mode: SecXMode,
    /// Explicit `(spec_input, imp_input)` pairing overrides.
    pub input_map: Vec<(String, String)>,
    /// Explicit `(spec_output, imp_output)` pairing overrides.
    pub output_map: Vec<(String, String)>,
    /// Explicit `(spec_state, imp_state)` keypoint/step-0 pairing overrides.
    pub state_map: Vec<(String, String)>,
    /// Per-output latency overrides keyed by specification output signal name.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub output_latency: HashMap<String, u32>,
    /// Shared environment assumption expressions applied to both designs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
}

/// Persistent `check_sec` setup, compiled designs, and check results stored on [`Session`].
#[derive(Debug, Clone, Default, Serialize)]
pub struct SecState {
    /// Active SEC/LEC setup, if configured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setup: Option<SecSetup>,
    /// Per-output/state equivalence checks from the most recent `check_sec -prove`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<SecCheck>,
    /// Most recent batched mutant SEC report (`check_sec -mutants`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_batch: Option<MutantBatchReport>,
    /// Cached compiled specification design from [`setup_sec`].
    #[serde(skip)]
    pub spec_compiled: Option<Arc<informal_svlang::CompiledDesign>>,
    /// Cached compiled implementation design from [`setup_sec`].
    #[serde(skip)]
    pub imp_compiled: Option<Arc<informal_svlang::CompiledDesign>>,
}

impl SecState {
    /// Returns true if no SEC setup, check results, or mutant batch report are present.
    pub fn is_empty(&self) -> bool {
        self.setup.is_none() && self.checks.is_empty() && self.last_batch.is_none()
    }
}

pub(super) fn strip_top<'a>(sym: &'a str, top: Option<&str>) -> &'a str {
    match top.filter(|t| !t.is_empty()) {
        Some(t) => sym
            .strip_prefix(t)
            .and_then(|r| r.strip_prefix('.'))
            .unwrap_or(sym),
        None => sym,
    }
}

pub(super) fn is_x_input(rel: &str) -> bool {
    let leaf = rel.rsplit('.').next().unwrap_or(rel);
    leaf.starts_with("informal_x_") || leaf.starts_with("svlang_x_")
}

pub(super) fn is_x_source_input(rel: &str) -> bool {
    is_x_input(rel) || rel.ends_with("_undriven")
}

pub(super) fn is_model_reset_constraint(sym: Option<&str>) -> bool {
    sym.is_some_and(|s| {
        s.ends_with("_reset") && (s.starts_with("informal") || s.starts_with("svlang"))
    })
}

pub(super) fn tick_reset_for_clocks(
    clocks: &[(String, u32, u32)],
    has_reset: bool,
) -> informal_svlang::TickReset {
    if !has_reset {
        return informal_svlang::TickReset::default();
    }
    let default_clk = (String::new(), 1u32, 0u32);
    let c0 = clocks.first().unwrap_or(&default_clk);
    let whole = |c: &(String, u32, u32)| c.2 + 2 * c.1;
    let window = clocks.iter().map(whole).max().unwrap_or(whole(c0));
    let rest = window.saturating_sub(c0.2 + c0.1);
    let cycles = rest.div_ceil(2 * c0.1) + 1;
    let distinct = clocks.iter().any(|c| c.0 != c0.0);
    let steps = if distinct {
        c0.2 + c0.1 + (cycles - 1) * 2 * c0.1
    } else {
        window
    };
    let mut by_clock = Vec::new();
    for c in clocks {
        let period = 2 * c.1;
        let shift = (period - c.2 % period) % period;
        for (posedge, last) in [(true, c.1 - 1), (false, period - 1)] {
            let edges = (0..steps).filter(|t| (t + shift) % period == last).count();
            by_clock.push((c.0.clone(), posedge, edges as u32));
        }
    }
    informal_svlang::TickReset {
        steps,
        cycles: if distinct { cycles } else { 1 },
        by_clock,
    }
}

pub(super) fn is_internal_helper(rel: &str) -> bool {
    let leaf = rel.rsplit('.').next().unwrap_or(rel);
    let has_prefixed_helper = |s: &str| {
        ["informal_", "svlang_"].iter().any(|pfx| {
            s.strip_prefix(pfx).is_some_and(|rest| {
                rest.starts_with("sva_")
                    || rest.starts_with("past_")
                    || rest.starts_with("was_")
                    || rest.starts_with("clk_")
                    || rest.starts_with("clkdata_")
                    || rest.starts_with("x_")
                    || rest.starts_with("meminit_")
                    || rest.starts_with("sec_")
                    || matches!(
                        rest,
                        "init_step" | "step" | "clock" | "clock_phase" | "reset" | "partial_init"
                    )
            })
        })
    };
    has_prefixed_helper(rel)
        || has_prefixed_helper(leaf)
        || leaf.starts_with("_sva_")
        || leaf.starts_with("_past_")
        || leaf.starts_with("_was_")
        || leaf.starts_with("_clk_")
        || leaf.starts_with("_clkdata_")
        || rel.contains("._sva_")
        || rel.contains("._past_")
        || rel.contains("._was_")
        || rel.contains("._clk_")
        || rel.contains("._clkdata_")
}

pub(super) fn sanitize_ident(raw: &str) -> String {
    crate::sym_util::sanitize_ident(raw)
}

pub(super) fn top_ports(
    design: &informal_svlang::Design,
    top: &str,
    want_outputs: bool,
) -> Vec<String> {
    design
        .hierarchy
        .iter()
        .find(|sc| sc.name == top || sc.module == top)
        .or_else(|| design.hierarchy.first())
        .map(|sc| {
            sc.signals
                .iter()
                .filter(|sig| {
                    sig.kind == "port"
                        && if want_outputs {
                            matches!(sig.dir.as_deref(), Some("output" | "inout"))
                        } else {
                            matches!(sig.dir.as_deref(), Some("input"))
                        }
                })
                .map(|sig| sig.name.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// Validates and stores `SecSetup`, inferring `spec_top` / `imp_top` when unambiguous.
pub fn setup_sec(s: &mut Session, mut setup: SecSetup) -> Result<(String, String), String> {
    if setup.clock.is_none() {
        setup.clock = s.clocks.first().map(|c| c.signal.clone());
    }
    if setup.reset.is_none() {
        setup.reset = s.reset.clone();
    }
    if s.dry_run {
        let st = setup.spec_top.clone().unwrap_or_else(|| "spec".into());
        let it = setup.imp_top.clone().unwrap_or_else(|| "imp".into());
        s.sec.setup = Some(setup);
        s.sec.checks.clear();
        s.sec.spec_compiled = None;
        s.sec.imp_compiled = None;
        return Ok((st, it));
    }
    if setup.spec_files.is_empty() || setup.imp_files.is_empty() {
        return Err("check_sec -setup: both -spec_files (or -spec) and -imp_files (or -imp) require at least one file".into());
    }

    let req_spec = informal_svlang::Request {
        files: setup.spec_files.clone(),
        defines: setup.spec_defines.clone(),
        incdirs: setup.spec_incdirs.clone(),
        top: setup.spec_top.clone(),
        params: setup.spec_params.clone(),
        skip_initial_checks: s.design.skip_initial_checks,
        isunknown_is_false: s.design.isunknown_is_false,
        strict_case_eq: s.design.strict_case_eq,
        ..Default::default()
    };
    let spec_cd = informal_svlang::compile_cached(s.sec.spec_compiled.as_ref(), &req_spec)
        .map_err(|e| format!("check_sec (spec compile errors):\nerror: {e}"))?;
    let d_spec = informal_svlang::design_from_compiled(&spec_cd, &req_spec);
    let spec_errs: Vec<String> = d_spec.errors().take(10).map(|e| e.to_string()).collect();
    if !spec_errs.is_empty() {
        return Err(format!(
            "check_sec (spec compile errors):\n{}",
            spec_errs.join("\n")
        ));
    }
    if setup.spec_top.is_none() {
        match d_spec.tops.as_slice() {
            [t] => setup.spec_top = Some(t.clone()),
            tops => {
                return Err(format!(
                    "check_sec: ambiguous spec top module {tops:?}; specify -spec_top"
                ))
            }
        }
    }

    let req_imp = informal_svlang::Request {
        files: setup.imp_files.clone(),
        defines: setup.imp_defines.clone(),
        incdirs: setup.imp_incdirs.clone(),
        top: setup.imp_top.clone(),
        params: setup.imp_params.clone(),
        skip_initial_checks: s.design.skip_initial_checks,
        isunknown_is_false: s.design.isunknown_is_false,
        strict_case_eq: s.design.strict_case_eq,
        ..Default::default()
    };
    let imp_cd = informal_svlang::compile_cached(s.sec.imp_compiled.as_ref(), &req_imp)
        .map_err(|e| format!("check_sec (imp compile errors):\nerror: {e}"))?;
    let d_imp = informal_svlang::design_from_compiled(&imp_cd, &req_imp);
    let imp_errs: Vec<String> = d_imp.errors().take(10).map(|e| e.to_string()).collect();
    if !imp_errs.is_empty() {
        return Err(format!(
            "check_sec (imp compile errors):\n{}",
            imp_errs.join("\n")
        ));
    }
    if setup.imp_top.is_none() {
        match d_imp.tops.as_slice() {
            [t] => setup.imp_top = Some(t.clone()),
            tops => {
                return Err(format!(
                    "check_sec: ambiguous imp top module {tops:?}; specify -imp_top"
                ))
            }
        }
    }

    let st = setup.spec_top.clone().unwrap_or_default();
    let it = setup.imp_top.clone().unwrap_or_default();
    s.sec.spec_compiled = Some(spec_cd);
    s.sec.imp_compiled = Some(imp_cd);
    s.sec.setup = Some(setup);
    s.sec.checks.clear();
    Ok((st, it))
}

#[derive(Debug, Clone)]
pub(super) struct DualTarget {
    pub(super) name: String,
    pub(super) kind: &'static str,
    pub(super) spec_sig: String,
    pub(super) imp_sig: String,
    pub(super) spec_ref: i64,
    pub(super) imp_ref: i64,
    pub(super) width: u32,
    pub(super) latency: u32,
}

pub(super) struct SecXMeta {
    pub(super) uninit_syms: HashSet<String>,
    pub(super) anyconst_syms: HashSet<String>,
}

impl SecXMeta {
    pub(super) fn from_lowered(l: &informal_svlang::Lowered) -> Self {
        Self {
            uninit_syms: l
                .x_sources
                .uninit_states
                .iter()
                .map(|x| x.symbol.clone())
                .collect(),
            anyconst_syms: l.anyconst_states.iter().map(|x| x.symbol.clone()).collect(),
        }
    }

    pub(super) fn is_uninit_x(&self, raw: &str) -> bool {
        !self.anyconst_syms.contains(raw) && self.uninit_syms.contains(raw)
    }
}

pub(super) struct DualMiterInputs<'a> {
    pub(super) m_spec: &'a Model,
    pub(super) spec_top: &'a str,
    pub(super) m_imp: &'a Model,
    pub(super) imp_top: &'a str,
    pub(super) input_pairs: &'a [(u32, u32, String)],
    pub(super) state_pairs: &'a [(u32, u32, String)],
    pub(super) spec_x_meta: Option<&'a SecXMeta>,
    pub(super) imp_x_meta: Option<&'a SecXMeta>,
    pub(super) lec: bool,
    pub(super) skip_steps: u32,
    pub(super) spec_half_cycle: bool,
    pub(super) imp_half_cycle: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StateSortKey {
    BitVec(u32),
    Array { index_width: u32, elem_width: u32 },
}

pub(super) fn state_sort_key(m: &Model, sort_id: u32) -> Option<StateSortKey> {
    match m.sort(sort_id)? {
        Sort::BitVec(w) => Some(StateSortKey::BitVec(w)),
        Sort::Array { index, element } => Some(StateSortKey::Array {
            index_width: m.width(index)?,
            elem_width: m.width(element)?,
        }),
    }
}

pub(super) fn find_input_line(m: &Model, top: &str, name: &str) -> Option<(u32, u32, String)> {
    let rel_target = strip_top(name.trim(), Some(top));
    let split_target = format!("{rel_target}$in");
    for cand in [rel_target, split_target.as_str()] {
        for l in m.with_op(Op::Input) {
            let Some(sym) = l.symbol.as_deref() else {
                continue;
            };
            let rel = strip_top(sym, Some(top));
            if rel == cand {
                let w = l.sort.and_then(|s| m.width(s))?;
                return Some((l.id, w, rel.to_string()));
            }
        }
    }
    None
}

pub(super) fn find_state_line(
    m: &Model,
    top: &str,
    name: &str,
) -> Option<(u32, Option<StateSortKey>, String)> {
    let rel_target = strip_top(name.trim(), Some(top));
    for l in m.with_op(Op::State) {
        let Some(sym) = l.symbol.as_deref() else {
            continue;
        };
        let rel = strip_top(sym, Some(top));
        if rel == rel_target {
            let sk = l.sort.and_then(|s| state_sort_key(m, s));
            return Some((l.id, sk, rel.to_string()));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn design_with_output(top: &str, out_port: &str) -> informal_svlang::Design {
        informal_svlang::Design {
            ok: true,
            tops: vec![top.to_string()],
            hierarchy: vec![informal_svlang::Scope {
                path: top.to_string(),
                name: top.to_string(),
                module: top.to_string(),
                signals: vec![informal_svlang::ScopeSignal {
                    name: out_port.to_string(),
                    width: 8,
                    kind: "port".to_string(),
                    dir: Some("output".to_string()),
                }],
                children: Vec::new(),
            }],
            ..Default::default()
        }
    }

    #[test]
    fn inf_h2_lec_one_sided_next_errors_and_does_not_cut() {
        // Spec defines `next` on state `q` (`q' = d`); Imp leaves `q` without `next`.
        let spec_btor = "\
1 sort bitvec 8
2 input 1 top.d
3 state 1 top.q
4 next 1 3 2
; informal-trace-outputs
5 output 3 top.y
";
        let imp_btor = "\
1 sort bitvec 8
2 input 1 top.d
3 state 1 top.q
; informal-trace-outputs
4 output 3 top.y
";
        let work =
            std::env::temp_dir().join(format!("informal-inf-h2-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&work);
        let mut s = Session::new(Vec::new(), work.clone());
        let d_spec = design_with_output("top", "y");
        let d_imp = design_with_output("top", "y");
        let setup = SecSetup {
            spec_top: Some("top".into()),
            imp_top: Some("top".into()),
            lec: true,
            ..Default::default()
        };

        for (lhs, rhs, tag) in [
            (spec_btor, imp_btor, "spec_has_next_imp_missing"),
            (imp_btor, spec_btor, "imp_has_next_spec_missing"),
        ] {
            let checks = prove_sec_from_btor(
                &mut s,
                &setup,
                "top",
                "top",
                &d_spec,
                &d_imp,
                lhs,
                rhs,
                None,
                Some(Duration::from_secs(5)),
            )
            .expect("prove_sec_from_btor");
            let reg_chk = checks
                .iter()
                .find(|c| c.name == "lec_reg_q")
                .unwrap_or_else(|| panic!("{tag}: expected lec_reg_q check, got {checks:?}"));
            assert!(
                matches!(reg_chk.status, SecStatus::Error(_)),
                "{tag}: one-sided Op::Next must emit SecStatus::Error, got {reg_chk:?}"
            );
            assert!(
                !checks.iter().all(|c| c.status == SecStatus::Proven),
                "{tag}: one-sided Op::Next must NOT prove all LEC checks: {checks:?}"
            );
        }
        let _ = std::fs::remove_dir_all(&work);
    }
}
