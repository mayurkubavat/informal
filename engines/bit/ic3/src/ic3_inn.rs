//! Full-Cone IC3 with Internal Signals (`informal-ic3-inn`, Yu et al. FMCAD'24).
//!
//! Promotes pure-state internal AIG AND nodes (nodes depending only on latches
//! and constants, never on primary inputs) into first-class IC3 state signals
//! inside the same transition-relation CNF template (`v <-> a & b` stays live
//! in `T`, and `next(v) = next(a) & next(b)` is appended to the augmented AIG).
//! During predecessor lifting, higher-topological-level internal signals are
//! assumed before raw latches so the UNSAT core prefers compact internal-signal
//! cubes directly. Any learned invariant over latches + internal AND nodes is
//! lifted back onto the loaded model as a zero-extra-latch combinational DAG
//! and independently verified via [`informal_bmc::certify_circuit_lemmas`].

use informal_aig::{is_neg, var, Aig, Init, Lit, Node, FALSE};
use informal_bmc::{cnf, ic3, seed_from_hub, solver, Prepared};
use informal_engine::{RunContext, Verdict};
use informal_sat::Sat;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

const MAX_INN_SIGNALS: usize = 8_192;
const MAX_INN_MODEL_ANDS: usize = 65_536;

/// Outcome of `IC3-INN` on a prepared AIG.
pub enum InnOutcome {
    /// Proved safe; carries blocked cubes over latches and promoted internal
    /// pure-state AND nodes.
    Safe(Vec<ic3::Cube>),
    /// Found a counterexample at the reported step `depth`.
    Unsafe {
        /// Counterexample depth on the prepared model.
        depth: u32,
    },
    /// Aborted due to timeout, cancellation, memory limit, or unsupported model.
    Aborted(String),
}

/// Run full-cone IC3-INN (internal signals + DynAMic adaptive CTG on `Mini`) on `g`.
pub fn run_ic3_inn(g: &Prepared, ctx: &RunContext) -> InnOutcome {
    if g.latches.iter().any(|l| matches!(l.init, Init::Expr(_))) {
        return InnOutcome::Aborted("latch inits that are not constants".into());
    }
    if g.num_ands() > MAX_INN_MODEL_ANDS {
        return InnOutcome::Aborted("model too large for internal-signal promotion".into());
    }
    if ctx.should_stop() {
        return InnOutcome::Aborted(ctx.stop_reason().into());
    }

    let (hub, from_hub) = seed_from_hub(g, ctx, "informal-ic3-inn");
    let max_inn: usize = std::env::var("INFORMAL_INN_MAX")
        .ok()
        .and_then(|x| x.parse().ok())
        .unwrap_or(MAX_INN_SIGNALS);
    let (aug, inn_signals, extra_frozen) = build_inn_model(g, max_inn);
    if ctx.should_stop() {
        return InnOutcome::Aborted(ctx.stop_reason().into());
    }
    let tpl = Arc::new(cnf::build_with_frozen(&aug, &extra_frozen, &|| {
        ctx.should_stop()
    }));
    if ctx.should_stop() {
        return InnOutcome::Aborted(ctx.stop_reason().into());
    }
    let use_cadical = std::env::var_os("INFORMAL_INN_CADICAL").is_some();
    let seed: u64 = std::env::var("INFORMAL_IC3_SEED")
        .ok()
        .and_then(|x| x.parse().ok())
        .unwrap_or(4);
    let c = ctx.clone();
    let make = move || -> Box<dyn Sat> {
        if use_cadical {
            return solver(&c);
        }
        let mut s = informal_sat::Mini::with_seed(seed);
        let (cancel, deadline) = (c.cancel.clone(), c.deadline);
        s.set_terminate(Box::new(move || {
            cancel.is_cancelled()
                || Instant::now() >= deadline
                || informal_engine::memory::exceeded()
        }));
        Box::new(s)
    };
    let d = ic3::Config::default();
    let dyn_ctg = std::env::var("INFORMAL_IC3_DYNAMIC_CTG").map_or(true, |v| v != "0");
    let cfg = ic3::Config {
        activity_order: !d.dynamic_order,
        dynamic_ctg: dyn_ctg,
        derive: false,
        houdini_every: 0,
        houdini_grow: false,
        cti_mine: false,
        coupled_push: false,
        ..d
    };
    let n_inn = inn_signals.len();
    let Some(mut ic3) =
        ic3::Ic3::with_internal_signals_until(&aug, tpl, inn_signals, Box::new(make), cfg, &|| {
            ctx.should_stop()
        })
    else {
        let reason = if ctx.should_stop() {
            ctx.stop_reason()
        } else {
            "ic3-inn init failed"
        };
        return InnOutcome::Aborted(reason.into());
    };
    if !from_hub.is_empty() {
        ic3.assume_invariant(from_hub);
    }
    if let Some(h) = hub {
        ic3.attach_hub(h);
    }
    let v = ic3.check(ctx);
    if std::env::var_os("INFORMAL_IC3_STATS").is_some() {
        eprintln!(
            "informal-ic3-inn: {} internal signals, frames {} lemmas {} queries {} ({:.2} s) lift {:.2} s ({} fallbacks) frames={:?}",
            n_inn,
            ic3.depth(),
            ic3.stats_lemmas,
            ic3.stats_queries,
            ic3.stats_query_time.as_secs_f64(),
            ic3.stats_lift_time.as_secs_f64(),
            ic3.stats_lift_fallbacks,
            ic3.frame_sizes()
        );
    }
    match v {
        Verdict::Safe => match ic3.invariant() {
            Some(inn_lemmas) => InnOutcome::Safe(inn_lemmas),
            None => InnOutcome::Aborted("missing ic3-inn invariant".into()),
        },
        Verdict::Unsafe { depth: Some(d) } => InnOutcome::Unsafe { depth: d },
        _ => InnOutcome::Aborted(ctx.stop_reason().into()),
    }
}

type InnSignal = (u32, Lit, Option<bool>);
type InnModel = (Aig, Vec<InnSignal>, Vec<u32>);

/// Build an augmented AIG `aug` keeping `g.nodes[0..g.nodes.len()]` identical
/// and appending next-state AND gates `next(v)` for up to `max_inn` pure-state
/// internal AND nodes `v` of `g`. Returns `(aug, inn_signals, extra_frozen)`.
fn build_inn_model(g: &Aig, max_inn: usize) -> InnModel {
    let n = g.nodes.len();
    let mut latch_idx = vec![None; n];
    for (li, l) in g.latches.iter().enumerate() {
        latch_idx[var(l.lit) as usize] = Some(li);
    }

    let mut pure_state = vec![false; n];
    let mut init_val: Vec<Option<bool>> = vec![None; n];
    let mut fanout = vec![0u32; n];

    for (v, node) in g.nodes.iter().enumerate() {
        match *node {
            Node::Const => {
                pure_state[v] = true;
                init_val[v] = Some(false);
            }
            Node::Input => {
                pure_state[v] = false;
            }
            Node::Latch => {
                pure_state[v] = true;
                let li = latch_idx[v].expect("latch idx");
                init_val[v] = match g.latches[li].init {
                    Init::Zero => Some(false),
                    Init::One => Some(true),
                    Init::Free | Init::Expr(_) => None,
                };
            }
            Node::And(a, b) => {
                let va = var(a) as usize;
                let vb = var(b) as usize;
                fanout[va] += 1;
                fanout[vb] += 1;
                if pure_state[va] && pure_state[vb] {
                    pure_state[v] = true;
                    let ia = init_val[va].map(|x| x ^ is_neg(a));
                    let ib = init_val[vb].map(|x| x ^ is_neg(b));
                    init_val[v] = match (ia, ib) {
                        (Some(false), _) | (_, Some(false)) => Some(false),
                        (Some(true), Some(true)) => Some(true),
                        _ => None,
                    };
                }
            }
        }
    }

    let mut cands: Vec<usize> = (0..n)
        .filter(|&v| matches!(g.nodes[v], Node::And(..)) && pure_state[v])
        .collect();
    if cands.len() > max_inn {
        for &r in g.bads.iter().chain(&g.constraints) {
            fanout[var(r) as usize] = fanout[var(r) as usize].saturating_add(4);
        }
        for l in &g.latches {
            fanout[var(l.next) as usize] = fanout[var(l.next) as usize].saturating_add(2);
        }
        cands.sort_by(|&a, &b| fanout[b].cmp(&fanout[a]).then_with(|| a.cmp(&b)));
        cands.truncate(max_inn);
        cands.sort_unstable();
    }

    if cands.is_empty() {
        return (g.clone(), Vec::new(), Vec::new());
    }

    let mut aug = g.clone();
    let mut next_memo: HashMap<usize, Lit> = HashMap::with_capacity(cands.len());
    let mut inn_signals = Vec::with_capacity(cands.len());
    let mut extra_frozen = Vec::with_capacity(2 * cands.len());

    for v in cands {
        let v_next = eval_cone_at_next(g, &mut aug, &latch_idx, v, &mut next_memo);
        inn_signals.push((v as u32, v_next, init_val[v]));
        extra_frozen.push(v as u32);
        extra_frozen.push(var(v_next));
    }
    extra_frozen.sort_unstable();
    extra_frozen.dedup();

    (aug, inn_signals, extra_frozen)
}

/// Iteratively build the next-state cone of pure-state node `root` in `aug`.
///
/// Uses an explicit post-order stack so deep combinational AND chains never
/// overflow the call stack.
fn eval_cone_at_next(
    g: &Aig,
    aug: &mut Aig,
    latch_idx: &[Option<usize>],
    root: usize,
    memo: &mut HashMap<usize, Lit>,
) -> Lit {
    if let Some(&l) = memo.get(&root) {
        return l;
    }
    let mut stack: Vec<(usize, bool)> = vec![(root, false)];
    while let Some((v, expanded)) = stack.pop() {
        if memo.contains_key(&v) {
            continue;
        }
        match g.nodes[v] {
            Node::Const => {
                memo.insert(v, FALSE);
            }
            Node::Input => unreachable!("pure_state node cannot depend on inputs"),
            Node::Latch => {
                let li = latch_idx[v].expect("latch idx");
                memo.insert(v, g.latches[li].next);
            }
            Node::And(a, b) => {
                let va = var(a) as usize;
                let vb = var(b) as usize;
                if expanded {
                    let ma = memo[&va] ^ (a & 1);
                    let mb = memo[&vb] ^ (b & 1);
                    let res = aug.and(ma, mb);
                    memo.insert(v, res);
                } else {
                    stack.push((v, true));
                    if !memo.contains_key(&vb) {
                        stack.push((vb, false));
                    }
                    if !memo.contains_key(&va) {
                        stack.push((va, false));
                    }
                }
            }
        }
    }
    memo[&root]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eval_cone_at_next_handles_deep_chain_without_stack_overflow() {
        let mut g = Aig::new();
        let a = g.latch(Init::Zero);
        let b = g.latch(Init::One);
        g.set_next(a, b);
        g.set_next(b, a);
        let mut cur = a;
        for i in 0..20_000usize {
            let other = if i % 2 == 0 { b } else { informal_aig::neg(a) };
            cur = g.and(cur, other);
        }
        g.bads.push(cur);

        let mut aug = g.clone();
        let mut latch_idx = vec![None; g.nodes.len()];
        for (li, l) in g.latches.iter().enumerate() {
            latch_idx[var(l.lit) as usize] = Some(li);
        }
        let mut memo = HashMap::new();
        let nxt = eval_cone_at_next(&g, &mut aug, &latch_idx, var(cur) as usize, &mut memo);
        assert!((var(nxt) as usize) < aug.nodes.len());
    }
}
