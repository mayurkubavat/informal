//! Diverse CEX clustering for environment debugging: samples multiple
//! distinct counterexample traces at the shortest failure depth and extracts
//! the minimal common interface violation as advisory `assume` proposals.

use anyhow::Result;
use informal_aig::{var, Aig, Init};
use informal_bmc::certify::{self, Trace};
use informal_bmc::unroll::Unroll;
use informal_engine::RunContext;
use informal_sat::{Answer, Sat};
use serde::Serialize;
use std::time::{Duration, Instant};

/// A candidate missing environment `assume` proposed by diverse CEX clustering.
/// Proposals are strictly advisory and never auto-applied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProposedAssume {
    /// Human-readable SVA-like assumption (`!illegal_op`, `!(valid && !ready)`).
    pub expression: String,
    /// Number of sampled diverse CEX traces exhibiting the forbidden event.
    pub support_count: usize,
    /// Total number of diverse CEX traces sampled.
    pub total_cex: usize,
    /// Number of primary inputs referenced by this proposal (`1` or `2`).
    pub arity: usize,
    /// Primary input indices (`Aig::inputs` indices) involved.
    pub input_indices: Vec<usize>,
}

/// Output of [`cluster_diverse_cex`].
#[derive(Debug, Clone, Serialize)]
pub struct CexClusterReport {
    /// Shortest reachable counterexample depth found within `max_depth`, if any.
    pub cex_depth: Option<usize>,
    /// Number of distinct replay-verified counterexample traces sampled.
    pub sampled_cex: usize,
    /// Advisory candidate environment `assume` proposals ranked by support.
    pub proposals: Vec<ProposedAssume>,
    /// Always `false`: proposals require explicit user/policy approval.
    pub auto_applied: bool,
}

/// Sample up to `max_samples` distinct counterexample traces at the shortest
/// reachable failure depth `<= max_depth`, independently replay-verify each
/// trace, and rank common interface violations across all sampled CEXs.
pub fn cluster_diverse_cex<F>(
    g: &Aig,
    max_depth: usize,
    max_samples: usize,
    make_sat: F,
) -> Result<(CexClusterReport, Vec<Trace>)>
where
    F: Fn() -> Box<dyn Sat> + Copy + Sync + 'static,
{
    let ctx = RunContext::new(Duration::from_secs(3600));
    cluster_diverse_cex_ctx(g, max_depth, max_samples, make_sat, &ctx)
}

/// [`cluster_diverse_cex`] honoring cooperative cancellation and SAT termination via `ctx`.
pub fn cluster_diverse_cex_ctx<F>(
    g: &Aig,
    max_depth: usize,
    max_samples: usize,
    make_sat: F,
    ctx: &RunContext,
) -> Result<(CexClusterReport, Vec<Trace>)>
where
    F: Fn() -> Box<dyn Sat> + Copy + Sync + 'static,
{
    if g.bads.is_empty() || max_samples == 0 || ctx.should_stop() {
        return Ok((
            CexClusterReport {
                cex_depth: None,
                sampled_cex: 0,
                proposals: Vec::new(),
                auto_applied: false,
            },
            Vec::new(),
        ));
    }

    let mut sat = make_sat();
    let cancel = ctx.cancel.clone();
    let deadline = ctx.deadline;
    sat.set_terminate(Box::new(move || {
        cancel.is_cancelled() || Instant::now() >= deadline || informal_engine::memory::exceeded()
    }));
    let mut u = Unroll::new(g, sat, false);
    let mut found_depth = None;
    for d in 0..=max_depth {
        if u.add_frame_until(true, &|| ctx.should_stop()).is_none() {
            break;
        }
        let any_bad = u.new_var();
        let mut or_clause = vec![-any_bad];
        for &b in &g.bads {
            or_clause.push(u.lit(d, b));
        }
        u.sat.add_clause(&or_clause);
        match u.sat.solve(&[any_bad]) {
            Answer::Sat => {
                found_depth = Some(d);
                // Fix `any_bad` true permanently at this depth for diverse sampling.
                u.sat.add_clause(&[any_bad]);
                break;
            }
            Answer::Unknown => break,
            Answer::Unsat => {}
        }
    }

    let Some(depth) = found_depth else {
        return Ok((
            CexClusterReport {
                cex_depth: None,
                sampled_cex: 0,
                proposals: Vec::new(),
                auto_applied: false,
            },
            Vec::new(),
        ));
    };

    let mut traces = Vec::new();
    for _ in 0..max_samples {
        if ctx.should_stop() || u.sat.solve(&[]) != Answer::Sat {
            break;
        }
        let mut block_clause = Vec::new();
        let mut init = Vec::with_capacity(g.latches.len());
        for l in &g.latches {
            let sl = u.lit(0, l.lit);
            let val = u.sat.value(sl);
            init.push(val);
            // Block free initial-state choices alongside primary inputs so designs
            // with `Init::Free` latches yield genuinely distinct traces.
            if l.init == Init::Free {
                block_clause.push(if val { -sl } else { sl });
            }
        }
        let mut inputs = Vec::with_capacity(depth + 1);
        for f in 0..=depth {
            let mut row = Vec::with_capacity(g.inputs.len());
            for &inp in &g.inputs {
                let sl = u.lit(f, inp);
                let val = u.sat.value(sl);
                row.push(val);
                // Block this exact input assignment across frames 0..=depth.
                block_clause.push(if val { -sl } else { sl });
            }
            inputs.push(row);
        }

        let trace = Trace { init, inputs };
        if certify::replay_unsafe(g, depth, &trace).is_ok() {
            traces.push(trace);
        }
        if block_clause.is_empty() {
            break;
        }
        u.sat.add_clause(&block_clause);
    }

    let proposals = extract_common_violations(g, &traces);
    let report = CexClusterReport {
        cex_depth: Some(depth),
        sampled_cex: traces.len(),
        proposals,
        auto_applied: false,
    };
    Ok((report, traces))
}

fn input_name(g: &Aig, idx: usize) -> String {
    let v = var(g.inputs[idx]);
    g.names
        .get(&v)
        .cloned()
        .unwrap_or_else(|| format!("in_{idx}"))
}

fn fmt_lit(name: &str, val: bool) -> String {
    if val {
        name.to_string()
    } else {
        format!("!{name}")
    }
}

/// Extract interface input events (single-input or same-cycle input pairs)
/// occurring in every (or most) sampled CEX traces, and propose their negation
/// as candidate missing `assume` clauses.
fn extract_common_violations(g: &Aig, traces: &[Trace]) -> Vec<ProposedAssume> {
    let total = traces.len();
    if total == 0 || g.inputs.is_empty() {
        return Vec::new();
    }
    let n_in = g.inputs.len().min(32);
    let names: Vec<String> = (0..n_in).map(|i| input_name(g, i)).collect();
    let mut proposals = Vec::new();

    // 1. Single-input violations: `in[i] == val` occurs in every CEX trace
    //    while `!val` does not occur in every CEX trace.
    for i in 0..n_in {
        for val in [true, false] {
            let support = traces
                .iter()
                .filter(|t| t.inputs.iter().any(|frame| frame[i] == val))
                .count();
            let opposite_support = traces
                .iter()
                .filter(|t| t.inputs.iter().any(|frame| frame[i] == !val))
                .count();
            if support == total && opposite_support < total {
                let expr = if val {
                    format!("!{}", names[i])
                } else {
                    names[i].clone()
                };
                proposals.push(ProposedAssume {
                    expression: expr,
                    support_count: support,
                    total_cex: total,
                    arity: 1,
                    input_indices: vec![i],
                });
            }
        }
    }

    // 2. Pairwise same-cycle interface violations: `(in[i] == vi && in[j] == vj)`
    //    occurs in every CEX trace. Include any signal that reaches at least one
    //    polarity in every trace (`t_sup == total || f_sup == total`), so signals
    //    that toggle across cycles (`t_sup == total && f_sup == total`) are still
    //    checked for pairwise handshake violations.
    let active_inputs: Vec<usize> = (0..n_in)
        .filter(|&i| {
            let t_sup = traces
                .iter()
                .filter(|t| t.inputs.iter().any(|f| f[i]))
                .count();
            let f_sup = traces
                .iter()
                .filter(|t| t.inputs.iter().any(|f| !f[i]))
                .count();
            t_sup == total || f_sup == total
        })
        .collect();

    for ai in 0..active_inputs.len() {
        for aj in (ai + 1)..active_inputs.len() {
            let i = active_inputs[ai];
            let j = active_inputs[aj];
            for (vi, vj) in [(true, false), (false, true), (true, true), (false, false)] {
                let support = traces
                    .iter()
                    .filter(|t| t.inputs.iter().any(|f| f[i] == vi && f[j] == vj))
                    .count();
                if support == total {
                    // Reject pairs where flipping either coordinate alone is also universal
                    // (indicating one signal is unconstrained noise independent of the other).
                    let flip_j_universal = traces
                        .iter()
                        .all(|t| t.inputs.iter().any(|f| f[i] == vi && f[j] == !vj));
                    let flip_i_universal = traces
                        .iter()
                        .all(|t| t.inputs.iter().any(|f| f[i] == !vi && f[j] == vj));
                    if !flip_j_universal && !flip_i_universal {
                        let expr = format!(
                            "!({} && {})",
                            fmt_lit(&names[i], vi),
                            fmt_lit(&names[j], vj)
                        );
                        proposals.push(ProposedAssume {
                            expression: expr,
                            support_count: support,
                            total_cex: total,
                            arity: 2,
                            input_indices: vec![i, j],
                        });
                    }
                }
            }
        }
    }

    // Rank pairwise (less over-constraining) violations alongside single-input
    // triggers by support count, preferring specific handshake pairs when tied.
    proposals.sort_by(|a, b| {
        b.support_count
            .cmp(&a.support_count)
            .then_with(|| b.arity.cmp(&a.arity))
            .then_with(|| a.expression.cmp(&b.expression))
    });
    proposals
}
