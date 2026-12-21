//! UPF isolation/level-shifter/retention matching and domain-scoped Btor2 node rewriting.

use std::collections::{HashMap, HashSet, VecDeque};

use informal_ir::{Model, Op};
use informal_svlang::struct_graph::{CrossingGroup, ExprOpSummary, NetSegId, StructuralGraph};
use informal_upf::{
    endpoint_base_matches, glob, AppliesTo, IsolationStrategy, LevelShifterStrategy, PowerDomainId,
    ResolvedPowerIntent, RetentionStrategy, SignalEndpoint, StrategyMatch,
};

use super::super::pa_instrument::{compile_bool_expr, BtorEmitter};

pub(super) fn make_carrier_node(em: &mut BtorEmitter<'_>, w: u32, raw_ref: i64) -> u32 {
    let one = em.const_one(1);
    em.ite(w, one, raw_ref, raw_ref).unsigned_abs() as u32
}

pub(super) fn rewrite_ref_for_domain(
    m: &Model,
    em: &mut BtorEmitter<'_>,
    dst_pd: PowerDomainId,
    nref: i64,
    subst: &HashMap<(PowerDomainId, u32), i64>,
    memo: &mut HashMap<(PowerDomainId, u32), u32>,
) -> i64 {
    let base_id = nref.unsigned_abs() as u32;
    let mapped = rewrite_node_for_domain(m, em, dst_pd, base_id, subst, memo);
    if nref < 0 {
        -(mapped as i64)
    } else {
        mapped as i64
    }
}

fn rewrite_node_for_domain(
    m: &Model,
    em: &mut BtorEmitter<'_>,
    dst_pd: PowerDomainId,
    node_id: u32,
    subst: &HashMap<(PowerDomainId, u32), i64>,
    memo: &mut HashMap<(PowerDomainId, u32), u32>,
) -> u32 {
    if let Some(&sub_ref) = subst.get(&(dst_pd, node_id)) {
        if sub_ref > 0 {
            return sub_ref as u32;
        }
        let w = em.width_of(sub_ref).unwrap_or(1);
        return em.unary("not", w, -sub_ref).unsigned_abs() as u32;
    }
    if let Some(&cached) = memo.get(&(dst_pd, node_id)) {
        return cached;
    }
    let Some(l) = m.line(node_id) else {
        return node_id;
    };
    if matches!(
        l.op,
        Op::Const | Op::Constd | Op::Consth | Op::Zero | Op::One | Op::Ones | Op::Input | Op::State
    ) || l.args.is_empty()
    {
        memo.insert((dst_pd, node_id), node_id);
        return node_id;
    }
    let mut new_args = Vec::with_capacity(l.args.len());
    let mut changed = false;
    for &a in &l.args {
        let na = rewrite_ref_for_domain(m, em, dst_pd, a, subst, memo);
        if na != a {
            changed = true;
        }
        new_args.push(na);
    }
    let out_id = if !changed {
        node_id
    } else {
        let srt = l.sort.unwrap();
        let out_w = m.width(srt);
        em.emit_raw_op(l.op, srt, out_w, &new_args, &l.nums)
    };
    memo.insert((dst_pd, node_id), out_id);
    out_id
}

pub(super) fn collect_dst_identity_aliases(
    graph: &StructuralGraph,
    cell_domain: &[Option<PowerDomainId>],
    start: NetSegId,
    dst_pd: PowerDomainId,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut vis = HashSet::new();
    let mut q = VecDeque::new();
    vis.insert(start);
    q.push_back(start);
    while let Some(nid) = q.pop_front() {
        let seg = graph.net(nid);
        out.push(seg.full_path.clone());
        for ld in &seg.loads {
            if ld.op != ExprOpSummary::Identity {
                continue;
            }
            if let Some(next_net) = ld.dst_net {
                let next_cell = graph.net(next_net).cell;
                if cell_domain[next_cell.0 as usize] == Some(dst_pd) && vis.insert(next_net) {
                    q.push_back(next_net);
                }
            }
        }
    }
    out
}

pub(super) fn compile_iso_enable(
    em: &mut BtorEmitter<'_>,
    iso: &IsolationStrategy,
    top: Option<&str>,
) -> Option<i64> {
    let sig = iso.isolation_signal.as_deref()?;
    let scope = iso.ctrl_scope.as_deref().unwrap_or(&iso.scope);
    let expr = super::super::power_expr::BoolExpr::sig_with_sense(sig, iso.isolation_sense);
    compile_bool_expr(em, &expr, scope, top).ok()
}

pub(super) fn match_iso_for_crossing<'a>(
    graph: &StructuralGraph,
    resolved: &'a ResolvedPowerIntent,
    src_pd: PowerDomainId,
    dst_pd: PowerDomainId,
    group: &CrossingGroup,
) -> StrategyMatch<&'a IsolationStrategy> {
    let src_rngs: Vec<(u32, u32)> = group.src_ranges.iter().map(|r| (r.lo, r.hi)).collect();
    let dst_rngs: Vec<(u32, u32)> = group.dst_ranges.iter().map(|r| (r.lo, r.hi)).collect();
    let src_net = graph.net(group.src_base_net);
    let dst_net = graph.net(group.dst_base_net);
    let mut src_eps = vec![SignalEndpoint {
        upf_path: &src_net.upf_path,
        full_path: &src_net.full_path,
        esc_upf_path: None,
        width: src_net.width,
        packed_bounds: src_net.packed_bounds,
        ranges: &src_rngs,
    }];
    let mut dst_eps = vec![SignalEndpoint {
        upf_path: &dst_net.upf_path,
        full_path: &dst_net.full_path,
        esc_upf_path: None,
        width: dst_net.width,
        packed_bounds: dst_net.packed_bounds,
        ranges: &dst_rngs,
    }];
    let bpin_full;
    if let Some(bp) = group.boundary_pin {
        let bpin = graph.pin(bp);
        let cpath = &graph.cell(bpin.cell).path;
        bpin_full = if cpath.is_empty() {
            bpin.name.clone()
        } else {
            format!("{cpath}.{}", bpin.name)
        };
        let is_dst = bpin.cell == group.dst_cell && bpin.cell != group.src_cell;
        let ep = SignalEndpoint {
            upf_path: &bpin.upf_path,
            full_path: &bpin_full,
            esc_upf_path: None,
            width: bpin.width,
            packed_bounds: bpin.packed_bounds,
            ranges: if is_dst { &dst_rngs } else { &src_rngs },
        };
        if is_dst {
            dst_eps.push(ep);
        } else {
            src_eps.push(ep);
        }
    }
    resolved.match_isolation_crossing(
        Some(src_pd),
        Some(dst_pd),
        &src_eps,
        &dst_eps,
        AppliesTo::Both,
    )
}

pub(crate) fn match_ls_for_crossing<'a>(
    graph: &StructuralGraph,
    resolved: &'a ResolvedPowerIntent,
    src_pd: PowerDomainId,
    dst_pd: PowerDomainId,
    group: &CrossingGroup,
) -> StrategyMatch<&'a LevelShifterStrategy> {
    let src_rngs: Vec<(u32, u32)> = group.src_ranges.iter().map(|r| (r.lo, r.hi)).collect();
    let dst_rngs: Vec<(u32, u32)> = group.dst_ranges.iter().map(|r| (r.lo, r.hi)).collect();
    let src_net = graph.net(group.src_base_net);
    let dst_net = graph.net(group.dst_base_net);
    let mut src_eps = vec![SignalEndpoint {
        upf_path: &src_net.upf_path,
        full_path: &src_net.full_path,
        esc_upf_path: None,
        width: src_net.width,
        packed_bounds: src_net.packed_bounds,
        ranges: &src_rngs,
    }];
    let mut dst_eps = vec![SignalEndpoint {
        upf_path: &dst_net.upf_path,
        full_path: &dst_net.full_path,
        esc_upf_path: None,
        width: dst_net.width,
        packed_bounds: dst_net.packed_bounds,
        ranges: &dst_rngs,
    }];
    let bpin_full;
    if let Some(bp) = group.boundary_pin {
        let bpin = graph.pin(bp);
        let cpath = &graph.cell(bpin.cell).path;
        bpin_full = if cpath.is_empty() {
            bpin.name.clone()
        } else {
            format!("{cpath}.{}", bpin.name)
        };
        let is_dst = bpin.cell == group.dst_cell && bpin.cell != group.src_cell;
        let ep = SignalEndpoint {
            upf_path: &bpin.upf_path,
            full_path: &bpin_full,
            esc_upf_path: None,
            width: bpin.width,
            packed_bounds: bpin.packed_bounds,
            ranges: if is_dst { &dst_rngs } else { &src_rngs },
        };
        if is_dst {
            dst_eps.push(ep);
        } else {
            src_eps.push(ep);
        }
    }
    resolved.match_level_shifter_crossing(
        Some(src_pd),
        Some(dst_pd),
        &src_eps,
        &dst_eps,
        AppliesTo::Both,
    )
}

pub(super) fn match_retention_for_state<'a>(
    resolved: &'a ResolvedPowerIntent,
    pd_id: PowerDomainId,
    full_path: &str,
    upf_path: &str,
) -> Option<&'a RetentionStrategy> {
    let mut matched: Option<&'a RetentionStrategy> = None;
    for ret in &resolved.intent.retention_strategies {
        if resolved.resolve_domain(&ret.domain, &ret.scope) != Some(pd_id) {
            continue;
        }
        let excluded = ret
            .exclude_elements
            .iter()
            .any(|p| ret_elem_matches(p, upf_path, full_path));
        if excluded {
            continue;
        }
        let included = ret.elements.is_empty()
            || ret
                .elements
                .iter()
                .any(|p| ret_elem_matches(p, upf_path, full_path));
        if included {
            if ret.no_retention {
                return None;
            }
            matched = Some(ret);
        }
    }
    matched
}

fn ret_elem_matches(pat: &str, upf_path: &str, full_path: &str) -> bool {
    let p = pat.trim().trim_start_matches('/');
    if endpoint_base_matches(p, upf_path, full_path, None) || glob(p, upf_path) {
        return true;
    }
    let p_slash = p.replace('.', "/");
    if p_slash == upf_path || upf_path.starts_with(&format!("{p_slash}/")) {
        return true;
    }
    let leaf = upf_path.rsplit('/').next().unwrap_or(upf_path);
    p_slash == leaf
}
