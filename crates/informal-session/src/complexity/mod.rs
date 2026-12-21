//! Formal COI Complexity Analysis, Blackbox Assistant, Setup Lint, & Counter Abstraction
//! (`get_fv_complexity`, `blackbox_assistant`, `check_fv_setup`, `report_fv_setup`,
//! `get_reset_info`, and `abstract -counter` / `report_abstractions` / `set_abstractions`).

mod analysis;
mod counter_abs;
mod memory_abs;
mod setup;

pub use analysis::{blackbox_assistant, format_bbox_advice, format_complexity, fv_complexity};
pub use counter_abs::{apply_counter_abstractions, format_abstractions};
pub use memory_abs::{
    apply_memory_abstractions, concretize_cex_on_concrete_model, format_memory_abstractions,
};
pub use setup::{check_fv_setup, format_setup_report};

use informal_ir::{Model, Op, Sort};
use serde::Serialize;
use std::collections::{HashMap, HashSet};

/// Sound over-approximate counter-jump abstraction (`abstract -counter`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CounterAbstraction {
    /// Signal path relative to `top` (e.g. `cnt` or `u_tmr.cnt`).
    pub signal: String,
    /// Optional threshold `K`: when set, the counter may jump forward to `K - 1`
    /// whenever `cnt < K - 1`; when `None`, the counter may jump to any width-valid value.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub threshold: Option<u64>,
}

/// Sound reduced-address / tracked-address SRAM memory abstraction (`abstract -memory`).
///
/// Replaces an unpacked `Sort::Array(BitVec(AW), BitVec(DW))` memory state with
/// `tracked_slots` frozen symbolic address registers and corresponding data word
/// registers. Writes matching a tracked address update its slot; reads matching
/// a tracked address return the exact tracked word, and misses return an
/// unconstrained primary input (sound over-approximation of all `2^AW` words).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MemoryAbstraction {
    /// Array signal path relative to `top` (e.g. `mem` or `u_sram.mem`).
    pub signal: String,
    /// Number of simultaneously tracked symbolic address slots (`>= 1`).
    pub tracked_slots: usize,
}

/// Outcome of checking whether an abstract counterexample trace concretizes on
/// the unabstracted concrete model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CexConcretization {
    /// Concrete primary-input sequence drives the concrete design to a target bad
    /// state (and replays cleanly on the concrete model).
    Genuine {
        /// Counterexample depth in clock cycles.
        depth: usize,
        /// Verified trace certificate on the concrete model.
        #[serde(skip)]
        certificate: informal_engine::Certificate,
    },
    /// No concrete execution under the abstract primary-input sequence violates
    /// the property; the abstract CEX depended on an over-approximated value.
    Spurious {
        /// Human-readable explanation of why the abstract CEX did not concretize.
        reason: String,
    },
}

/// Per-instance sequential, memory, and wide-arithmetic complexity summary.
#[derive(Debug, Clone, Serialize)]
pub struct InstanceComplexity {
    /// Hierarchical instance path.
    pub instance: String,
    /// Module definition name.
    pub module: String,
    /// Number of state registers owned by this instance.
    pub flops: usize,
    /// Total register bit count owned by this instance.
    pub flop_bits: u64,
    /// Number of array/memory states owned by this instance.
    pub memories: usize,
    /// Total memory bit capacity owned by this instance.
    pub memory_bits: u64,
    /// Count of wide (`>= 16`-bit) arithmetic operators attributed to this instance.
    pub wide_arith: usize,
}

/// Per-property backward cone-of-influence complexity summary.
#[derive(Debug, Clone, Serialize)]
pub struct PropertyComplexity {
    /// Fully qualified property name.
    pub property: String,
    /// State register count in the property's backward cone.
    pub flops: usize,
    /// Total state register bit-width in the backward cone.
    pub flop_bits: u64,
    /// Primary input count in the backward cone.
    pub inputs: usize,
    /// Total primary input bit-width in the backward cone.
    pub input_bits: u64,
    /// Memory array count in the backward cone.
    pub memories: usize,
    /// Total memory capacity in bits in the backward cone.
    pub memory_bits: u64,
    /// Wide arithmetic operator count in the backward cone.
    pub wide_arith: usize,
}

/// Full formal COI complexity report returned by [`fv_complexity`].
#[derive(Debug, Clone, Serialize)]
pub struct ComplexityReport {
    /// Top module name analyzed.
    pub top: String,
    /// Total bitvector state registers in the model.
    pub total_flops: usize,
    /// Total bitvector state bits in the model.
    pub total_flop_bits: u64,
    /// Total primary inputs in the model.
    pub total_inputs: usize,
    /// Total primary input bits in the model.
    pub total_input_bits: u64,
    /// Total memory arrays in the model.
    pub total_memories: usize,
    /// Total memory capacity in bits.
    pub total_memory_bits: u64,
    /// Total wide (`>= 16`-bit) arithmetic operations in the model.
    pub wide_arith_ops: usize,
    /// Maximum bit width of any wide arithmetic operation.
    pub max_wide_arith_width: u32,
    /// Maximum word depth of any memory array.
    pub max_memory_words: u64,
    /// Per-instance breakdown sorted by state/memory size.
    pub instances: Vec<InstanceComplexity>,
    /// Per-property COI breakdown.
    pub properties: Vec<PropertyComplexity>,
}

/// One complexity-reduction suggestion generated by [`blackbox_assistant`].
#[derive(Debug, Clone, Serialize)]
pub struct BboxSuggestion {
    /// Recommendation category (e.g. `"bbox_i"`, `"bbox_mul"`, `"abstract_memory"`).
    pub kind: &'static str,
    /// Target instance path, signal name, or threshold.
    pub target: String,
    /// Ready-to-run Tcl command implementing the suggestion.
    pub command: String,
    /// Rationale explaining the complexity bottleneck.
    pub reason: String,
    /// Estimated state or memory bit impact.
    pub impact_bits: u64,
}

/// Advice report returned by [`blackbox_assistant`].
#[derive(Debug, Clone, Serialize)]
pub struct BboxAdvice {
    /// State/memory bit threshold used to flag candidates.
    pub threshold_bits: u64,
    /// True when the suggestions were automatically applied to the session.
    pub applied: bool,
    /// Ordered list of complexity-reduction suggestions.
    pub suggestions: Vec<BboxSuggestion>,
}

/// One diagnostic finding emitted by [`check_fv_setup`].
#[derive(Debug, Clone, Serialize)]
pub struct SetupFinding {
    /// Severity label (`"error"`, `"warning"`, or `"info"`).
    pub severity: &'static str,
    /// Short machine-readable finding code.
    pub code: &'static str,
    /// Human-readable diagnostic description.
    pub message: String,
}

/// Reset configuration summary included in [`SetupReport`].
#[derive(Debug, Clone, Serialize)]
pub struct ResetSummary {
    /// Active reset expression configured in the session, if any.
    pub configured_reset: Option<String>,
    /// Reset signals inferred from the elaborated RTL.
    pub rtl_resets: Vec<informal_svlang::ResetInfo>,
    /// Count of sequential flops without an explicit RTL reset.
    pub resetless_flops: usize,
}

/// Formal setup audit report returned by [`check_fv_setup`].
#[derive(Debug, Clone, Serialize)]
pub struct SetupReport {
    /// Whether the design has been elaborated.
    pub elaborated: bool,
    /// Selected top module name, if any.
    pub top: Option<String>,
    /// Clock signals configured via `clock`.
    pub configured_clocks: Vec<String>,
    /// Clock signals inferred from the elaborated RTL.
    pub rtl_clocks: Vec<informal_svlang::ClockInfo>,
    /// Summary of configured vs. inferred resets.
    pub reset: ResetSummary,
    /// Count of undriven internal signals detected during elaboration.
    pub undriven_signals: usize,
    /// Active black-box modules and instances.
    pub black_boxes: Vec<String>,
    /// Active `stopat` cut points in the current task.
    pub cut_points: Vec<String>,
    /// Active counter abstractions.
    pub counter_abstractions: Vec<CounterAbstraction>,
    /// Helper assumptions promoted from proven assertions (`assume -from_assert`).
    pub helper_assumptions: Vec<String>,
    /// Properties containing unsupported constructs or compilation errors.
    pub unsupported_properties: Vec<String>,
    /// Actionable setup audit findings.
    pub findings: Vec<SetupFinding>,
}

pub(super) fn is_helper_sym(sym: &str) -> bool {
    let leaf = sym.rsplit('.').next().unwrap_or(sym);
    sym.starts_with("informal_")
        || leaf.starts_with("informal_")
        || leaf.starts_with("_sva_")
        || leaf.starts_with("_past_")
        || leaf.starts_with("_was_")
        || leaf.starts_with("_clk_")
}

pub(super) fn is_wide_arith(op: Op) -> bool {
    matches!(
        op,
        Op::Mul | Op::Udiv | Op::Sdiv | Op::Urem | Op::Srem | Op::Smod
    )
}

pub(super) fn array_shape(m: &Model, sort_id: u32) -> Option<(u64, u32)> {
    match m.sort(sort_id)? {
        Sort::Array { index, element } => {
            let aw = m.width(index)?;
            let dw = m.width(element)?;
            let words = 1u64.checked_shl(aw).unwrap_or(u64::MAX);
            Some((words, dw))
        }
        Sort::BitVec(_) => None,
    }
}

pub(super) fn collect_coi_nodes(
    m: &Model,
    roots: &[u32],
    next_map: &HashMap<u32, Vec<u32>>,
) -> HashSet<u32> {
    let mut seen: HashSet<u32> = HashSet::new();
    let mut stack: Vec<u32> = roots.to_vec();
    // Also include active constraints so COI reflects environment fan-in.
    for c in m.with_op(Op::Constraint) {
        if let Some(&arg) = c.args.first() {
            stack.push(arg.unsigned_abs() as u32);
        }
    }
    while let Some(nid) = stack.pop() {
        if !seen.insert(nid) {
            continue;
        }
        let Some(l) = m.line(nid) else { continue };
        for &a in &l.args {
            stack.push(a.unsigned_abs() as u32);
        }
        if l.op == Op::State {
            if let Some(nxts) = next_map.get(&nid) {
                stack.extend(nxts.iter().copied());
            }
        }
    }
    seen
}

pub(super) fn owning_instance<'a>(sym: &'a str, inst_paths: &[&'a str], top: &'a str) -> &'a str {
    let mut best = top;
    for &ip in inst_paths {
        if sym.strip_prefix(ip).is_some_and(|r| r.starts_with('.')) && ip.len() > best.len() {
            best = ip;
        }
    }
    best
}
