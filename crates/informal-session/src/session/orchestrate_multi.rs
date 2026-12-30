//! COI-clustered multi-property passes for [`Session::prove`]:
//! - Pass 0: in-memory shared-unrolling multi-bad BMC pre-sweep
//!   (`run_multi_bad_presweep`).
//! - Stage B (Pass 2): shared-frame multi-property IC3/PDR (`run_multi_ic3_pass`).
//! - Standalone per-property certificate projection (`certify_isolated_cex`,
//!   `certify_isolated_safe`).

use super::backpressure::{budget_for, pass1_sweep_cap, remaining_batch};
use super::orchestrate::{PendingTarget, PreparedTarget, ProveTargetsCtx};
use super::prove::CheckOneOutcome;
use super::types::*;
use informal_engine::Verdict;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// A cluster of safety targets sharing identical `self_helpers` and high COI
/// state overlap, solved jointly in memory by Pass 0 multi-bad BMC or Stage B
/// shared-frame multi-property IC3.
pub(super) struct MultiBadCluster {
    /// Target positions into the caller's slice.
    pub(super) members: Vec<usize>,
    /// Shared sorted `self_helpers` excluded for this cluster.
    pub(super) self_helpers: Vec<String>,
}

impl Session {
    /// Build COI-clustered groups for Pass 0 multi-bad BMC and Stage B
    /// shared-frame multi-property IC3. Groups eligible single-`Op::Bad` safety
    /// targets by exact sorted `self_helpers`, then greedily clusters by COI
    /// state overlap (`Jaccard >= 0.25`, combined latch bits `<= 8192`).
    pub(super) fn build_safety_clusters(
        &self,
        m: &informal_ir::Model,
        items: &[(usize, usize, &PreparedTarget<'_>)],
    ) -> Vec<MultiBadCluster> {
        let mut array_state_ids: HashSet<u32> = HashSet::new();
        let mut state_bits: HashMap<u32, usize> = HashMap::new();
        for l in m.with_op(informal_ir::Op::State) {
            match l.sort.and_then(|sid| m.sort(sid)) {
                Some(informal_ir::Sort::Array { .. }) => {
                    array_state_ids.insert(l.id);
                }
                Some(informal_ir::Sort::BitVec(w)) => {
                    state_bits.insert(l.id, w as usize);
                }
                None => {}
            }
        }
        // Count `Op::Bad` lines per symbol: a symbol with > 1 `Op::Bad` line
        // must NEVER enter a multi-property cluster (proving one `bad` line
        // could falsely retire the symbol and drop a real CEX on the other).
        let mut bad_counts: HashMap<&str, usize> = HashMap::new();
        for l in m.with_op(informal_ir::Op::Bad) {
            if let Some(sym) = l.symbol.as_deref() {
                *bad_counts.entry(sym).or_insert(0) += 1;
            }
        }
        let justice_syms: HashSet<&str> = m
            .with_op(informal_ir::Op::Justice)
            .filter_map(|l| l.symbol.as_deref())
            .collect();

        // Check whether global constraints reference any `Sort::Array` state.
        let constr_touches_array = if array_state_ids.is_empty() {
            false
        } else {
            let mut st_upds: HashMap<u32, Vec<u32>> = HashMap::new();
            let mut todo: Vec<u32> = Vec::new();
            for l in m.lines() {
                match l.op {
                    informal_ir::Op::Init | informal_ir::Op::Next => {
                        if let Some(&st) = l.args.first() {
                            st_upds
                                .entry(st.unsigned_abs() as u32)
                                .or_default()
                                .push(l.id);
                        }
                    }
                    informal_ir::Op::Constraint => todo.push(l.id),
                    _ => {}
                }
            }
            let mut vis = HashSet::new();
            let mut hit_arr = false;
            while let Some(id) = todo.pop() {
                if !vis.insert(id) {
                    continue;
                }
                if array_state_ids.contains(&id) {
                    hit_arr = true;
                    break;
                }
                let Some(l) = m.line(id) else { continue };
                for &a in &l.args {
                    todo.push(a.unsigned_abs() as u32);
                }
                if l.op == informal_ir::Op::State {
                    if let Some(upds) = st_upds.get(&id) {
                        todo.extend_from_slice(upds);
                    }
                }
            }
            hit_arr
        };
        if constr_touches_array {
            return Vec::new();
        }

        let mut by_helpers: BTreeMap<Vec<String>, Vec<(usize, HashSet<u32>)>> = BTreeMap::new();
        let mut seen_checks: HashSet<&str> = HashSet::new();
        for &(slot_idx, prop_idx, prep) in items {
            if self.props[prop_idx].bound.is_some() || self.is_liveness_prop(&self.props[prop_idx])
            {
                continue;
            }
            if bad_counts.get(prep.check.as_str()) != Some(&1)
                || justice_syms.contains(prep.check.as_str())
                || !seen_checks.insert(prep.check.as_str())
            {
                continue;
            }
            let cone = informal_ir::bad_state_cone(m, &prep.check);
            if !array_state_ids.is_empty() && cone.iter().any(|id| array_state_ids.contains(id)) {
                continue;
            }
            by_helpers
                .entry(prep.self_helpers.clone())
                .or_default()
                .push((slot_idx, cone));
        }

        const MAX_CLUSTER_LATCH_BITS: usize = 8192;
        const MAX_CLUSTER_MEMBERS: usize = 64;
        let mut out = Vec::new();
        for (helpers, items) in by_helpers {
            if items.len() < 2 {
                continue;
            }
            struct Acc {
                members: Vec<usize>,
                states: HashSet<u32>,
                bits: usize,
            }
            let mut accs: Vec<Acc> = Vec::new();
            for (slot_idx, cone) in items {
                let cone_bits: usize = cone
                    .iter()
                    .map(|id| state_bits.get(id).copied().unwrap_or(0))
                    .sum();
                let mut best: Option<(usize, f64)> = None;
                for (ci, acc) in accs.iter().enumerate() {
                    if acc.members.len() >= MAX_CLUSTER_MEMBERS {
                        continue;
                    }
                    let inter = cone.iter().filter(|id| acc.states.contains(id)).count();
                    let union = cone.len() + acc.states.len() - inter;
                    let jaccard = if union == 0 {
                        1.0
                    } else {
                        inter as f64 / union as f64
                    };
                    if jaccard < 0.25 {
                        continue;
                    }
                    let added_bits: usize = cone
                        .iter()
                        .filter(|id| !acc.states.contains(id))
                        .map(|id| state_bits.get(id).copied().unwrap_or(0))
                        .sum();
                    if acc.bits.saturating_add(added_bits) > MAX_CLUSTER_LATCH_BITS {
                        continue;
                    }
                    if best.is_none_or(|(_, b)| jaccard > b) {
                        best = Some((ci, jaccard));
                    }
                }
                if let Some((ci, _)) = best {
                    let acc = &mut accs[ci];
                    for id in cone {
                        if acc.states.insert(id) {
                            acc.bits = acc
                                .bits
                                .saturating_add(state_bits.get(&id).copied().unwrap_or(0));
                        }
                    }
                    acc.members.push(slot_idx);
                } else {
                    accs.push(Acc {
                        members: vec![slot_idx],
                        states: cone,
                        bits: cone_bits,
                    });
                }
            }
            for acc in accs {
                if acc.members.len() >= 2 {
                    out.push(MultiBadCluster {
                        members: acc.members,
                        self_helpers: helpers.clone(),
                    });
                }
            }
        }
        out
    }

    /// Pass 0: COI-clustered in-memory multi-bad BMC pre-sweep.
    /// Retires shallow CEXs/cover hits immediately without upfront per-target
    /// `.btor2` writes and records reached `max_bound` on surviving targets.
    pub(super) fn run_multi_bad_presweep(
        &mut self,
        targets: &[usize],
        preps: &[Option<PreparedTarget<'_>>],
        settled: &mut [bool],
        prior_bounds: &mut [Option<u32>],
        ctx: &ProveTargetsCtx<'_>,
        workers: usize,
    ) {
        let Some(m) = ctx.parsed_model else {
            return;
        };
        if self.prove_bound.is_some()
            || !ctx.engines.iter().any(|e| e.name() == "informal-bmc")
            || (!self.engine_filter.is_empty()
                && !self.engine_filter.iter().any(|e| e == "informal-bmc"))
        {
            return;
        }
        let items: Vec<(usize, usize, &PreparedTarget<'_>)> = targets
            .iter()
            .enumerate()
            .filter_map(|(k, &i)| Some((k, i, preps[k].as_ref()?)))
            .collect();
        let clusters = self.build_safety_clusters(m, &items);
        if clusters.is_empty() {
            return;
        }

        let p1_cap = pass1_sweep_cap(
            ctx.total_time_limit,
            self.time_limit,
            targets.len(),
            workers,
        );
        let p1_total = p1_cap.saturating_mul(targets.len().max(1) as u32) / (workers.max(1) as u32);
        let mut pass0_total = Duration::from_secs(3)
            .min(p1_total / 2)
            .min(self.time_limit / 2);
        if let Some(total) = ctx.total_time_limit {
            pass0_total = pass0_total.min(total.mul_f64(0.15));
        }
        if let Some(rem) = remaining_batch(ctx.batch_deadline) {
            pass0_total = pass0_total.min(rem.mul_f64(0.15));
        }
        if pass0_total < Duration::from_millis(50) {
            return;
        }

        let pass0_deadline = Instant::now() + pass0_total;
        let effective_dl = Some(
            ctx.batch_deadline
                .map_or(pass0_deadline, |dl| dl.min(pass0_deadline)),
        );
        let per_cluster_floor = Duration::from_millis(100).min(pass0_total);
        let per_cluster_cap = (pass0_total / (clusters.len() as u32))
            .clamp(per_cluster_floor, Duration::from_secs(3));

        for cluster in clusters {
            if self.stop.load(Ordering::SeqCst) {
                break;
            }
            let Some(cluster_budget) = budget_for(effective_dl, per_cluster_cap) else {
                break;
            };
            let keep_syms: Vec<&str> = cluster
                .members
                .iter()
                .filter_map(|&k| preps[k].as_ref().map(|p| p.check.as_str()))
                .collect();
            let Some((cluster_model, ordered_syms)) =
                informal_ir::isolate_targets_and_prune(m, &keep_syms, &cluster.self_helpers)
            else {
                continue;
            };
            let sym_to_k: HashMap<&str, usize> = cluster
                .members
                .iter()
                .filter_map(|&k| preps[k].as_ref().map(|p| (p.check.as_str(), k)))
                .collect();

            let t0 = Instant::now();
            let before_usage = crate::stats::Usage::now();
            let mut raw_hits: Vec<(usize, informal_bmc::MultiBadHit, u128)> = Vec::new();
            let mut hit_k_seen: HashSet<usize> = HashSet::new();
            let out = match informal_bmc::check_multi_bad_model(
                &cluster_model,
                cluster_budget,
                self.max_trace_length,
                Some(self.stop.as_ref()),
                &mut |hit| {
                    if let Some(&k) = ordered_syms
                        .get(hit.bad_idx)
                        .and_then(|s| sym_to_k.get(s.as_str()))
                    {
                        if hit_k_seen.insert(k) {
                            raw_hits.push((k, hit, t0.elapsed().as_millis()));
                        }
                    }
                },
            ) {
                Ok(o) => o,
                Err(_) => continue,
            };
            let cluster_usage = before_usage.zip(crate::stats::Usage::now());

            for (k, hit, ms) in raw_hits {
                let i = targets[k];
                let slot = ctx.base + k;
                let Some(prep) = preps[k].as_ref() else {
                    continue;
                };
                if prep.ensure_on_disk(Some(m)).is_err() {
                    continue;
                }
                prep.lazy_trace.materialize(&prep.path);
                let Ok((trace_path, d, fallback_cert)) = self.write_trace_with_cert(
                    &self.props[i].name,
                    &prep.path,
                    Some(&hit.witness),
                    Some(hit.depth),
                ) else {
                    continue;
                };

                let mut cert_line = None;
                let cert_owned = fallback_cert.or_else(|| {
                    self.certify_isolated_cex(
                        &prep.path,
                        &hit.witness,
                        hit.depth,
                        ctx.batch_deadline,
                    )
                });
                if let Some(cert_dir) = &self.certificates {
                    let Some(verified_cert) = cert_owned.as_ref() else {
                        continue;
                    };
                    let verdict = Verdict::Unsafe {
                        depth: Some(d as u32),
                    };
                    match informal_bmc::certificate::write_if_certifiable(
                        cert_dir,
                        &prep.path,
                        "informal-bmc",
                        &verdict,
                        Some(verified_cert),
                    ) {
                        Ok(Some(s)) => {
                            cert_line = Some(s.line());
                            self.log(&format!("{}: {}", self.props[i].name, s.line()));
                        }
                        Ok(None) => continue,
                        Err(e) => {
                            self.log(&format!(
                                "{}: certificate not written: {e:#}",
                                self.props[i].name
                            ));
                            continue;
                        }
                    }
                }

                let kind = self.props[i].kind;
                let status = match kind {
                    Kind::Cover => Status::Covered {
                        engine: "informal-bmc".into(),
                        depth: Some(d as u32),
                        ms,
                    },
                    _ => Status::Cex {
                        engine: "informal-bmc".into(),
                        depth: Some(d as u32),
                        ms,
                    },
                };
                let run = informal_engine::portfolio::EngineRun {
                    engine: "informal-bmc".into(),
                    outcome: informal_engine::portfolio::RunOutcome::Won,
                    ms,
                    depth: Some(d as u32),
                };
                let runs = vec![run];
                let mut stats = crate::stats::ProofStats::of_run(
                    &status,
                    &runs,
                    ms,
                    cert_owned.as_ref(),
                    cluster_usage,
                );
                stats.certificate = cert_line;
                let outcome = CheckOneOutcome {
                    status,
                    trace: Some(trace_path),
                    runs,
                    stats: Some(stats),
                    certificate: cert_owned,
                };
                let _ = self.record_target_result(
                    i,
                    slot,
                    ctx.tracker,
                    ctx.batch_deadline,
                    None,
                    outcome,
                );
                settled[k] = true;
            }

            if let Some(bound) = out.max_bound {
                for &k in &cluster.members {
                    if !settled[k] {
                        prior_bounds[k] = Some(prior_bounds[k].map_or(bound, |b| b.max(bound)));
                        if let Some(t) = ctx.tracker {
                            t.bound(ctx.base + k, "informal-bmc", Some(bound));
                        }
                    }
                }
            }
        }
    }

    /// Stage B (Pass 2): COI-clustered shared-frame multi-property IC3/PDR.
    ///
    /// Runs before per-target Pass 2 / Pass 3 for COI clusters with `>= 2`
    /// surviving safety targets, streaming verified `Proven` / `Unreachable`
    /// and `Cex` / `Covered` verdicts live via [`Self::record_target_result`].
    pub(super) fn run_multi_ic3_pass<'a>(
        &mut self,
        mut pending: Vec<PendingTarget<'a>>,
        ctx: &ProveTargetsCtx<'a>,
    ) -> (Vec<PendingTarget<'a>>, bool) {
        let Some(m) = ctx.parsed_model else {
            return (pending, false);
        };
        if pending.len() < 2 || self.prove_bound.is_some() {
            return (pending, false);
        }
        let ic3_avail = ctx.engines.iter().any(|e| e.name() == "informal-ic3");
        let filter_ok = self.engine_filter.is_empty()
            || self
                .engine_filter
                .iter()
                .any(|e| e == "informal-ic3" || e == "informal-bmc");
        if !ic3_avail || !filter_ok {
            return (pending, false);
        }

        let clusters = {
            let items: Vec<(usize, usize, &PreparedTarget<'_>)> = pending
                .iter()
                .enumerate()
                .map(|(p_idx, item)| (p_idx, item.i, &item.prep))
                .collect();
            self.build_safety_clusters(m, &items)
        };
        if clusters.is_empty() {
            return (pending, false);
        }

        if let Some(t) = ctx.tracker {
            t.set_phase(Some("medium"));
        }

        let pending_total = pending.len();
        let mut settled_pending = vec![false; pending_total];

        for cluster in clusters {
            if self.stop.load(Ordering::SeqCst) {
                break;
            }
            let cluster_size = cluster.members.len();
            let ratio = 0.45 * (cluster_size as f64) / (pending_total.max(1) as f64);
            let base_share = match remaining_batch(ctx.batch_deadline) {
                Some(rem) => rem.mul_f64(ratio),
                None => self
                    .time_limit
                    .mul_f64(ratio)
                    .max(Duration::from_secs(2).min(self.time_limit)),
            };
            let cluster_cap = base_share.min(Duration::from_secs(30)).min(self.time_limit);
            let Some(cluster_budget) = budget_for(ctx.batch_deadline, cluster_cap) else {
                break;
            };
            if cluster_budget < Duration::from_millis(100) {
                continue;
            }

            let keep_syms: Vec<&str> = cluster
                .members
                .iter()
                .map(|&p_idx| pending[p_idx].prep.check.as_str())
                .collect();
            let Some((cluster_model, ordered_syms)) =
                informal_ir::isolate_targets_and_prune(m, &keep_syms, &cluster.self_helpers)
            else {
                continue;
            };
            let sym_to_pidx: HashMap<&str, usize> = cluster
                .members
                .iter()
                .map(|&p_idx| (pending[p_idx].prep.check.as_str(), p_idx))
                .collect();

            if let Some(t) = ctx.tracker {
                for &p_idx in &cluster.members {
                    t.running(ctx.base + pending[p_idx].k);
                }
            }

            let stop_arc = self.stop.clone();
            let hub = ctx.lemma_hub.cloned();
            let t0 = Instant::now();
            let before_usage = crate::stats::Usage::now();

            let _ = informal_bmc::check_multi_ic3_model(
                &cluster_model,
                cluster_budget,
                Some(stop_arc.clone()),
                hub,
                &mut |ev| {
                    let ms = t0.elapsed().as_millis();
                    let usage = before_usage.zip(crate::stats::Usage::now());
                    match ev {
                        informal_bmc::MultiIc3Settled::Safe {
                            bad_idx,
                            canonical_clauses,
                        } => {
                            let Some(&p_idx) = ordered_syms
                                .get(bad_idx)
                                .and_then(|s| sym_to_pidx.get(s.as_str()))
                            else {
                                return;
                            };
                            if settled_pending[p_idx] {
                                return;
                            }
                            let item = &pending[p_idx];
                            let i = item.i;
                            let slot = ctx.base + item.k;
                            let mut cert_owned = None;
                            let mut cert_line = None;
                            if let Some(cert_dir) = &self.certificates {
                                if item.prep.ensure_on_disk(Some(m)).is_err() {
                                    return;
                                }
                                let Some(verified_cert) = self.certify_isolated_safe(
                                    &item.prep.path,
                                    &canonical_clauses,
                                    ctx.batch_deadline,
                                ) else {
                                    return;
                                };
                                match informal_bmc::certificate::write_if_certifiable(
                                    cert_dir,
                                    &item.prep.path,
                                    "informal-ic3",
                                    &Verdict::Safe,
                                    Some(&verified_cert),
                                ) {
                                    Ok(Some(s)) => {
                                        cert_line = Some(s.line());
                                        self.log(&format!("{}: {}", self.props[i].name, s.line()));
                                        cert_owned = Some(verified_cert);
                                    }
                                    Ok(None) => return,
                                    Err(e) => {
                                        self.log(&format!(
                                            "{}: certificate not written: {e:#}",
                                            self.props[i].name
                                        ));
                                        return;
                                    }
                                }
                            }
                            let status = match self.props[i].kind {
                                Kind::Cover => Status::Unreachable {
                                    engine: "informal-ic3".into(),
                                    ms,
                                },
                                _ => Status::Proven {
                                    engine: "informal-ic3".into(),
                                    ms,
                                },
                            };
                            let runs = vec![informal_engine::portfolio::EngineRun {
                                engine: "informal-ic3".into(),
                                outcome: informal_engine::portfolio::RunOutcome::Won,
                                ms,
                                depth: None,
                            }];
                            let mut stats = crate::stats::ProofStats::of_run(
                                &status,
                                &runs,
                                ms,
                                cert_owned.as_ref(),
                                usage,
                            );
                            stats.certificate = cert_line;
                            let outcome = CheckOneOutcome {
                                status,
                                trace: None,
                                runs,
                                stats: Some(stats),
                                certificate: cert_owned,
                            };
                            let _ = self.record_target_result(
                                i,
                                slot,
                                ctx.tracker,
                                ctx.batch_deadline,
                                item.prior_bound,
                                outcome,
                            );
                            settled_pending[p_idx] = true;
                        }
                        informal_bmc::MultiIc3Settled::Unsafe {
                            bad_idx,
                            depth,
                            witness,
                            ..
                        } => {
                            let Some(&p_idx) = ordered_syms
                                .get(bad_idx)
                                .and_then(|s| sym_to_pidx.get(s.as_str()))
                            else {
                                return;
                            };
                            if settled_pending[p_idx] {
                                return;
                            }
                            let item = &pending[p_idx];
                            let i = item.i;
                            let slot = ctx.base + item.k;
                            if item.prep.ensure_on_disk(Some(m)).is_err() {
                                return;
                            }
                            item.prep.lazy_trace.materialize(&item.prep.path);
                            let Ok((trace_path, d, fallback_cert)) = self.write_trace_with_cert(
                                &self.props[i].name,
                                &item.prep.path,
                                Some(&witness),
                                Some(depth),
                            ) else {
                                return;
                            };
                            let mut cert_line = None;
                            let cert_owned = fallback_cert.or_else(|| {
                                self.certify_isolated_cex(
                                    &item.prep.path,
                                    &witness,
                                    depth,
                                    ctx.batch_deadline,
                                )
                            });
                            if let Some(cert_dir) = &self.certificates {
                                let Some(verified_cert) = cert_owned.as_ref() else {
                                    return;
                                };
                                let verdict = Verdict::Unsafe {
                                    depth: Some(d as u32),
                                };
                                match informal_bmc::certificate::write_if_certifiable(
                                    cert_dir,
                                    &item.prep.path,
                                    "informal-ic3",
                                    &verdict,
                                    Some(verified_cert),
                                ) {
                                    Ok(Some(s)) => {
                                        cert_line = Some(s.line());
                                        self.log(&format!("{}: {}", self.props[i].name, s.line()));
                                    }
                                    Ok(None) => return,
                                    Err(e) => {
                                        self.log(&format!(
                                            "{}: certificate not written: {e:#}",
                                            self.props[i].name
                                        ));
                                        return;
                                    }
                                }
                            }
                            let status = match self.props[i].kind {
                                Kind::Cover => Status::Covered {
                                    engine: "informal-ic3".into(),
                                    depth: Some(d as u32),
                                    ms,
                                },
                                _ => Status::Cex {
                                    engine: "informal-ic3".into(),
                                    depth: Some(d as u32),
                                    ms,
                                },
                            };
                            let runs = vec![informal_engine::portfolio::EngineRun {
                                engine: "informal-ic3".into(),
                                outcome: informal_engine::portfolio::RunOutcome::Won,
                                ms,
                                depth: Some(d as u32),
                            }];
                            let mut stats = crate::stats::ProofStats::of_run(
                                &status,
                                &runs,
                                ms,
                                cert_owned.as_ref(),
                                usage,
                            );
                            stats.certificate = cert_line;
                            let outcome = CheckOneOutcome {
                                status,
                                trace: Some(trace_path),
                                runs,
                                stats: Some(stats),
                                certificate: cert_owned,
                            };
                            let _ = self.record_target_result(
                                i,
                                slot,
                                ctx.tracker,
                                ctx.batch_deadline,
                                item.prior_bound,
                                outcome,
                            );
                            settled_pending[p_idx] = true;
                        }
                    }
                },
            );

            let share = t0.elapsed() / (cluster_size.max(1) as u32);
            for &p_idx in &cluster.members {
                if !settled_pending[p_idx] {
                    pending[p_idx].spent = pending[p_idx].spent.saturating_add(share);
                    if let Some(t) = ctx.tracker {
                        t.defer(ctx.base + pending[p_idx].k);
                    }
                }
            }
        }

        let stopped = self.stop.load(Ordering::SeqCst);
        let remaining: Vec<PendingTarget<'a>> = pending
            .into_iter()
            .enumerate()
            .filter_map(|(p_idx, item)| (!settled_pending[p_idx]).then_some(item))
            .collect();
        (remaining, stopped)
    }
}
