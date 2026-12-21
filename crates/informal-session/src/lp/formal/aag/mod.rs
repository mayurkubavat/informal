//! Automatic Assertion Generation (AAG) for Formal Low-Power Verification
//! (`check_lp -stage formal` / `check_lpv`).
//!
//! Populates the `LowPower` task (inheriting `<embedded>` assumptions and
//! `stopat` cuts), generates PMU sequencing assertions, retention async-reset
//! checks, PST illegal-state safety & legal-state reachability covers, proves
//! them through the session portfolio, enriches CEX/cover traces with
//! `lp.pd.<domain>.{on,iso,ret,corrupt}` VCD swimlanes, and verifies 2-copy
//! `lp_ret_value_preserved_<reg>` proofs on the power-aware model.

use std::collections::HashSet;

use informal_svlang::struct_graph::{split_crossing_group_by_cuts, NetSegId, StructuralGraph};
use informal_upf::{
    LsRequirement, LsRule, PowerDomainId, PstSat, ResolvedPowerIntent, StrategyMatch,
};

mod prove;

pub(crate) use prove::{register_and_prove_miter_prop, register_and_prove_miter_prop_with_hub};

use super::iso_ret_models::{build_pa_model, match_ls_for_crossing, strip_top_prefix, PaMode};
use super::pa_instrument::{inject_lp_domain_trace_signals, sanitize_sym};
use super::power_expr::{
    extract_domain_controls, ls_supplies_on_expr, ls_uncovered_voltage_expr, normalize_sva_signal,
    switch_on_expr, BoolExpr,
};
use crate::lp::rules::lookup_rule;
use crate::lp::static_rtl::{assign_cell_domains, collect_strategy_slice_cuts};
use crate::lp::{LpSeverity, LpStatus, LpViolation};
use crate::session::{Kind, Session, Status, EMBEDDED};

/// Name of the dedicated formal task created for low-power AAG assertions and covers.
pub const LOW_POWER_TASK: &str = "LowPower";

/// Ensures the `LowPower` task exists cleanly and inherits all enabled
/// `<embedded>` assumptions and cut points (`stopat`).
pub fn reset_low_power_task(s: &mut Session) -> Result<(), String> {
    if s.tasks.iter().any(|t| t.name == LOW_POWER_TASK) {
        s.delete_task(LOW_POWER_TASK)?;
    }
    s.create_task(LOW_POWER_TASK)?;
    let emb_assumes: Vec<usize> = (0..s.props.len())
        .filter(|&i| {
            let p = &s.props[i];
            p.task == EMBEDDED && p.kind == Kind::Assume && p.enabled
        })
        .collect();
    s.copy_into(LOW_POWER_TASK, &emb_assumes)?;
    s.copy_stopats(EMBEDDED, LOW_POWER_TASK)?;
    Ok(())
}

/// Runs AAG assertion/cover generation + proving in task `LowPower`, followed by
/// power-aware `lp_ret_value_preserved_<reg>` proofs.
pub fn run_aag(
    s: &mut Session,
    graph: &StructuralGraph,
    resolved: &ResolvedPowerIntent,
) -> Result<(), String> {
    reset_low_power_task(s)?;

    let top = s.design.top.clone();
    let top_ref = top.as_deref();
    let controls = extract_domain_controls(resolved);
    let cell_domain = assign_cell_domains(graph, resolved);
    let top_input_ports: HashSet<String> = s
        .design
        .hierarchy
        .iter()
        .find(|sc| top_ref.is_some_and(|t| sc.name == t || sc.module == t))
        .or_else(|| s.design.hierarchy.first())
        .map(|sc| {
            sc.signals
                .iter()
                .filter(|sig| sig.kind == "port" && sig.dir.as_deref() == Some("input"))
                .map(|sig| sig.name.clone())
                .collect()
        })
        .unwrap_or_default();

    let mut added_indices: Vec<usize> = Vec::new();
    let mut try_add = |sess: &mut Session, kind: Kind, name: String, expr: String| {
        if let Ok(full_name) = sess.add_property_in(LOW_POWER_TASK, kind, Some(name), &expr) {
            if let Some(idx) = sess.props.iter().position(|p| p.name == full_name) {
                if kind != Kind::Assume {
                    added_indices.push(idx);
                }
            }
        }
    };

    // 1. Per-domain PMU sequencing & retention ordering / async-reset assertions.
    for ctrl in &controls {
        let Some(ref on_expr) = ctrl.on_expr else {
            continue;
        };
        let dom = sanitize_sym(&ctrl.name);
        let on_sva = on_expr.to_sva(&ctrl.scope, top_ref);
        let iso_sva = ctrl
            .iso_active_expr
            .as_ref()
            .map(|e| e.to_sva(&ctrl.scope, top_ref));
        let ack_sva = ctrl
            .ack_sig
            .as_deref()
            .map(|sig| normalize_sva_signal(sig, &ctrl.scope, top_ref));

        let is_ext_pmu =
            expr_is_top_primary_inputs(on_expr, &ctrl.scope, top_ref, &top_input_ports)
                && ctrl.iso_active_expr.as_ref().is_some_and(|e| {
                    expr_is_top_primary_inputs(e, &ctrl.scope, top_ref, &top_input_ports)
                });

        if let Some(ref iso) = iso_sva {
            if is_ext_pmu {
                // External-PMU block-level verification: assume external PMU protocol.
                try_add(
                    s,
                    Kind::Assume,
                    format!("lp_ext_pmu_iso_before_pwroff_{dom}"),
                    format!("(!({on_sva})) |-> ({iso})"),
                );
            } else {
                // Isolation must be asserted whenever primary power is OFF.
                try_add(
                    s,
                    Kind::Assert,
                    format!("lp_iso_before_pwroff_{dom}"),
                    format!("(!({on_sva})) |-> ({iso})"),
                );

                // Isolation must remain asserted until power switch acknowledge is high.
                let hold_expr = if let Some(ref ack) = ack_sva {
                    format!("((!({ack})) || (!({on_sva}))) |-> ({iso})")
                } else {
                    format!("((!({on_sva})) ##1 ({on_sva})) |-> ({iso})")
                };
                try_add(
                    s,
                    Kind::Assert,
                    format!("lp_iso_hold_after_pwron_{dom}"),
                    hold_expr,
                );
            }
        }

        let save_sva = ctrl
            .ret_save_expr
            .as_ref()
            .map(|e| e.to_sva(&ctrl.scope, top_ref));
        let restore_sva = ctrl
            .ret_restore_expr
            .as_ref()
            .map(|e| e.to_sva(&ctrl.scope, top_ref));
        let ret_bk_sva = ctrl
            .ret_backup_on_expr
            .as_ref()
            .map(|e| e.to_sva(&ctrl.scope, top_ref));

        if let Some(ref save) = save_sva {
            let mut reqs = vec![format!("({on_sva})")];
            if let Some(ref iso) = iso_sva {
                reqs.push(format!("({iso})"));
            }
            if let Some(ref bk) = ret_bk_sva {
                reqs.push(format!("({bk})"));
            }
            try_add(
                s,
                Kind::Assert,
                format!("lp_ret_save_order_{dom}"),
                format!("({save}) |-> ({})", reqs.join(" && ")),
            );
            if let Some(ref sc_e) = ctrl.ret_save_cond_expr {
                let sc_sva = sc_e.to_sva(&ctrl.scope, top_ref);
                try_add(
                    s,
                    Kind::Assert,
                    format!("lp_ret_save_cond_{dom}"),
                    format!("({save}) |-> ({sc_sva})"),
                );
            }
        }

        if let Some(ref restore) = restore_sva {
            let mut reqs = vec![format!("({on_sva})")];
            if let Some(ref ack) = ack_sva {
                reqs.push(format!("({ack})"));
            }
            if let Some(ref iso) = iso_sva {
                reqs.push(format!("({iso})"));
            }
            if let Some(ref bk) = ret_bk_sva {
                reqs.push(format!("({bk})"));
            }
            try_add(
                s,
                Kind::Assert,
                format!("lp_ret_restore_order_{dom}"),
                format!("({restore}) |-> ({})", reqs.join(" && ")),
            );
            if let Some(ref rc_e) = ctrl.ret_restore_cond_expr {
                let rc_sva = rc_e.to_sva(&ctrl.scope, top_ref);
                try_add(
                    s,
                    Kind::Assert,
                    format!("lp_ret_restore_cond_{dom}"),
                    format!("({restore}) |-> ({rc_sva})"),
                );
            }
        }

        if let Some(ref hc_e) = ctrl.ret_hold_cond_expr {
            let hc_sva = hc_e.to_sva(&ctrl.scope, top_ref);
            try_add(
                s,
                Kind::Assert,
                format!("lp_ret_hold_cond_{dom}"),
                format!("(!({on_sva})) |-> ({hc_sva})"),
            );
        }

        if let (Some(ref save), Some(ref restore)) = (&save_sva, &restore_sva) {
            try_add(
                s,
                Kind::Assert,
                format!("lp_ret_save_restore_mutex_{dom}"),
                format!("!(({save}) && ({restore}))"),
            );
        }

        // Async reset cleanliness for retained registers in this domain (during shutoff, save, or restore).
        if save_sva.is_some() || restore_sva.is_some() {
            if let Some(rst_active_sva) =
                collect_domain_async_reset_sva(graph, &cell_domain, ctrl.pd_id, top_ref)
            {
                let mut guard_terms = vec![format!("(!({on_sva}))")];
                if let Some(ref save) = save_sva {
                    guard_terms.push(format!("({save})"));
                }
                if let Some(ref restore) = restore_sva {
                    guard_terms.push(format!("({restore})"));
                }
                try_add(
                    s,
                    Kind::Assert,
                    format!("lp_ret_async_rst_clean_{dom}"),
                    format!("({}) |-> (!({rst_active_sva}))", guard_terms.join(" || ")),
                );
            }
        }
    }

    // 2. PST illegal-state safety assertions & legal-state reachability covers.
    let mut emitted_illegal_assert = false;
    for (ss_idx, states) in resolved.ss_states.iter().enumerate() {
        let ss_name = sanitize_sym(&resolved.intent.supply_sets[ss_idx].name);
        let ss_scope = &resolved.intent.supply_sets[ss_idx].scope;
        let mut legal_exprs = Vec::new();

        for st in states {
            let Some(ref raw_expr) = st.logic_expr else {
                continue;
            };
            let Ok(parsed) = BoolExpr::parse(raw_expr) else {
                continue;
            };
            let sva = parsed.to_sva(ss_scope, top_ref);
            let st_name = sanitize_sym(&st.state_name);
            if st.illegal {
                emitted_illegal_assert = true;
                try_add(
                    s,
                    Kind::Assert,
                    format!("lp_pst_no_illegal_{ss_name}_{st_name}"),
                    format!("!({sva})"),
                );
            } else {
                legal_exprs.push(sva.clone());
                try_add(
                    s,
                    Kind::Cover,
                    format!("lp_pst_reach_{ss_name}_{st_name}"),
                    sva,
                );
            }
        }

        if !emitted_illegal_assert && legal_exprs.len() >= 2 {
            emitted_illegal_assert = true;
            try_add(
                s,
                Kind::Assert,
                format!("lp_pst_no_illegal_{ss_name}"),
                format!("({})", legal_exprs.join(" || ")),
            );
        }
    }

    if !emitted_illegal_assert {
        for ctrl in &controls {
            if let (Some(ref on_e), Some(ref iso_e)) = (&ctrl.on_expr, &ctrl.iso_active_expr) {
                let dom = sanitize_sym(&ctrl.name);
                let on_sva = on_e.to_sva(&ctrl.scope, top_ref);
                let iso_sva = iso_e.to_sva(&ctrl.scope, top_ref);
                try_add(
                    s,
                    Kind::Assert,
                    format!("lp_pst_no_illegal_{dom}"),
                    format!("!((!({on_sva})) && (!({iso_sva})))"),
                );
            }
        }
    }

    // 2b. UPF 3.1 staggered power-switch ramp / inrush current budget assertions (`set_inrush_limit`).
    for rule in &resolved.intent.inrush_limits {
        let mut ramp_terms: Vec<(String, u64)> = Vec::new();
        for sw in &resolved.intent.power_switches {
            let sw_leaf = sw.name.rsplit('/').next().unwrap_or(&sw.name);
            let matches_sw = rule.switches.is_empty()
                || rule.switches.iter().any(|r| {
                    let rl = r.trim_start_matches('/');
                    sw.name == *r || sw.name == rl || sw_leaf == rl
                });
            let matches_dom = rule.domains.is_empty()
                || rule.domains.iter().any(|d| {
                    resolved.resolve_domain(d, &rule.scope)
                        == resolved.resolve_domain(&sw.domain, &sw.scope)
                });
            if !matches_sw || !matches_dom {
                continue;
            }
            let Some(on_e) = switch_on_expr(sw) else {
                continue;
            };
            let on_sva = on_e.to_sva(&sw.scope, top_ref);
            let ack_sva = sw
                .ack_ports
                .iter()
                .find(|(_, sig)| !sig.is_empty())
                .map(|(_, sig)| normalize_sva_signal(sig, &sw.scope, top_ref));
            let ramp_sva = match ack_sva {
                Some(ack) => format!("(({on_sva}) && !({ack}))"),
                None => format!("$rose({on_sva})"),
            };
            let cur_ua = rule
                .switch_currents_ua
                .get(&sw.name)
                .or_else(|| rule.switch_currents_ua.get(sw_leaf))
                .copied()
                .or(sw.inrush_current_ua)
                .unwrap_or(1_000);
            ramp_terms.push((ramp_sva, cur_ua));
        }

        if ramp_terms.is_empty() {
            continue;
        }
        let rname = sanitize_sym(&rule.name);
        if let Some(max_c) = rule.max_concurrent {
            let sum = ramp_terms
                .iter()
                .map(|(r, _)| format!("(({r}) ? 16'd1 : 16'd0)"))
                .collect::<Vec<_>>()
                .join(" + ");
            try_add(
                s,
                Kind::Assert,
                format!("lp_inrush_concurrent_{rname}"),
                format!("(({sum}) <= 16'd{max_c})"),
            );
        }
        if let Some(max_ua) = rule.max_current_ua {
            let sum = ramp_terms
                .iter()
                .map(|(r, ua)| format!("(({r}) ? 32'd{ua} : 32'd0)"))
                .collect::<Vec<_>>()
                .join(" + ");
            try_add(
                s,
                Kind::Assert,
                format!("lp_inrush_current_{rname}"),
                format!("(({sum}) <= 32'd{max_ua})"),
            );
        }
    }

    // 2c. Formal level-shifter crossing proofs (voltage-crossing direction & shifter supply ON).
    {
        let raw_edges = graph.extract_crossings(&|c| cell_domain[c.0 as usize].map(|d| d.0));
        let groups = graph.group_crossings(&raw_edges);
        let mut pst_sat = PstSat::build(resolved, informal_upf::DEFAULT_VOLTAGE_TOL_UV);
        let mut seen_ls_cross: HashSet<(PowerDomainId, PowerDomainId, NetSegId, NetSegId)> =
            HashSet::new();

        for group in &groups {
            let ls_cuts = collect_strategy_slice_cuts(graph, resolved, group, false);
            for sub in split_crossing_group_by_cuts(graph, group, &ls_cuts) {
                let (Some(src_pd), Some(dst_pd)) = (
                    cell_domain[sub.src_cell.0 as usize],
                    cell_domain[sub.dst_cell.0 as usize],
                ) else {
                    continue;
                };
                if src_pd == dst_pd {
                    continue;
                }
                let (Some(src_ss), Some(dst_ss)) =
                    (resolved.primary_ss(src_pd), resolved.primary_ss(dst_pd))
                else {
                    continue;
                };
                if resolved.same_supply_class(src_ss, dst_ss) {
                    continue;
                }
                let ls_req =
                    pst_sat.voltage_relation(src_ss, dst_ss, informal_upf::DEFAULT_VOLTAGE_TOL_UV);
                if !matches!(
                    ls_req,
                    LsRequirement::HighToLow { .. }
                        | LsRequirement::LowToHigh { .. }
                        | LsRequirement::Both { .. }
                ) {
                    continue;
                }
                if !seen_ls_cross.insert((src_pd, dst_pd, sub.src_base_net, sub.dst_base_net)) {
                    continue;
                }

                let ls_match = match_ls_for_crossing(graph, resolved, src_pd, dst_pd, &sub);
                if matches!(ls_match, StrategyMatch::Suppressed(_)) {
                    continue;
                }

                let src_ctrl = controls.iter().find(|c| c.pd_id == src_pd);
                let dst_ctrl = controls.iter().find(|c| c.pd_id == dst_pd);
                let src_on = src_ctrl
                    .and_then(|c| c.on_expr.clone())
                    .unwrap_or(BoolExpr::ConstBool(true));
                let dst_on = dst_ctrl
                    .and_then(|c| c.on_expr.clone())
                    .unwrap_or(BoolExpr::ConstBool(true));
                let mut active = BoolExpr::and(src_on, dst_on);
                if let Some(iso_e) = src_ctrl.and_then(|c| c.iso_active_expr.clone()) {
                    active = BoolExpr::and(active, iso_e.not());
                }

                let mut bad_terms = Vec::new();
                match ls_match {
                    StrategyMatch::Suppressed(_) => {}
                    StrategyMatch::None => {
                        if let Some(uncov) = ls_uncovered_voltage_expr(
                            resolved,
                            src_ss,
                            dst_ss,
                            None,
                            informal_upf::DEFAULT_VOLTAGE_TOL_UV,
                        ) {
                            bad_terms.push(BoolExpr::and(active.clone(), uncov));
                        }
                    }
                    StrategyMatch::Matched(ls) => {
                        let rule = ls.rule.or(Some(LsRule::Both));
                        if let Some(uncov) = ls_uncovered_voltage_expr(
                            resolved,
                            src_ss,
                            dst_ss,
                            rule,
                            informal_upf::DEFAULT_VOLTAGE_TOL_UV,
                        ) {
                            bad_terms.push(BoolExpr::and(active.clone(), uncov));
                        }
                        if let Some(sup_on) = ls_supplies_on_expr(resolved, ls) {
                            bad_terms.push(BoolExpr::and(active.clone(), sup_on.not()));
                        }
                    }
                }

                let src_net = graph.net(sub.src_base_net);
                let sig_label = sanitize_sym(strip_top_prefix(&src_net.full_path, top_ref));
                let prop_expr = match BoolExpr::any_of(bad_terms) {
                    Some(bad) => format!("!({})", bad.to_sva("", top_ref)),
                    None => "1'b1".to_string(),
                };
                try_add(
                    s,
                    Kind::Assert,
                    format!("lp_ls_crossing_{sig_label}"),
                    prop_expr,
                );
            }
        }
    }

    // 3. Prove SVA AAG properties in `LowPower`.
    if !added_indices.is_empty() {
        s.prove(&added_indices)
            .map_err(|e| format!("check_lp -stage formal: {e:#}"))?;

        // Enrich any CEX/Cover traces with `lp.pd.<domain>.{on,iso,ret,corrupt}` VCD swimlanes
        // and record formal LP violations for failing AAG assertions.
        for &idx in &added_indices {
            let (prop_name, kind, status_clone, depth_opt) = {
                let p = &s.props[idx];
                let d = match p.status {
                    Status::Cex { depth, .. } | Status::Covered { depth, .. } => depth,
                    _ => None,
                };
                (p.name.clone(), p.kind, p.status.clone(), d)
            };

            if matches!(status_clone, Status::Cex { .. } | Status::Covered { .. }) {
                let prop_btor = s.workdir.join(format!("prop_{idx}.btor2"));
                let prop_trace_btor = s.workdir.join(format!("prop_{idx}.trace.btor2"));
                if let Ok(raw_trace) = std::fs::read_to_string(&prop_trace_btor) {
                    if let Ok(aug) =
                        inject_lp_domain_trace_signals(&raw_trace, graph, resolved, top_ref)
                    {
                        if std::fs::write(&prop_trace_btor, &aug).is_ok() {
                            if let Ok((vcd_path, _)) =
                                s.write_trace(&prop_name, &prop_btor, None, depth_opt)
                            {
                                s.props[idx].trace = Some(vcd_path);
                            }
                        }
                    }
                }
            }

            if kind == Kind::Assert && matches!(status_clone, Status::Cex { .. }) {
                let rule_id = if prop_name.contains("lp_pst_no_illegal_") {
                    "LP_PST_ILLEGAL_REACHED"
                } else if prop_name.contains("lp_inrush_") {
                    "LP_INRUSH_BUDGET"
                } else if prop_name.contains("lp_ls_crossing_") {
                    "LP_LS_CORRUPTION"
                } else {
                    "LP_PMU_SEQ_FAIL"
                };
                let trace = s.props[idx].trace.clone();
                push_formal_violation(
                    s,
                    rule_id,
                    None,
                    None,
                    prop_name.clone(),
                    format!("formal LP property `{prop_name}` falsified"),
                    Some(prop_name),
                    trace,
                );
            }
        }
    }

    // 4. Prove power-aware retention preservation (`lp_ret_value_preserved_<reg>`).
    let (base_btor, _) = s.lower_for_coverage(LOW_POWER_TASK, false, false)?;
    let reset_steps = if s.reset.is_some() {
        s.reset_step_count()
    } else {
        0
    };
    let pa = build_pa_model(
        &base_btor,
        graph,
        resolved,
        top_ref,
        PaMode::TwoCopy,
        reset_steps,
    )?;
    prove::prove_retention_preservation(s, &pa)?;

    Ok(())
}

fn expr_is_top_primary_inputs(
    expr: &BoolExpr,
    scope: &str,
    top: Option<&str>,
    top_inputs: &HashSet<String>,
) -> bool {
    match expr {
        BoolExpr::ConstBool(_) | BoolExpr::Lit { .. } => true,
        BoolExpr::Sig(sig) => {
            let norm = normalize_sva_signal(sig, scope, top);
            top_inputs.contains(&norm)
        }
        BoolExpr::Not(x) => expr_is_top_primary_inputs(x, scope, top, top_inputs),
        BoolExpr::And(a, b)
        | BoolExpr::Or(a, b)
        | BoolExpr::Xor(a, b)
        | BoolExpr::Eq(a, b)
        | BoolExpr::Neq(a, b) => {
            expr_is_top_primary_inputs(a, scope, top, top_inputs)
                && expr_is_top_primary_inputs(b, scope, top, top_inputs)
        }
    }
}

fn collect_domain_async_reset_sva(
    graph: &StructuralGraph,
    cell_domain: &[Option<PowerDomainId>],
    pd_id: PowerDomainId,
    top: Option<&str>,
) -> Option<String> {
    let mut terms = Vec::new();
    let mut seen = HashSet::new();
    for cell in &graph.cells {
        if cell_domain[cell.id.0 as usize] != Some(pd_id) {
            continue;
        }
        for seq in cell.flops.iter().chain(cell.latches.iter()) {
            let Some(rst_nid) = seq.async_reset else {
                continue;
            };
            let active_high = seq.async_reset_active_high.unwrap_or(true);
            let rst_path = &graph.net(rst_nid).full_path;
            let sva_sig = normalize_sva_signal(rst_path, "", top);
            let key = (sva_sig.clone(), active_high);
            if seen.insert(key) {
                if active_high {
                    terms.push(format!("({sva_sig})"));
                } else {
                    terms.push(format!("(!({sva_sig}))"));
                }
            }
        }
    }
    if terms.is_empty() {
        None
    } else {
        Some(terms.join(" || "))
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn push_formal_violation(
    s: &mut Session,
    rule_id: &str,
    domain_src: Option<String>,
    domain_dst: Option<String>,
    signal: String,
    message: String,
    formal_prop: Option<String>,
    trace: Option<String>,
) {
    let dup = s.lp.violations.iter().any(|v| {
        v.rule_id == rule_id
            && v.signal == signal
            && v.status == LpStatus::FormalCex
            && v.formal_prop == formal_prop
    });
    if dup {
        return;
    }
    let meta = lookup_rule(rule_id);
    let severity = meta.map_or(LpSeverity::Error, |m| m.default_severity);
    let next_id = s.lp.violations.iter().map(|v| v.id).max().unwrap_or(0) + 1;
    s.lp.violations.push(LpViolation {
        id: next_id,
        rule_id: rule_id.to_string(),
        severity,
        stage: "formal".to_string(),
        domain_src,
        domain_dst,
        signal,
        width_bits: 1,
        raw_crossings: 1,
        message,
        upf_loc: None,
        rtl_loc: None,
        pst_witness: None,
        status: LpStatus::FormalCex,
        waiver_id: None,
        formal_prop,
        trace,
        auto_formal_meta: None,
    });
}
