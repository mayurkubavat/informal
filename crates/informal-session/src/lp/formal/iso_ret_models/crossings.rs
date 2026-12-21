//! Domain-crossing instrumentation: UPF isolation clamping, level-shifter
//! voltage/supply corruption, and memoized destination-domain Btor2 rewriting.

use std::collections::{HashMap, HashSet};

use informal_ir::{Model, Op};
use informal_svlang::struct_graph::{split_crossing_group_by_cuts, NetSegId, StructuralGraph};
use informal_upf::{
    ClampValue, LsRequirement, LsRule, PowerDomainId, PstSat, ResolvedPowerIntent, StrategyMatch,
};

use super::super::pa_instrument::{
    compile_bool_expr, domain_of_signal_path, domain_sig_by_id, resolve_btor_sig, sanitize_sym,
    strip_top_prefix, BtorEmitter, DomainBtorSignals,
};
use super::matching::{
    collect_dst_identity_aliases, compile_iso_enable, make_carrier_node, match_iso_for_crossing,
    match_ls_for_crossing, rewrite_ref_for_domain,
};
use super::{CrossingBoundaryInfo, PaMode};
use crate::lp::static_rtl::collect_strategy_slice_cuts;
use crate::miter::CondDivergence;

pub(super) struct CrossingPassCtx<'a> {
    pub m: &'a Model,
    pub graph: &'a StructuralGraph,
    pub resolved: &'a ResolvedPowerIntent,
    pub cell_domain: &'a [Option<PowerDomainId>],
    pub domains: &'a [DomainBtorSignals],
    pub state_domain: &'a HashMap<u32, PowerDomainId>,
    pub orig_next: &'a HashMap<u32, i64>,
    pub top: Option<&'a str>,
    pub mode: PaMode,
    pub skip_iso_nets: &'a HashSet<String>,
}

pub(super) fn instrument_crossings(
    ctx: &CrossingPassCtx<'_>,
    em: &mut BtorEmitter<'_>,
    next_overrides: &mut HashMap<u32, i64>,
    output_overrides: &mut HashMap<String, i64>,
    cond_divergences: &mut Vec<CondDivergence>,
) -> Vec<CrossingBoundaryInfo> {
    let CrossingPassCtx {
        m,
        graph,
        resolved,
        cell_domain,
        domains,
        state_domain,
        orig_next,
        top,
        mode,
        skip_iso_nets,
    } = *ctx;
    // 2. Instrument domain crossings (isolation clamps, level-shifter checks, and boundary corruption).
    let raw_edges = graph.extract_crossings(&|c| cell_domain[c.0 as usize].map(|d| d.0));
    let groups = graph.group_crossings(&raw_edges);
    let mut pst_sat = PstSat::build(resolved, informal_upf::DEFAULT_VOLTAGE_TOL_UV);

    // Map `(dst_domain, src_raw_node_id) -> boundary_node_ref` for non-constant sources.
    let mut dst_node_subst: HashMap<(PowerDomainId, u32), i64> = HashMap::new();
    let mut crossings: Vec<CrossingBoundaryInfo> = Vec::new();
    let mut seen_cross: HashSet<(PowerDomainId, PowerDomainId, NetSegId, NetSegId)> =
        HashSet::new();

    for group in &groups {
        let iso_cuts = collect_strategy_slice_cuts(graph, resolved, group, true);
        for sub in split_crossing_group_by_cuts(graph, group, &iso_cuts) {
            let Some(src_pd) = cell_domain[sub.src_cell.0 as usize] else {
                continue;
            };
            let Some(dst_pd) = cell_domain[sub.dst_cell.0 as usize] else {
                continue;
            };
            if src_pd == dst_pd {
                continue;
            }
            let Some(src_dom) = domain_sig_by_id(domains, src_pd).cloned() else {
                continue;
            };
            let Some(dst_dom) = domain_sig_by_id(domains, dst_pd).cloned() else {
                continue;
            };
            let src_ss_opt = resolved.primary_ss(src_pd);
            let dst_ss_opt = resolved.primary_ss(dst_pd);
            let ls_req = match (src_ss_opt, dst_ss_opt) {
                (Some(s_ss), Some(d_ss)) if !resolved.same_supply_class(s_ss, d_ss) => {
                    pst_sat.voltage_relation(s_ss, d_ss, informal_upf::DEFAULT_VOLTAGE_TOL_UV)
                }
                _ => LsRequirement::None,
            };
            let needs_ls = matches!(
                ls_req,
                LsRequirement::HighToLow { .. }
                    | LsRequirement::LowToHigh { .. }
                    | LsRequirement::Both { .. }
            );
            if mode != PaMode::IsoClampOnly && !src_dom.is_corruptible && !needs_ls {
                continue;
            }
            if !seen_cross.insert((src_pd, dst_pd, sub.src_base_net, sub.dst_base_net)) {
                continue;
            }

            let src_net = graph.net(sub.src_base_net);
            let dst_net = graph.net(sub.dst_base_net);
            if skip_iso_nets.contains(&src_net.upf_path)
                || skip_iso_nets.contains(&dst_net.upf_path)
                || skip_iso_nets.contains(&src_net.name)
                || skip_iso_nets.contains(&dst_net.name)
            {
                continue;
            }
            let Some((raw_src_ref, w)) = resolve_btor_sig(m, top, &src_net.full_path)
                .or_else(|| resolve_btor_sig(m, top, &dst_net.full_path))
            else {
                continue;
            };

            let iso_match = match_iso_for_crossing(graph, resolved, src_pd, dst_pd, &sub);
            let iso_strat = match iso_match {
                StrategyMatch::Matched(s) => Some(s),
                _ => None,
            };
            let sig_label = sanitize_sym(strip_top_prefix(&src_net.full_path, top));

            let cross_corr_disabled = resolved
                .is_corruption_disabled(src_pd, Some(&src_net.upf_path))
                || resolved.is_corruption_disabled(src_pd, Some(&dst_net.upf_path));
            // Create a dedicated non-constant boundary carrier when injecting corruption so
            // shared constants (`const 1 1`) or `src_pd` internal readers are never corrupted.
            let (mut boundary_ref, div_node) =
                if mode == PaMode::IsoClampOnly || cross_corr_disabled || !src_dom.is_corruptible {
                    (raw_src_ref, None)
                } else {
                    let carrier = make_carrier_node(em, w, raw_src_ref);
                    match mode {
                        PaMode::TwoCopy => {
                            cond_divergences.push(CondDivergence {
                                node_id: carrier,
                                corrupt_cond: src_dom.corrupt,
                                label: format!("cross_{sig_label}"),
                            });
                            (carrier as i64, Some(carrier))
                        }
                        PaMode::SingleCopySec => {
                            let xi = em.alloc_input(w, &format!("informal_lp_cross_{sig_label}"));
                            let cor = em.ite(w, src_dom.corrupt, xi as i64, raw_src_ref);
                            (cor, None)
                        }
                        PaMode::IsoClampOnly => (raw_src_ref, None),
                    }
                };

            let mut compiled_iso_en: Option<i64> = None;
            if let Some(iso) = iso_strat {
                if let Some(iso_en) = compile_iso_enable(em, iso, top) {
                    compiled_iso_en = Some(iso_en);
                    let clamp_val = match iso.clamp_value.unwrap_or(ClampValue::Zero) {
                        ClampValue::Zero => Some(em.const_zero(w)),
                        ClampValue::One => Some(em.const_ones(w)),
                        ClampValue::Latch => {
                            let lat = em.alloc_state(w, &format!("lp.iso.latch_{sig_label}"));
                            let z = em.const_zero(w);
                            em.emit_init(w, lat, z);
                            // Latch captures the un-corrupted/boundary value while transparent.
                            let lat_next = em.ite(w, iso_en, lat as i64, boundary_ref);
                            em.emit_next(w, lat, lat_next);
                            Some(lat as i64)
                        }
                        ClampValue::Any | ClampValue::Z => None,
                    };
                    if let Some(cv) = clamp_val {
                        boundary_ref = em.ite(w, iso_en, cv, boundary_ref);
                    } else if mode == PaMode::TwoCopy {
                        let any_node = make_carrier_node(em, w, boundary_ref);
                        cond_divergences.push(CondDivergence {
                            node_id: any_node,
                            corrupt_cond: iso_en,
                            label: format!("iso_any_{sig_label}"),
                        });
                        boundary_ref = any_node as i64;
                    } else if mode == PaMode::SingleCopySec {
                        let xi = em.alloc_input(w, &format!("informal_lp_isoany_{sig_label}"));
                        boundary_ref = em.ite(w, iso_en, xi as i64, boundary_ref);
                    }
                    if mode != PaMode::IsoClampOnly {
                        if let Some(iso_ss) = resolved.effective_iso_supply(iso) {
                            if let Some(iso_ok_expr) =
                                super::super::power_expr::supply_set_on_expr(resolved, iso_ss)
                            {
                                if let Ok(iso_ok) =
                                    compile_bool_expr(em, &iso_ok_expr, &iso.scope, top)
                                {
                                    let iso_off = em.not1(iso_ok);
                                    if mode == PaMode::TwoCopy {
                                        let sup_node = make_carrier_node(em, w, boundary_ref);
                                        cond_divergences.push(CondDivergence {
                                            node_id: sup_node,
                                            corrupt_cond: iso_off,
                                            label: format!("iso_sup_{sig_label}"),
                                        });
                                        boundary_ref = sup_node as i64;
                                    } else {
                                        let xi = em.alloc_input(
                                            w,
                                            &format!("informal_lp_isosup_{sig_label}"),
                                        );
                                        boundary_ref = em.ite(w, iso_off, xi as i64, boundary_ref);
                                    }
                                }
                            }
                        }
                    }
                }
            }

            let mut ls_div_node: Option<u32> = None;
            if needs_ls && mode != PaMode::IsoClampOnly && !cross_corr_disabled {
                if let (Some(src_ss), Some(dst_ss)) = (src_ss_opt, dst_ss_opt) {
                    let ls_match = match_ls_for_crossing(graph, resolved, src_pd, dst_pd, &sub);
                    let mut ls_bad_terms = Vec::new();
                    let active_both = em.and1(src_dom.on, dst_dom.on);
                    let unisolated_active = match compiled_iso_en {
                        Some(ie) => {
                            let not_ie = em.not1(ie);
                            em.and1(active_both, not_ie)
                        }
                        None => active_both,
                    };
                    match ls_match {
                        StrategyMatch::Suppressed(_) => {}
                        StrategyMatch::None => {
                            if let Some(uncov_e) =
                                super::super::power_expr::ls_uncovered_voltage_expr(
                                    resolved,
                                    src_ss,
                                    dst_ss,
                                    None,
                                    informal_upf::DEFAULT_VOLTAGE_TOL_UV,
                                )
                            {
                                if let Ok(uncov) = compile_bool_expr(em, &uncov_e, "", top) {
                                    ls_bad_terms.push(em.and1(uncov, unisolated_active));
                                }
                            }
                        }
                        StrategyMatch::Matched(ls) => {
                            let rule = ls.rule.or(Some(LsRule::Both));
                            if let Some(uncov_e) =
                                super::super::power_expr::ls_uncovered_voltage_expr(
                                    resolved,
                                    src_ss,
                                    dst_ss,
                                    rule,
                                    informal_upf::DEFAULT_VOLTAGE_TOL_UV,
                                )
                            {
                                if let Ok(uncov) = compile_bool_expr(em, &uncov_e, &ls.scope, top) {
                                    ls_bad_terms.push(em.and1(uncov, unisolated_active));
                                }
                            }
                            if let Some(ls_sup_on_e) =
                                super::super::power_expr::ls_supplies_on_expr(resolved, ls)
                            {
                                if let Ok(ls_sup_on) =
                                    compile_bool_expr(em, &ls_sup_on_e, &ls.scope, top)
                                {
                                    let ls_sup_off = em.not1(ls_sup_on);
                                    ls_bad_terms.push(em.and1(ls_sup_off, unisolated_active));
                                }
                            }
                        }
                    }
                    if !ls_bad_terms.is_empty() {
                        let mut ls_corrupt = em.any1(&ls_bad_terms);
                        if let Some(pr) = src_dom.post_reset {
                            ls_corrupt = em.and1(pr, ls_corrupt);
                        }
                        match mode {
                            PaMode::TwoCopy => {
                                let ls_node = make_carrier_node(em, w, boundary_ref);
                                cond_divergences.push(CondDivergence {
                                    node_id: ls_node,
                                    corrupt_cond: ls_corrupt,
                                    label: format!("ls_{sig_label}"),
                                });
                                boundary_ref = ls_node as i64;
                                ls_div_node = Some(ls_node);
                            }
                            PaMode::SingleCopySec => {
                                let xi = em.alloc_input(w, &format!("informal_lp_ls_{sig_label}"));
                                boundary_ref = em.ite(w, ls_corrupt, xi as i64, boundary_ref);
                            }
                            PaMode::IsoClampOnly => {}
                        }
                    }
                }
            }

            let raw_src_id = raw_src_ref.unsigned_abs() as u32;
            let raw_is_const = m.line(raw_src_id).is_some_and(|l| {
                matches!(
                    l.op,
                    Op::Const | Op::Constd | Op::Consth | Op::Zero | Op::One | Op::Ones
                )
            });
            if !raw_is_const && raw_src_ref > 0 {
                dst_node_subst.insert((dst_pd, raw_src_id), boundary_ref);
            } else {
                // Constant-driven crossing: attach boundary directly to `dst_net` and any
                // same-domain direct identity aliases (e.g., `core_valid = 1'b1; assign valid_o = core_valid;`).
                for alias_path in
                    collect_dst_identity_aliases(graph, cell_domain, sub.dst_base_net, dst_pd)
                {
                    output_overrides.insert(alias_path.clone(), boundary_ref);
                    if let Some(rel) = top
                        .and_then(|t| alias_path.strip_prefix(t))
                        .and_then(|r| r.strip_prefix('.'))
                    {
                        output_overrides.insert(rel.to_string(), boundary_ref);
                    }
                }
            }

            crossings.push(CrossingBoundaryInfo {
                signal: strip_top_prefix(&src_net.full_path, top).to_string(),
                src_net: sub.src_base_net,
                dst_net: sub.dst_base_net,
                src_domain: src_pd,
                dst_domain: dst_pd,
                src_domain_name: src_dom.name.clone(),
                dst_domain_name: dst_dom.name.clone(),
                has_iso: iso_strat.is_some(),
                boundary_node: boundary_ref,
                width: w,
                corrupt_cond: src_dom.corrupt,
                divergence_node: div_node,
                ls_divergence_node: ls_div_node,
            });
        }
    }

    // 3. Rewire `dst_pd` state next-expressions and `dst_pd` outputs using memoized domain substitution.
    if !dst_node_subst.is_empty() {
        let mut subst_memo: HashMap<(PowerDomainId, u32), u32> = HashMap::new();

        for (&st_id, &dst_pd) in state_domain {
            if !dst_node_subst.keys().any(|&(dpd, _)| dpd == dst_pd) {
                continue;
            }
            if let Some(&nref) = orig_next.get(&st_id) {
                let rewritten =
                    rewrite_ref_for_domain(m, em, dst_pd, nref, &dst_node_subst, &mut subst_memo);
                if rewritten != nref {
                    next_overrides.insert(st_id, rewritten);
                }
            }
        }

        for l in m.with_op(Op::Output) {
            let (Some(&arg), Some(sym)) = (l.args.first(), l.symbol.as_deref()) else {
                continue;
            };
            if output_overrides.contains_key(sym) {
                continue;
            }
            let Some(dst_pd) = domain_of_signal_path(graph, cell_domain, top, sym) else {
                continue;
            };
            if !dst_node_subst.keys().any(|&(dpd, _)| dpd == dst_pd) {
                continue;
            }
            let rewritten =
                rewrite_ref_for_domain(m, em, dst_pd, arg, &dst_node_subst, &mut subst_memo);
            if rewritten != arg {
                output_overrides.insert(sym.to_string(), rewritten);
            }
        }
    }

    crossings
}
