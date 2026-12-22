//! Automatic control / datapath partitioning (`S_c`, `S_d`, `P_rel`) and
//! sound over-approximating control abstraction over word-level Btor2 models.

use anyhow::{anyhow, Result};
use informal_ir::{extract_from_btor2, Entry, Line, Model, Op, Sort};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

/// Configuration for control/datapath state partitioning.
#[derive(Debug, Clone)]
pub struct PartitionConfig {
    /// Minimum bit-vector width for automatic datapath classification.
    pub min_datapath_width: u32,
    /// Classify pointer/counter-named states as datapath even if narrower.
    pub include_named_counters: bool,
    /// Explicit state IDs forced into the datapath partition.
    pub force_datapath: Vec<u32>,
    /// Explicit state IDs forced into the control partition.
    pub force_control: Vec<u32>,
}

impl Default for PartitionConfig {
    fn default() -> Self {
        Self {
            min_datapath_width: 8,
            include_named_counters: true,
            force_datapath: Vec::new(),
            force_control: Vec::new(),
        }
    }
}

/// An RTL-native 1-bit comparator bridging datapath state `S_d` to control `S_c`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InterfacePred {
    /// Original Btor2 line ID of the 1-bit comparator.
    pub line_id: u32,
    /// Comparator operator (`Eq`, `Neq`, `Ult`, `Ulte`, `Ugt`, `Ugte`, ...).
    pub op: String,
    /// Human-readable expression summary.
    pub label: String,
    /// Datapath state IDs in this predicate's combinational fanin cone.
    pub datapath_deps: Vec<u32>,
}

/// Control/datapath partition of a word-level Btor2 model.
#[derive(Debug, Clone, Serialize)]
pub struct SplitPartition {
    /// Btor2 state IDs assigned to the bit-level control partition `S_c`.
    pub control_sids: Vec<u32>,
    /// Btor2 state IDs assigned to the word-level datapath partition `S_d`.
    pub datapath_sids: Vec<u32>,
    /// 1-bit interface comparators `P_rel` bridging `S_d` into `S_c`.
    pub interface_preds: Vec<InterfacePred>,
    /// Map from Btor2 state ID to canonical signal name.
    pub state_names: BTreeMap<u32, String>,
    /// Map from Btor2 state ID to bit-vector width (or element width for arrays).
    pub state_widths: BTreeMap<u32, u32>,
}

/// A proved relational axiom over `(S_c, P_rel)` injected into the abstract
/// control model as a sound Btor2 `constraint`.
///
/// Equality and hashing ignore the provenance `reason` string so semantically
/// identical axioms proved via different paths deduplicate cleanly.
#[derive(Debug, Clone, Serialize)]
pub enum ProvedAxiom {
    /// Always holds: `(lhs_id == lhs_val) => (rhs_id == rhs_val)` in every state.
    Implies {
        /// Original Btor2 node ID of the antecedent 1-bit signal.
        lhs_id: u32,
        /// Required boolean polarity of `lhs_id`.
        lhs_val: bool,
        /// Original Btor2 node ID of the consequent 1-bit signal.
        rhs_id: u32,
        /// Implied boolean polarity of `rhs_id`.
        rhs_val: bool,
        /// Provenance tag explaining how the axiom was established.
        reason: String,
    },
    /// Always holds: `node_id == value` in every reachable state.
    AlwaysConst {
        /// Original Btor2 node ID of the 1-bit predicate or control bit.
        node_id: u32,
        /// Constant boolean value proved invariant across all reachable states.
        value: bool,
        /// Provenance tag explaining how the axiom was established.
        reason: String,
    },
    /// Holds in frame 0 (initial state): `init_cycle => (node_id == value)`.
    InitConst {
        /// Original Btor2 node ID of the 1-bit predicate or control bit.
        node_id: u32,
        /// Constant boolean value proved at frame 0.
        value: bool,
        /// Provenance tag explaining how the axiom was established.
        reason: String,
    },
}

impl PartialEq for ProvedAxiom {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Implies {
                    lhs_id: a1,
                    lhs_val: v1,
                    rhs_id: b1,
                    rhs_val: w1,
                    ..
                },
                Self::Implies {
                    lhs_id: a2,
                    lhs_val: v2,
                    rhs_id: b2,
                    rhs_val: w2,
                    ..
                },
            ) => (a1, v1, b1, w1) == (a2, v2, b2, w2),
            (
                Self::AlwaysConst {
                    node_id: n1,
                    value: v1,
                    ..
                },
                Self::AlwaysConst {
                    node_id: n2,
                    value: v2,
                    ..
                },
            ) => (n1, v1) == (n2, v2),
            (
                Self::InitConst {
                    node_id: n1,
                    value: v1,
                    ..
                },
                Self::InitConst {
                    node_id: n2,
                    value: v2,
                    ..
                },
            ) => (n1, v1) == (n2, v2),
            _ => false,
        }
    }
}

impl Eq for ProvedAxiom {}

impl std::hash::Hash for ProvedAxiom {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self).hash(state);
        match self {
            Self::Implies {
                lhs_id,
                lhs_val,
                rhs_id,
                rhs_val,
                ..
            } => {
                lhs_id.hash(state);
                lhs_val.hash(state);
                rhs_id.hash(state);
                rhs_val.hash(state);
            }
            Self::AlwaysConst { node_id, value, .. } | Self::InitConst { node_id, value, .. } => {
                node_id.hash(state);
                value.hash(state);
            }
        }
    }
}

impl ProvedAxiom {
    /// Format this axiom as a concise human-readable string for reports.
    pub fn description(&self) -> String {
        match self {
            ProvedAxiom::Implies {
                lhs_id,
                lhs_val,
                rhs_id,
                rhs_val,
                reason,
            } => format!(
                "({}n{lhs_id} => {}n{rhs_id}) [{reason}]",
                if *lhs_val { "" } else { "!" },
                if *rhs_val { "" } else { "!" },
            ),
            ProvedAxiom::AlwaysConst {
                node_id,
                value,
                reason,
            } => format!("(n{node_id} == {}) [{reason}]", usize::from(*value)),
            ProvedAxiom::InitConst {
                node_id,
                value,
                reason,
            } => format!("(init: n{node_id} == {}) [{reason}]", usize::from(*value)),
        }
    }
}

/// Sound over-approximating abstract control model built from a concrete `Model`.
#[derive(Debug, Clone)]
pub struct AbstractModel {
    /// Parsed abstract Btor2 model.
    pub model: Model,
    /// Abstract Btor2 text.
    pub btor2_text: String,
    /// Original concrete node ID -> abstract Btor2 node ID (for kept nodes and
    /// abstracted interface predicate inputs).
    pub id_map: HashMap<u32, u32>,
    /// Datapath state IDs currently abstracted in this model.
    pub abstracted_sids: BTreeSet<u32>,
}

fn is_comparator(op: Op) -> bool {
    matches!(
        op,
        Op::Eq
            | Op::Neq
            | Op::Ult
            | Op::Ulte
            | Op::Ugt
            | Op::Ugte
            | Op::Slt
            | Op::Slte
            | Op::Sgt
            | Op::Sgte
    )
}

/// Partition a word-level Btor2 `Model` into control states `S_c`, datapath
/// states `S_d`, and interface predicate comparators `P_rel`.
pub fn partition_model(model: &Model, cfg: &PartitionConfig) -> SplitPartition {
    let raw = informal_ir::print(model);
    let svmeta = extract_from_btor2("top", model, raw.as_bytes());
    let meta_dp: HashSet<u32> = svmeta.partitions.datapath_sids.iter().copied().collect();
    let force_dp: HashSet<u32> = cfg.force_datapath.iter().copied().collect();
    let force_ctrl: HashSet<u32> = cfg.force_control.iter().copied().collect();

    let mut state_names = BTreeMap::new();
    let mut state_widths = BTreeMap::new();
    let mut control_sids = Vec::new();
    let mut datapath_sids = Vec::new();

    for line in model.lines() {
        if line.op != Op::State {
            continue;
        }
        let name = line
            .symbol
            .clone()
            .unwrap_or_else(|| format!("state_{}", line.id));
        let (width, is_array) = match line.sort.and_then(|s| model.sort(s)) {
            Some(Sort::BitVec(w)) => (w, false),
            Some(Sort::Array { element, .. }) => (model.width(element).unwrap_or(1), true),
            None => (1, false),
        };
        state_names.insert(line.id, name);
        state_widths.insert(line.id, width);

        let is_dp = if force_ctrl.contains(&line.id) {
            false
        } else if force_dp.contains(&line.id) || is_array || width >= cfg.min_datapath_width {
            true
        } else {
            cfg.include_named_counters && meta_dp.contains(&line.id) && width > 1
        };

        if is_dp {
            datapath_sids.push(line.id);
        } else {
            control_sids.push(line.id);
        }
    }

    let dp_set: HashSet<u32> = datapath_sids.iter().copied().collect();
    // Track which datapath states flow into each combinational node (in topological order).
    let mut dp_deps: HashMap<u32, BTreeSet<u32>> = HashMap::new();
    let mut interface_preds = Vec::new();

    for line in model.lines() {
        if line.op == Op::State {
            if dp_set.contains(&line.id) {
                let mut s = BTreeSet::new();
                s.insert(line.id);
                dp_deps.insert(line.id, s);
            }
            continue;
        }
        if matches!(
            line.op,
            Op::Init | Op::Next | Op::Bad | Op::Constraint | Op::Fair | Op::Justice | Op::Output
        ) {
            continue;
        }
        let mut deps = BTreeSet::new();
        for &arg in &line.args {
            let aid = arg.unsigned_abs() as u32;
            if let Some(d) = dp_deps.get(&aid) {
                deps.extend(d.iter().copied());
            }
        }
        if deps.is_empty() {
            continue;
        }
        let is_one_bit = line
            .sort
            .and_then(|s| model.width(s))
            .is_some_and(|w| w == 1);
        if is_comparator(line.op) && is_one_bit {
            let label = format_pred_label(model, line, &state_names);
            interface_preds.push(InterfacePred {
                line_id: line.id,
                op: line.op.name().to_string(),
                label,
                datapath_deps: deps.into_iter().collect(),
            });
            // Stop taint propagation at interface predicates: downstream logic
            // sees only the 1-bit predicate wire.
        } else {
            dp_deps.insert(line.id, deps);
        }
    }

    SplitPartition {
        control_sids,
        datapath_sids,
        interface_preds,
        state_names,
        state_widths,
    }
}

fn format_pred_label(model: &Model, line: &Line, state_names: &BTreeMap<u32, String>) -> String {
    if let Some(sym) = &line.symbol {
        return sym.clone();
    }
    let fmt_arg = |a: i64| -> String {
        let neg = if a < 0 { "!" } else { "" };
        let id = a.unsigned_abs() as u32;
        if let Some(name) = state_names.get(&id) {
            return format!("{neg}{name}");
        }
        if let Some(l) = model.line(id) {
            if let Some(sym) = &l.symbol {
                return format!("{neg}{sym}");
            }
            match l.op {
                Op::Zero => return format!("{neg}0"),
                Op::One => return format!("{neg}1"),
                Op::Constd | Op::Const | Op::Consth => {
                    if let Some(n) = l.nums.first() {
                        return format!("{neg}{n}");
                    }
                }
                _ => {}
            }
        }
        format!("{neg}n{id}")
    };
    if line.args.len() == 2 {
        format!(
            "{}({}, {})",
            line.op.name(),
            fmt_arg(line.args[0]),
            fmt_arg(line.args[1])
        )
    } else {
        format!("{}(n{})", line.op.name(), line.id)
    }
}

/// Build a sound over-approximating abstract Btor2 model where every state in
/// `abstract_sids` is removed and its boundary comparators (and any other
/// escaping datapath wires) become fresh unconstrained `input`s, constrained
/// only by `proved_axioms`.
pub fn build_control_abstraction(
    model: &Model,
    abstract_sids: &BTreeSet<u32>,
    proved_axioms: &[ProvedAxiom],
) -> Result<AbstractModel> {
    let mut dp_nodes: HashSet<u32> = abstract_sids.iter().copied().collect();
    let mut pred_cut_ids: HashSet<u32> = HashSet::new();

    for line in model.lines() {
        if matches!(
            line.op,
            Op::State
                | Op::Init
                | Op::Next
                | Op::Bad
                | Op::Constraint
                | Op::Fair
                | Op::Justice
                | Op::Output
        ) {
            continue;
        }
        let touches_dp = line
            .args
            .iter()
            .any(|a| dp_nodes.contains(&(a.unsigned_abs() as u32)));
        if !touches_dp {
            continue;
        }
        let is_one_bit = line
            .sort
            .and_then(|s| model.width(s))
            .is_some_and(|w| w == 1);
        if is_comparator(line.op) && is_one_bit {
            pred_cut_ids.insert(line.id);
        } else {
            dp_nodes.insert(line.id);
        }
    }

    let mut out = String::new();
    let mut next_id: u32 = 1;
    let mut sort_map: HashMap<u32, u32> = HashMap::new();
    let mut id_map: HashMap<u32, u32> = HashMap::new();
    let mut one_bit_sort: Option<u32> = None;

    // Emit all bit-vector sorts (skip array sorts whose elements are abstracted).
    for entry in model.entries() {
        if let Entry::Sort { id, sort, symbol } = entry {
            match sort {
                Sort::BitVec(w) => {
                    let nid = next_id;
                    next_id += 1;
                    sort_map.insert(*id, nid);
                    if *w == 1 && one_bit_sort.is_none() {
                        one_bit_sort = Some(nid);
                    }
                    let _ = write!(out, "{nid} sort bitvec {w}");
                    if let Some(sym) = symbol {
                        let _ = write!(out, " {sym}");
                    }
                    out.push('\n');
                }
                Sort::Array { index, element } => {
                    if let (Some(&ni), Some(&ne)) = (sort_map.get(index), sort_map.get(element)) {
                        let nid = next_id;
                        next_id += 1;
                        sort_map.insert(*id, nid);
                        let _ = writeln!(out, "{nid} sort array {ni} {ne}");
                    }
                }
            }
        }
    }

    let bit1 = match one_bit_sort {
        Some(s) => s,
        None => {
            let nid = next_id;
            next_id += 1;
            let _ = writeln!(out, "{nid} sort bitvec 1");
            nid
        }
    };

    // Helper: ensure any escaping dp_node referenced by a kept line becomes a fresh input.
    let ensure_arg = |arg: i64,
                      out: &mut String,
                      next_id: &mut u32,
                      id_map: &mut HashMap<u32, u32>|
     -> Result<i64> {
        let sign = if arg < 0 { -1i64 } else { 1i64 };
        let orig = arg.unsigned_abs() as u32;
        if let Some(&mapped) = id_map.get(&orig) {
            return Ok(sign * i64::from(mapped));
        }
        // Must be an escaping dp_node: replace with a fresh unconstrained input of its sort.
        let orig_line = model
            .line(orig)
            .ok_or_else(|| anyhow!("missing referenced line {orig}"))?;
        let orig_sort = orig_line
            .sort
            .ok_or_else(|| anyhow!("referenced line {orig} has no sort"))?;
        let mapped_sort = *sort_map
            .get(&orig_sort)
            .ok_or_else(|| anyhow!("unmapped sort {orig_sort} for line {orig}"))?;
        let nid = *next_id;
        *next_id += 1;
        let _ = writeln!(out, "{nid} input {mapped_sort} abs_dp_{orig}");
        id_map.insert(orig, nid);
        Ok(sign * i64::from(nid))
    };

    for entry in model.entries() {
        let Entry::Line(line) = entry else { continue };
        if matches!(line.op, Op::Init | Op::Next) {
            let target = line
                .args
                .first()
                .ok_or_else(|| {
                    anyhow!(
                        "{} line {} missing target state operand",
                        line.op.name(),
                        line.id
                    )
                })?
                .unsigned_abs() as u32;
            if abstract_sids.contains(&target) {
                continue;
            }
        }
        if line.op == Op::State && abstract_sids.contains(&line.id) {
            continue;
        }
        if pred_cut_ids.contains(&line.id) {
            // Interface predicate becomes a fresh 1-bit input.
            let nid = next_id;
            next_id += 1;
            let sym = line
                .symbol
                .clone()
                .unwrap_or_else(|| format!("abs_pred_{}", line.id));
            let _ = writeln!(out, "{nid} input {bit1} {sym}");
            id_map.insert(line.id, nid);
            continue;
        }
        if dp_nodes.contains(&line.id) {
            continue;
        }
        // Skip outputs referencing abstracted nodes.
        if line.op == Op::Output
            && line
                .args
                .iter()
                .any(|a| dp_nodes.contains(&(a.unsigned_abs() as u32)))
        {
            continue;
        }

        let mut mapped_args = Vec::with_capacity(line.args.len());
        for &a in &line.args {
            mapped_args.push(ensure_arg(a, &mut out, &mut next_id, &mut id_map)?);
        }

        let nid = next_id;
        next_id += 1;
        let _ = write!(out, "{nid} {}", line.op.name());
        if let Some(s) = line.sort {
            let ms = *sort_map
                .get(&s)
                .ok_or_else(|| anyhow!("missing sort {s} for line {}", line.id))?;
            let _ = write!(out, " {ms}");
        }
        if line.op == Op::Justice {
            let _ = write!(out, " {}", mapped_args.len());
        }
        for a in &mapped_args {
            let _ = write!(out, " {a}");
        }
        for n in &line.nums {
            let _ = write!(out, " {n}");
        }
        if let Some(sym) = &line.symbol {
            let _ = write!(out, " {sym}");
        }
        out.push('\n');
        id_map.insert(line.id, nid);
    }

    // Emit an optional `is_init` 1-bit latch (init 1, next 0) if any InitConst axiom exists.
    let needs_init_flag = proved_axioms
        .iter()
        .any(|a| matches!(a, ProvedAxiom::InitConst { .. }));
    let init_flag_id = if needs_init_flag {
        let zero_id = next_id;
        next_id += 1;
        let _ = writeln!(out, "{zero_id} zero {bit1}");
        let one_id = next_id;
        next_id += 1;
        let _ = writeln!(out, "{one_id} one {bit1}");
        let flag_id = next_id;
        next_id += 1;
        let _ = writeln!(out, "{flag_id} state {bit1} __split_is_init");
        let init_id = next_id;
        next_id += 1;
        let _ = writeln!(out, "{init_id} init {bit1} {flag_id} {one_id}");
        let next_l = next_id;
        next_id += 1;
        let _ = writeln!(out, "{next_l} next {bit1} {flag_id} {zero_id}");
        Some(flag_id)
    } else {
        None
    };

    // Inject every proved relational axiom over mapped `(S_c, P_rel)` signals.
    for axiom in proved_axioms {
        match axiom {
            ProvedAxiom::Implies {
                lhs_id,
                lhs_val,
                rhs_id,
                rhs_val,
                ..
            } => {
                let (Some(&la), Some(&ra)) = (id_map.get(lhs_id), id_map.get(rhs_id)) else {
                    continue;
                };
                let l_lit = if *lhs_val {
                    i64::from(la)
                } else {
                    -i64::from(la)
                };
                let r_lit = if *rhs_val {
                    i64::from(ra)
                } else {
                    -i64::from(ra)
                };
                let imp_id = next_id;
                next_id += 1;
                let _ = writeln!(out, "{imp_id} implies {bit1} {l_lit} {r_lit}");
                let c_id = next_id;
                next_id += 1;
                let _ = writeln!(out, "{c_id} constraint {imp_id}");
            }
            ProvedAxiom::AlwaysConst { node_id, value, .. } => {
                let Some(&na) = id_map.get(node_id) else {
                    continue;
                };
                let lit = if *value {
                    i64::from(na)
                } else {
                    -i64::from(na)
                };
                let c_id = next_id;
                next_id += 1;
                let _ = writeln!(out, "{c_id} constraint {lit}");
            }
            ProvedAxiom::InitConst { node_id, value, .. } => {
                let (Some(&na), Some(flag)) = (id_map.get(node_id), init_flag_id) else {
                    continue;
                };
                let lit = if *value {
                    i64::from(na)
                } else {
                    -i64::from(na)
                };
                let imp_id = next_id;
                next_id += 1;
                let _ = writeln!(out, "{imp_id} implies {bit1} {flag} {lit}");
                let c_id = next_id;
                next_id += 1;
                let _ = writeln!(out, "{c_id} constraint {imp_id}");
            }
        }
    }

    let parsed = informal_ir::parse(&out)
        .map_err(|e| anyhow!("abstract Btor2 failed to parse: {e}\n{out}"))?;
    Ok(AbstractModel {
        model: parsed,
        btor2_text: out,
        id_map,
        abstracted_sids: abstract_sids.clone(),
    })
}
