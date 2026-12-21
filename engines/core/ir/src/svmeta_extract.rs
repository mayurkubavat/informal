//! Structural `svmeta/v1` extraction from word-level [`Model`] (Btor2 IR).
//!
//! Extracts canonical signal roles, indexed symmetry slot groups, control vs.
//! datapath partitions, relational predicates, monotone phase registers, and
//! uninitialized X-source taint cones directly from any word-level Btor2 model.
//! Every extracted hint is strictly advisory until verified by the consuming
//! engine / `informal-cert`.

use crate::svmeta::{
    PartitionMeta, PhaseHint, PhaseKind, RelPredKind, RelationalPred, SignalMeta, SignalRole,
    SvMeta, SymmetryGroup, SymmetryKind, TaintRoots,
};
use crate::{Model, Op, Sort};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

/// Extract a complete `svmeta/v1` sidecar from a parsed Btor2 [`Model`].
pub fn extract_from_btor2(top: impl Into<String>, model: &Model, raw_bytes: &[u8]) -> SvMeta {
    let mut meta = SvMeta::new(top).with_model_bytes(raw_bytes);

    let mut state_widths: HashMap<u32, u32> = HashMap::new();
    let mut array_states: HashSet<u32> = HashSet::new();
    let mut state_names: BTreeMap<u32, String> = BTreeMap::new();
    let mut inits: HashMap<u32, i64> = HashMap::new();
    let mut nexts: HashMap<u32, i64> = HashMap::new();
    let mut zero_ids: HashSet<u32> = HashSet::new();
    let mut one_ids: HashSet<u32> = HashSet::new();

    // Forward fanout graph: node_id -> dependent node_ids.
    let mut fanout: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut arith_inputs: HashSet<u32> = HashSet::new();

    for line in model.lines() {
        for &arg in &line.args {
            let src = arg.unsigned_abs() as u32;
            fanout.entry(src).or_default().push(line.id);
        }
        match line.op {
            Op::Zero => {
                zero_ids.insert(line.id);
            }
            Op::One => {
                one_ids.insert(line.id);
            }
            Op::Const | Op::Constd | Op::Consth => {
                if let Some(num) = line.nums.first() {
                    if num.chars().all(|c| c == '0') {
                        zero_ids.insert(line.id);
                    } else if num == "1"
                        || (num.ends_with('1') && num[..num.len() - 1].chars().all(|c| c == '0'))
                    {
                        one_ids.insert(line.id);
                    }
                }
            }
            Op::State => {
                let name = line
                    .symbol
                    .clone()
                    .unwrap_or_else(|| format!("state_{}", line.id));
                state_names.insert(line.id, name);
                match line.sort.and_then(|s| model.sort(s)) {
                    Some(Sort::BitVec(w)) => {
                        state_widths.insert(line.id, w);
                    }
                    Some(Sort::Array { element, .. }) => {
                        state_widths.insert(line.id, model.width(element).unwrap_or(1));
                        array_states.insert(line.id);
                    }
                    None => {
                        state_widths.insert(line.id, 1);
                    }
                }
            }
            Op::Init if line.args.len() == 2 => {
                let sid = line.args[0].unsigned_abs() as u32;
                inits.insert(sid, line.args[1]);
            }
            Op::Next if line.args.len() == 2 => {
                let sid = line.args[0].unsigned_abs() as u32;
                nexts.insert(sid, line.args[1]);
            }
            Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Sdiv
            | Op::Udiv
            | Op::Srem
            | Op::Urem
            | Op::Inc
            | Op::Dec => {
                for &arg in &line.args {
                    arith_inputs.insert(arg.unsigned_abs() as u32);
                }
            }
            _ => {}
        }
    }

    // 1. Signals & control/datapath partition classification.
    let mut control_sids = Vec::new();
    let mut datapath_sids = Vec::new();
    for (&sid, name) in &state_names {
        let width = state_widths.get(&sid).copied().unwrap_or(1);
        let is_array = array_states.contains(&sid);
        let role = classify_signal_role(name, width, is_array, arith_inputs.contains(&sid));
        meta.signals.push(SignalMeta {
            path: name.clone(),
            btor_sid: Some(sid),
            aig_latches: Vec::new(),
            width,
            role,
        });
        if is_array
            || width >= 8
            || matches!(
                role,
                SignalRole::Datapath
                    | SignalRole::Pointer
                    | SignalRole::Counter
                    | SignalRole::Memory
            )
        {
            datapath_sids.push(sid);
        } else {
            control_sids.push(sid);
        }
    }

    // 2. Relational predicates bridging datapath / pointer states.
    let datapath_set: HashSet<u32> = datapath_sids.iter().copied().collect();
    let mut relational_preds = Vec::new();
    for line in model.lines() {
        let kind = match line.op {
            Op::Eq => RelPredKind::Eq,
            Op::Neq => RelPredKind::Neq,
            Op::Ult => RelPredKind::Ult,
            Op::Ulte => RelPredKind::Ule,
            _ => continue,
        };
        if line.args.len() == 2 {
            let lhs = line.args[0].unsigned_abs() as u32;
            let rhs = line.args[1].unsigned_abs() as u32;
            if datapath_set.contains(&lhs) || datapath_set.contains(&rhs) {
                relational_preds.push(RelationalPred {
                    kind,
                    lhs_sid: lhs,
                    rhs_sid: rhs,
                    aux_sid: Some(line.id),
                    aig_lit: None,
                });
            }
        }
    }
    meta.partitions = PartitionMeta {
        control_sids,
        datapath_sids,
        relational_preds,
    };

    // 3. Indexed symmetry slot groups (e.g. `scope[0]..scope[N-1]` or `g[0].x..g[N-1].x`).
    meta.symmetries = extract_indexed_symmetries(&state_names);

    // 4. Monotone sticky phase registers (`init = 0, next = s | c` or `ite(s, 1, c)`).
    meta.phases = extract_monotone_phases(
        model,
        &state_names,
        &state_widths,
        &inits,
        &nexts,
        &zero_ids,
        &one_ids,
    );

    // 5. Static taint roots (uninitialized states) + forward-reachable state cone.
    let mut x_sources: Vec<u32> = state_names
        .keys()
        .copied()
        .filter(|sid| !inits.contains_key(sid))
        .collect();
    x_sources.sort_unstable();
    let reachable_latch_ids = forward_reachable_states(&x_sources, &fanout, &nexts, &state_names);
    meta.taint_roots = TaintRoots {
        x_sources,
        secret_sids: Vec::new(),
        reachable_latch_ids,
    };

    meta
}

fn classify_signal_role(name: &str, width: u32, is_array: bool, feeds_arith: bool) -> SignalRole {
    if is_array {
        return SignalRole::Memory;
    }
    let lower = name.to_ascii_lowercase();
    if width == 1 && (lower.ends_with("clk") || lower.contains(".clk")) {
        return SignalRole::Clock;
    }
    if width == 1 && (lower.contains("rst") || lower.contains("reset")) {
        return SignalRole::Reset;
    }
    if lower.contains("ptr") || lower.contains("head") || lower.contains("tail") {
        return SignalRole::Pointer;
    }
    if lower.contains("cnt") || lower.contains("count") || lower.contains("timer") {
        return SignalRole::Counter;
    }
    if width >= 8 && feeds_arith {
        return SignalRole::Datapath;
    }
    if width <= 4 {
        return SignalRole::Control;
    }
    if feeds_arith {
        SignalRole::Datapath
    } else {
        SignalRole::Other
    }
}

/// Split an indexed hierarchical name like `top.g[3].valid` into `("top.g", 3, ".valid")`.
fn split_bracket_index(name: &str) -> Option<(String, usize, String)> {
    let open = name.find('[')?;
    let rest = &name[open + 1..];
    let close = rest.find(']')?;
    let idx_str = &rest[..close];
    if idx_str.is_empty() || !idx_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let idx: usize = idx_str.parse().ok()?;
    let prefix = name[..open].to_string();
    let suffix = rest[close + 1..].to_string();
    Some((prefix, idx, suffix))
}

fn extract_indexed_symmetries(state_names: &BTreeMap<u32, String>) -> Vec<SymmetryGroup> {
    // Group by scope prefix: prefix -> (slot_idx -> (suffix -> sid))
    let mut grouped: BTreeMap<String, BTreeMap<usize, BTreeMap<String, u32>>> = BTreeMap::new();
    for (&sid, name) in state_names {
        if let Some((prefix, idx, suffix)) = split_bracket_index(name) {
            grouped
                .entry(prefix)
                .or_default()
                .entry(idx)
                .or_default()
                .insert(suffix, sid);
        }
    }

    let mut out = Vec::new();
    for (scope, slots) in grouped {
        let count = slots.len();
        if count < 2 {
            continue;
        }
        // Require contiguous 0..count slots with identical field suffix layout.
        if !(0..count).all(|i| slots.contains_key(&i)) {
            continue;
        }
        let template_keys: Vec<&String> = slots[&0].keys().collect();
        if !(1..count).all(|i| slots[&i].keys().collect::<Vec<_>>() == template_keys) {
            continue;
        }
        let slot_btor_sids: Vec<Vec<u32>> = (0..count)
            .map(|i| slots[&i].values().copied().collect())
            .collect();
        // Provide cyclic rotation generator and (when count >= 2) adjacent swap generator.
        let mut rot: Vec<usize> = (1..count).collect();
        rot.push(0);
        let mut generators = vec![rot];
        if count > 2 {
            let mut swap: Vec<usize> = (0..count).collect();
            swap.swap(0, 1);
            generators.push(swap);
        }
        out.push(SymmetryGroup {
            kind: SymmetryKind::GenerateSlots,
            scope,
            count,
            generators,
            slot_btor_sids,
        });
    }
    out
}

fn extract_monotone_phases(
    model: &Model,
    state_names: &BTreeMap<u32, String>,
    state_widths: &HashMap<u32, u32>,
    inits: &HashMap<u32, i64>,
    nexts: &HashMap<u32, i64>,
    zero_ids: &HashSet<u32>,
    one_ids: &HashSet<u32>,
) -> Vec<PhaseHint> {
    let mut out = Vec::new();
    for (&sid, name) in state_names {
        if state_widths.get(&sid).copied() != Some(1) {
            continue;
        }
        let Some(&init_val) = inits.get(&sid) else {
            continue;
        };
        let Some(&next_val) = nexts.get(&sid) else {
            continue;
        };
        if next_val <= 0 {
            continue;
        }
        let Some(next_line) = model.line(next_val as u32) else {
            continue;
        };
        let init_is_zero = init_val > 0 && zero_ids.contains(&(init_val as u32));
        let init_is_one = init_val > 0 && one_ids.contains(&(init_val as u32));
        let sid_i64 = i64::from(sid);

        // Monotone 0 -> 1: init == 0 and next == (sid | cond) or ite(sid, 1, cond)
        if init_is_zero {
            let sticky_or = next_line.op == Op::Or && next_line.args.contains(&sid_i64);
            let sticky_ite = next_line.op == Op::Ite
                && next_line.args.len() == 3
                && next_line.args[0] == sid_i64
                && next_line.args[1] > 0
                && one_ids.contains(&(next_line.args[1] as u32));
            if sticky_or || sticky_ite {
                out.push(PhaseHint {
                    path: name.clone(),
                    btor_sid: sid,
                    kind: PhaseKind::Monotone0To1,
                    max_bound_hint: None,
                });
            }
        } else if init_is_one {
            // Monotone 1 -> 0: init == 1 and next == (sid & cond) or ite(sid, cond, 0)
            let sticky_and = next_line.op == Op::And && next_line.args.contains(&sid_i64);
            let sticky_ite = next_line.op == Op::Ite
                && next_line.args.len() == 3
                && next_line.args[0] == sid_i64
                && next_line.args[2] > 0
                && zero_ids.contains(&(next_line.args[2] as u32));
            if sticky_and || sticky_ite {
                out.push(PhaseHint {
                    path: name.clone(),
                    btor_sid: sid,
                    kind: PhaseKind::Monotone1To0,
                    max_bound_hint: None,
                });
            }
        }
    }
    out
}

fn forward_reachable_states(
    roots: &[u32],
    fanout: &HashMap<u32, Vec<u32>>,
    nexts: &HashMap<u32, i64>,
    state_names: &BTreeMap<u32, String>,
) -> Vec<u32> {
    // Map each next-state expression node back to the state(s) it drives.
    let mut next_to_state: HashMap<u32, Vec<u32>> = HashMap::new();
    for (&sid, &nid) in nexts {
        next_to_state
            .entry(nid.unsigned_abs() as u32)
            .or_default()
            .push(sid);
    }

    let mut visited: HashSet<u32> = HashSet::new();
    let mut queue: VecDeque<u32> = VecDeque::new();
    let mut reached_states: BTreeSet<u32> = BTreeSet::new();

    for &r in roots {
        if visited.insert(r) {
            queue.push_back(r);
            if state_names.contains_key(&r) {
                reached_states.insert(r);
            }
        }
    }
    while let Some(u) = queue.pop_front() {
        if let Some(outs) = fanout.get(&u) {
            for &v in outs {
                if visited.insert(v) {
                    queue.push_back(v);
                }
            }
        }
        if let Some(sids) = next_to_state.get(&u) {
            for &sid in sids {
                reached_states.insert(sid);
                if visited.insert(sid) {
                    queue.push_back(sid);
                }
            }
        }
    }
    reached_states.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::btor2;

    #[test]
    fn array_state_records_element_bit_width_not_sort_id() {
        let src = "\
1 sort bitvec 4
2 sort bitvec 32
3 sort array 1 2
4 state 3 mem_q
";
        let model = btor2::parse(src).expect("parse btor2");
        let meta = extract_from_btor2("top", &model, src.as_bytes());
        let mem = meta
            .signals
            .iter()
            .find(|s| s.path == "mem_q")
            .expect("mem_q signal");
        assert_eq!(mem.width, 32);
        assert_eq!(mem.role, SignalRole::Memory);
    }
}
