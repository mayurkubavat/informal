//! IR-synthesized Condition (MC/DC), Expression (FEC), and FSM UNR measurement.

use super::btor_synth::{
    build_cofactor_btor, build_fsm_state_btor, build_fsm_trans_btor, build_mux_cond_btor,
    collect_bool_leaves, collect_fsm_constants, describe_node, is_bool_gate, is_const_op,
    is_internal_sym, sanitize_sym, MAX_BOOL_DAG_DEPTH,
};
use super::unr::solve_single_obligation;
use super::{CovItem, CovModel, CovStatus, FecPruneHint};
use crate::session::Session;
use informal_ir::{Model, Op};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration;

/// Maximum FSM transition checks per state register.
const MAX_FSM_TRANSITIONS_PER_REG: usize = 32;

#[allow(clippy::too_many_arguments)]
pub(super) fn measure_condition_mcdc(
    s: &Session,
    task: &str,
    safety_engines: &[std::sync::Arc<dyn informal_engine::Engine>],
    base_btor: &str,
    m: &Model,
    node_names: &HashMap<u32, String>,
    rtl_nodes: &HashSet<u32>,
    skip_steps: u32,
    active_assumes: &[String],
    abstractions: &[String],
    timeout: Duration,
    seq: &mut usize,
    formal_checks_run: &mut usize,
    sim_skipped: &mut usize,
) -> Result<Vec<CovItem>, String> {
    let mut out = Vec::new();
    let mut seen_names: HashSet<String> = HashSet::new();

    for l in m.lines() {
        if l.op != Op::Ite || !rtl_nodes.contains(&l.id) || l.args.len() < 3 {
            continue;
        }
        let sel = l.args[0];
        let sel_id = sel.unsigned_abs() as u32;
        if m.line(sel_id).is_some_and(|sl| is_const_op(sl.op)) {
            continue;
        }
        let expr_name = describe_node(m, node_names, l.id);

        if is_bool_gate(m, sel_id) {
            let mut visited = HashSet::new();
            let mut leaves = Vec::new();
            collect_bool_leaves(m, sel, MAX_BOOL_DAG_DEPTH, &mut visited, &mut leaves);
            for leaf in leaves {
                let leaf_name = describe_node(m, node_names, leaf);
                for polarity in [true, false] {
                    let pol_tag = if polarity { "t" } else { "f" };
                    let item_name = format!(
                        "{}._cov_cond_{}_{}",
                        sanitize_sym(&expr_name),
                        sanitize_sym(&leaf_name),
                        pol_tag
                    );
                    if !seen_names.insert(item_name.clone()) {
                        continue;
                    }
                    let isolated = build_cofactor_btor(
                        base_btor, m, sel, leaf, polarity, skip_steps, &item_name,
                    );
                    let v = solve_single_obligation(
                        s,
                        safety_engines,
                        &isolated,
                        &item_name,
                        CovModel::Condition,
                        None,
                        None,
                        active_assumes,
                        abstractions,
                        timeout,
                        formal_checks_run,
                        sim_skipped,
                    )?;
                    let fec_hint = Some(FecPruneHint {
                        expression: expr_name.clone(),
                        term: leaf_name.clone(),
                        polarity,
                        canonical_path: item_name.clone(),
                        metric: CovModel::Condition.as_str().to_string(),
                        unr_status: v
                            .unr_kind
                            .map(|k| k.as_str().to_string())
                            .unwrap_or_else(|| "reachable".to_string()),
                        reason: format!(
                            "MC/DC condition cofactor ({leaf_name}=={}) cannot independently affect {expr_name}",
                            u8::from(polarity)
                        ),
                    });
                    out.push(CovItem {
                        id: format!("COV_{seq:04}"),
                        task: task.to_string(),
                        model: CovModel::Condition,
                        name: item_name,
                        status: v.status,
                        file: None,
                        line: None,
                        detail: format!(
                            "MC/DC condition {leaf_name}=={} on {expr_name}",
                            u8::from(polarity)
                        ),
                        provenance: v.provenance,
                        unr_kind: v.unr_kind,
                        sim_hits: v.sim_hits,
                        assume_core: v.assume_core,
                        abstractions_used: v.abstractions_used,
                        fec_hint,
                    });
                    *seq += 1;
                }
            }
        } else {
            let sel_name = describe_node(m, node_names, sel_id);
            for polarity in [true, false] {
                let pol_tag = if polarity { "t" } else { "f" };
                let item_name = format!(
                    "{}._cov_cond_{}_{}",
                    sanitize_sym(&expr_name),
                    sanitize_sym(&sel_name),
                    pol_tag
                );
                if !seen_names.insert(item_name.clone()) {
                    continue;
                }
                let isolated = build_mux_cond_btor(
                    base_btor, m, sel, l.args[1], l.args[2], polarity, skip_steps, &item_name,
                );
                let v = solve_single_obligation(
                    s,
                    safety_engines,
                    &isolated,
                    &item_name,
                    CovModel::Condition,
                    None,
                    None,
                    active_assumes,
                    abstractions,
                    timeout,
                    formal_checks_run,
                    sim_skipped,
                )?;
                let fec_hint = Some(FecPruneHint {
                    expression: expr_name.clone(),
                    term: sel_name.clone(),
                    polarity,
                    canonical_path: item_name.clone(),
                    metric: CovModel::Condition.as_str().to_string(),
                    unr_status: v
                        .unr_kind
                        .map(|k| k.as_str().to_string())
                        .unwrap_or_else(|| "reachable".to_string()),
                    reason: format!(
                        "mux condition ({sel_name}=={}) cannot alter output of {expr_name}",
                        u8::from(polarity)
                    ),
                });
                out.push(CovItem {
                    id: format!("COV_{seq:04}"),
                    task: task.to_string(),
                    model: CovModel::Condition,
                    name: item_name,
                    status: v.status,
                    file: None,
                    line: None,
                    detail: format!(
                        "MC/DC mux condition {sel_name}=={} on {expr_name}",
                        u8::from(polarity)
                    ),
                    provenance: v.provenance,
                    unr_kind: v.unr_kind,
                    sim_hits: v.sim_hits,
                    assume_core: v.assume_core,
                    abstractions_used: v.abstractions_used,
                    fec_hint,
                });
                *seq += 1;
            }
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn measure_expression_fec(
    s: &Session,
    task: &str,
    safety_engines: &[std::sync::Arc<dyn informal_engine::Engine>],
    base_btor: &str,
    m: &Model,
    node_names: &HashMap<u32, String>,
    rtl_nodes: &HashSet<u32>,
    skip_steps: u32,
    active_assumes: &[String],
    abstractions: &[String],
    timeout: Duration,
    seq: &mut usize,
    formal_checks_run: &mut usize,
    sim_skipped: &mut usize,
) -> Result<Vec<CovItem>, String> {
    let mut consumed_by_bool: HashSet<u32> = HashSet::new();
    for l in m.lines() {
        if rtl_nodes.contains(&l.id) && is_bool_gate(m, l.id) {
            for &arg in &l.args {
                consumed_by_bool.insert(arg.unsigned_abs() as u32);
            }
        }
    }

    let mut out = Vec::new();
    let mut seen_names: HashSet<String> = HashSet::new();

    for l in m.lines() {
        if !rtl_nodes.contains(&l.id) || !is_bool_gate(m, l.id) || consumed_by_bool.contains(&l.id)
        {
            continue;
        }
        let mut visited = HashSet::new();
        let mut leaves = Vec::new();
        collect_bool_leaves(
            m,
            l.id as i64,
            MAX_BOOL_DAG_DEPTH,
            &mut visited,
            &mut leaves,
        );
        if leaves.is_empty() {
            continue;
        }
        if leaves.len() < 2 && l.op != Op::Not && !node_names.contains_key(&l.id) {
            continue;
        }
        let expr_name = describe_node(m, node_names, l.id);

        for leaf in leaves {
            let leaf_name = describe_node(m, node_names, leaf);
            for polarity in [true, false] {
                let pol_tag = if polarity { "t" } else { "f" };
                let item_name = format!(
                    "{}._cov_fec_{}_{}",
                    sanitize_sym(&expr_name),
                    sanitize_sym(&leaf_name),
                    pol_tag
                );
                if !seen_names.insert(item_name.clone()) {
                    continue;
                }
                let isolated = build_cofactor_btor(
                    base_btor,
                    m,
                    l.id as i64,
                    leaf,
                    polarity,
                    skip_steps,
                    &item_name,
                );
                let v = solve_single_obligation(
                    s,
                    safety_engines,
                    &isolated,
                    &item_name,
                    CovModel::Expression,
                    None,
                    None,
                    active_assumes,
                    abstractions,
                    timeout,
                    formal_checks_run,
                    sim_skipped,
                )?;
                let fec_hint = Some(FecPruneHint {
                    expression: expr_name.clone(),
                    term: leaf_name.clone(),
                    polarity,
                    canonical_path: item_name.clone(),
                    metric: CovModel::Expression.as_str().to_string(),
                    unr_status: v
                        .unr_kind
                        .map(|k| k.as_str().to_string())
                        .unwrap_or_else(|| "reachable".to_string()),
                    reason: format!(
                        "FEC cofactor ({leaf_name}=={}) is non-controlling in {expr_name}",
                        u8::from(polarity)
                    ),
                });
                out.push(CovItem {
                    id: format!("COV_{seq:04}"),
                    task: task.to_string(),
                    model: CovModel::Expression,
                    name: item_name,
                    status: v.status,
                    file: None,
                    line: None,
                    detail: format!(
                        "FEC cofactor {leaf_name}=={} on {expr_name}",
                        u8::from(polarity)
                    ),
                    provenance: v.provenance,
                    unr_kind: v.unr_kind,
                    sim_hits: v.sim_hits,
                    assume_core: v.assume_core,
                    abstractions_used: v.abstractions_used,
                    fec_hint,
                });
                *seq += 1;
            }
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn measure_fsm_unr(
    s: &Session,
    task: &str,
    safety_engines: &[std::sync::Arc<dyn informal_engine::Engine>],
    base_btor: &str,
    m: &Model,
    clock_names: &HashSet<String>,
    skip_steps: u32,
    active_assumes: &[String],
    abstractions: &[String],
    timeout: Duration,
    seq: &mut usize,
    formal_checks_run: &mut usize,
    sim_skipped: &mut usize,
) -> Result<Vec<CovItem>, String> {
    let mut out = Vec::new();

    for l in m.lines() {
        if l.op != Op::State {
            continue;
        }
        let Some(sym) = l.symbol.as_deref() else {
            continue;
        };
        if is_internal_sym(sym, clock_names) {
            continue;
        }
        let Some(srt) = l.sort else { continue };
        let Some(w) = m.width(srt) else { continue };

        let lower = sym.to_ascii_lowercase();
        let named_fsm = lower.contains("state") || lower.contains("fsm");
        let (const_vals, compared_to_const) = collect_fsm_constants(m, l.id, w);

        let is_candidate =
            (named_fsm && (1..=8).contains(&w)) || ((2..=4).contains(&w) && compared_to_const);
        if !is_candidate {
            continue;
        }

        let candidate_states: Vec<u64> = if w <= 4 {
            (0..(1u64 << w)).collect()
        } else {
            let mut set = const_vals.clone();
            set.insert(0);
            set.into_iter().take(16).collect()
        };

        let mut reachable_states: Vec<u64> = Vec::new();
        for &val in &candidate_states {
            let item_name = format!("{}._cov_fsm_state_{val}", sanitize_sym(sym));
            let isolated =
                build_fsm_state_btor(base_btor, m, l.id, srt, val, skip_steps, &item_name);
            let v = solve_single_obligation(
                s,
                safety_engines,
                &isolated,
                &item_name,
                CovModel::Fsm,
                None,
                None,
                active_assumes,
                abstractions,
                timeout,
                formal_checks_run,
                sim_skipped,
            )?;
            if v.status == CovStatus::Covered {
                reachable_states.push(val);
            }
            out.push(CovItem {
                id: format!("COV_{seq:04}"),
                task: task.to_string(),
                model: CovModel::Fsm,
                name: item_name,
                status: v.status,
                file: None,
                line: None,
                detail: format!("FSM state {sym} == {val}"),
                provenance: v.provenance,
                unr_kind: v.unr_kind,
                sim_hits: v.sim_hits,
                assume_core: v.assume_core,
                abstractions_used: v.abstractions_used,
                fec_hint: None,
            });
            *seq += 1;
        }

        // Check transition arcs among reachable states (and referenced targets for small FSMs).
        let to_targets: Vec<u64> = if candidate_states.len() <= 4 {
            candidate_states.clone()
        } else {
            let mut ts: BTreeSet<u64> = reachable_states.iter().copied().collect();
            ts.extend(const_vals.iter().copied());
            ts.into_iter().collect()
        };
        let mut trans_checked = 0usize;
        'trans: for &from_val in &reachable_states {
            for &to_val in &to_targets {
                if trans_checked >= MAX_FSM_TRANSITIONS_PER_REG {
                    break 'trans;
                }
                trans_checked += 1;
                let item_name = format!(
                    "{}._cov_fsm_trans_{from_val}_to_{to_val}",
                    sanitize_sym(sym)
                );
                let isolated = build_fsm_trans_btor(
                    base_btor, m, l.id, srt, from_val, to_val, skip_steps, &item_name,
                );
                let v = solve_single_obligation(
                    s,
                    safety_engines,
                    &isolated,
                    &item_name,
                    CovModel::Fsm,
                    None,
                    None,
                    active_assumes,
                    abstractions,
                    timeout,
                    formal_checks_run,
                    sim_skipped,
                )?;
                out.push(CovItem {
                    id: format!("COV_{seq:04}"),
                    task: task.to_string(),
                    model: CovModel::Fsm,
                    name: item_name,
                    status: v.status,
                    file: None,
                    line: None,
                    detail: format!("FSM transition {sym}: {from_val} -> {to_val}"),
                    provenance: v.provenance,
                    unr_kind: v.unr_kind,
                    sim_hits: v.sim_hits,
                    assume_core: v.assume_core,
                    abstractions_used: v.abstractions_used,
                    fec_hint: None,
                });
                *seq += 1;
            }
        }
    }

    Ok(out)
}
