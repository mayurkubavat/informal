//! Static forward taint reachability analysis over word-level [`informal_ir::Model`].

use informal_ir::{Model, Op, Sort};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, VecDeque};

/// Specification of taint/X sources on a word-level Btor2 [`Model`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaintSpec {
    /// State IDs whose initial values may differ between Copy A and Copy B (e.g. uninit flops).
    pub x_source_states: BTreeSet<u32>,
    /// Input or state IDs carrying secret assets that may differ freely between copies.
    pub secret_ids: BTreeSet<u32>,
}

impl TaintSpec {
    /// Auto-detect all uninitialized states (states with no `Op::Init` line) as X-sources.
    pub fn from_uninitialized_states(model: &Model) -> Self {
        let mut has_init = BTreeSet::new();
        let mut all_states = BTreeSet::new();
        for line in model.lines() {
            match line.op {
                Op::State => {
                    all_states.insert(line.id);
                }
                Op::Init if line.args.len() == 2 => {
                    has_init.insert(line.args[0].unsigned_abs() as u32);
                }
                _ => {}
            }
        }
        let x_source_states = all_states.difference(&has_init).copied().collect();
        Self {
            x_source_states,
            secret_ids: BTreeSet::new(),
        }
    }

    /// All root node IDs where Copy A and Copy B are allowed to diverge.
    pub fn all_roots(&self) -> BTreeSet<u32> {
        self.x_source_states
            .union(&self.secret_ids)
            .copied()
            .collect()
    }
}

/// Validate that every taint root in `spec` exists in `model` and has an allowed
/// primary divergence kind (`Op::State` for `x_source_states`, `Op::Input | Op::State`
/// for `secret_ids`). Combinational `secret_ids` cannot diverge by simple duplication
/// and would silently collapse Copy A == Copy B if accepted unchecked.
pub fn validate_taint_roots(model: &Model, spec: &TaintSpec) -> Result<(), (u32, String)> {
    for &id in &spec.x_source_states {
        match model.line(id) {
            None => return Err((id, "x-source state does not exist in model".into())),
            Some(line) if line.op != Op::State => {
                return Err((
                    id,
                    format!(
                        "x-source root must be a state node, found `{}`",
                        line.op.name()
                    ),
                ));
            }
            Some(_) => {}
        }
    }
    for &id in &spec.secret_ids {
        match model.line(id) {
            None => return Err((id, "secret root does not exist in model".into())),
            Some(line) if !matches!(line.op, Op::Input | Op::State) => {
                return Err((
                    id,
                    format!(
                        "secret root must be an input or state node, found combinational/other op `{}`",
                        line.op.name()
                    ),
                ));
            }
            Some(_) => {}
        }
    }
    Ok(())
}

/// Summary statistics for a static taint-cone slice.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaintReport {
    /// Total number of `state` declarations in the input model.
    pub total_states: usize,
    /// Number of states reachable from taint roots (duplicated into Copy B).
    pub tainted_states: usize,
    /// Number of states outside the taint cone (shared across Copy A and Copy B).
    pub shared_states: usize,
    /// Total state bit-width across all states in the input model.
    pub total_state_bits: u64,
    /// Sum of bit-widths of tainted states duplicated into Copy B.
    pub tainted_state_bits: u64,
    /// Fraction of state bits eliminated from Copy B duplication (`0.0..=1.0`).
    pub shared_bit_fraction: f64,
}

/// Result of forward taint reachability analysis on a Btor2 [`Model`].
#[derive(Debug, Clone, PartialEq)]
pub struct TaintCone {
    /// Seed node IDs where Copy A and Copy B may diverge.
    pub roots: BTreeSet<u32>,
    /// All Btor2 node IDs forward-reachable from `roots`.
    pub tainted_nodes: BTreeSet<u32>,
    /// Subset of `tainted_nodes` that are `state` declarations.
    pub tainted_states: BTreeSet<u32>,
    /// Summary counts and bit-width savings for this taint cone.
    pub report: TaintReport,
}

/// Compute the exact static forward-reachable taint cone from `spec` on `model`.
pub fn analyze_taint_cone(model: &Model, spec: &TaintSpec) -> TaintCone {
    let mut fanout: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut next_to_state: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut init_to_state: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut state_widths: HashMap<u32, u64> = HashMap::new();

    for line in model.lines() {
        match line.op {
            Op::State => {
                let w = match line.sort.and_then(|s| model.sort(s)) {
                    Some(Sort::BitVec(bits)) => u64::from(bits),
                    Some(Sort::Array { element, .. }) => {
                        u64::from(model.width(element).unwrap_or(1))
                    }
                    None => 1,
                };
                state_widths.insert(line.id, w);
            }
            Op::Next if line.args.len() == 2 => {
                let sid = line.args[0].unsigned_abs() as u32;
                let expr = line.args[1].unsigned_abs() as u32;
                next_to_state.entry(expr).or_default().push(sid);
            }
            Op::Init if line.args.len() == 2 => {
                let sid = line.args[0].unsigned_abs() as u32;
                let expr = line.args[1].unsigned_abs() as u32;
                init_to_state.entry(expr).or_default().push(sid);
            }
            Op::Bad | Op::Constraint | Op::Fair | Op::Justice | Op::Output => {}
            _ => {
                for &arg in &line.args {
                    fanout
                        .entry(arg.unsigned_abs() as u32)
                        .or_default()
                        .push(line.id);
                }
            }
        }
    }

    let roots = spec.all_roots();
    let mut tainted_nodes = BTreeSet::new();
    let mut tainted_states = BTreeSet::new();
    let mut queue = VecDeque::new();

    for &r in &roots {
        if model.line(r).is_some() && tainted_nodes.insert(r) {
            queue.push_back(r);
            if state_widths.contains_key(&r) {
                tainted_states.insert(r);
            }
        }
    }

    while let Some(u) = queue.pop_front() {
        if let Some(outs) = fanout.get(&u) {
            for &v in outs {
                if tainted_nodes.insert(v) {
                    queue.push_back(v);
                }
            }
        }
        if let Some(sids) = next_to_state.get(&u) {
            for &sid in sids {
                tainted_states.insert(sid);
                if tainted_nodes.insert(sid) {
                    queue.push_back(sid);
                }
            }
        }
        if let Some(sids) = init_to_state.get(&u) {
            for &sid in sids {
                tainted_states.insert(sid);
                if tainted_nodes.insert(sid) {
                    queue.push_back(sid);
                }
            }
        }
    }

    let total_states = state_widths.len();
    let total_state_bits: u64 = state_widths.values().sum();
    let tainted_state_bits: u64 = tainted_states
        .iter()
        .filter_map(|sid| state_widths.get(sid))
        .sum();
    let shared_states = total_states.saturating_sub(tainted_states.len());
    let shared_bit_fraction = if total_state_bits == 0 {
        1.0
    } else {
        (total_state_bits - tainted_state_bits) as f64 / total_state_bits as f64
    };

    let tainted_state_count = tainted_states.len();
    TaintCone {
        roots,
        tainted_nodes,
        tainted_states,
        report: TaintReport {
            total_states,
            tainted_states: tainted_state_count,
            shared_states,
            total_state_bits,
            tainted_state_bits,
            shared_bit_fraction,
        },
    }
}

/// Soundness invariant check: verify zero crossing edges from `cone.tainted_nodes`
/// into untainted combinational nodes or untainted state `init`/`next` expressions.
pub fn verify_cone_closure(model: &Model, cone: &TaintCone) -> Result<(), String> {
    for line in model.lines() {
        match line.op {
            Op::Next | Op::Init if line.args.len() == 2 => {
                let sid = line.args[0].unsigned_abs() as u32;
                let expr = line.args[1].unsigned_abs() as u32;
                if cone.tainted_nodes.contains(&expr) && !cone.tainted_states.contains(&sid) {
                    return Err(format!(
                        "tainted expr {expr} feeds untainted state {sid} via {}",
                        line.op.name()
                    ));
                }
            }
            Op::Bad
            | Op::Constraint
            | Op::Fair
            | Op::Justice
            | Op::Output
            | Op::State
            | Op::Input => {}
            _ => {
                if !cone.tainted_nodes.contains(&line.id) {
                    for &arg in &line.args {
                        let src = arg.unsigned_abs() as u32;
                        if cone.tainted_nodes.contains(&src) {
                            return Err(format!(
                                "tainted node {src} feeds untainted node {} ({})",
                                line.id,
                                line.op.name()
                            ));
                        }
                    }
                }
            }
        }
    }
    Ok(())
}
