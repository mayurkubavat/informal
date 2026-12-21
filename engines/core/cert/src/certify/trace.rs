//! Independent UNSAFE counterexample search and un-preprocessed AIG replay.

use super::{cone, Enc};
use informal_aig::{is_neg, var, Aig, Init, Lit, Node};
use informal_sat::{Answer, Sat};
use std::collections::HashMap;

/// Check an UNSAFE verdict at `depth` on `g` as loaded: find a trace
/// with this file's own encoding (initial states, constraints in every
/// frame, some bad output in frame `depth`), then simulate the solver's
/// inputs and free initial values through the AIG and confirm the bad
/// output. Engines and preprocessing are not trusted: a merge or encoding
/// bug that invents a counterexample makes this fail.
pub fn check_unsafe(
    g: &Aig,
    depth: usize,
    new_sat: &dyn Fn() -> Box<dyn Sat>,
    stop: &dyn Fn() -> bool,
) -> Result<(), String> {
    find_unsafe(g, depth, new_sat, stop).map(|_| ())
}

/// [`check_unsafe`], returning the trace it found and replayed.
pub fn find_unsafe(
    g: &Aig,
    depth: usize,
    new_sat: &dyn Fn() -> Box<dyn Sat>,
    stop: &dyn Fn() -> bool,
) -> Result<Trace, String> {
    let cone = cone(g, &[]);
    let mut e = Enc::new(new_sat());
    let mut frames = vec![e.frame(g, &cone, None)];
    e.init(g, &cone, &frames[0]);
    for k in 0..=depth {
        if stop() {
            return Err("unsafe check stopped".into());
        }
        if k > 0 {
            let f = e.step(g, &cone, &frames[k - 1]);
            frames.push(f);
        }
        e.constraints(g, &frames[k]);
    }
    let bad = e.any_bad(g, &frames[depth]);
    match e.sat.solve(&[bad]) {
        Answer::Sat => {}
        Answer::Unsat => return Err(format!("unsafe fails: no counterexample of depth {depth}")),
        Answer::Unknown => return Err("unsafe check stopped".into()),
    }
    // Simulate the model's inputs and free initial values.
    let val = |e: &Enc, x: i32| -> bool {
        match x {
            0 | -1 => false,
            1 => true,
            x => e.sat.value(x),
        }
    };
    let trace = Trace {
        init: g
            .latches
            .iter()
            .map(|l| cone[var(l.lit) as usize] && val(&e, frames[0].0[var(l.lit) as usize]))
            .collect(),
        inputs: frames
            .iter()
            .map(|f| {
                g.inputs
                    .iter()
                    .map(|&i| cone[var(i) as usize] && val(&e, f.0[var(i) as usize]))
                    .collect()
            })
            .collect(),
    };
    replay_unsafe(g, depth, &trace)?;
    Ok(trace)
}

/// A counterexample on the model as loaded: the value of every latch in
/// the initial state (used only for latches whose init is not constant)
/// and of every input in each frame, by index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trace {
    /// Initial latch values (length `g.latches.len()`).
    pub init: Vec<bool>,
    /// Per-frame primary input values (`inputs[k].len() == g.inputs.len()`).
    pub inputs: Vec<Vec<bool>>,
}

/// Simulate `trace` through `g` for frames 0..=depth: initial values and
/// constraints must hold, and some bad output in frame `depth`.
pub fn replay_unsafe(g: &Aig, depth: usize, trace: &Trace) -> Result<(), String> {
    replay_unsafe_bad(g, depth, trace).map(|_| ())
}

/// [`replay_unsafe`], returning the index of the first bad output that is
/// true in frame `depth`.
pub fn replay_unsafe_bad(g: &Aig, depth: usize, trace: &Trace) -> Result<usize, String> {
    if trace.inputs.len() <= depth || trace.init.len() != g.latches.len() {
        return Err("unsafe fails: trace has the wrong shape".into());
    }
    for (k, step) in trace.inputs[..=depth].iter().enumerate() {
        if step.len() != g.inputs.len() {
            return Err(format!(
                "unsafe fails: frame {k} has {} inputs, expected {}",
                step.len(),
                g.inputs.len()
            ));
        }
    }
    let index: HashMap<u32, usize> = g
        .latches
        .iter()
        .enumerate()
        .map(|(i, l)| (var(l.lit), i))
        .collect();
    let input_ix: HashMap<u32, usize> = g
        .inputs
        .iter()
        .enumerate()
        .map(|(i, &l)| (var(l), i))
        .collect();
    let mut state: Vec<bool> = g
        .latches
        .iter()
        .zip(&trace.init)
        .map(|(l, &b)| match l.init {
            Init::Zero => false,
            Init::One => true,
            _ => b,
        })
        .collect();
    let mut v = vec![false; g.nodes.len()];
    let lv = |v: &[bool], l: Lit| v[var(l) as usize] ^ is_neg(l);
    let eval = |v: &mut Vec<bool>, state: &[bool], k: usize| {
        for (n, node) in g.nodes.iter().enumerate() {
            v[n] = match *node {
                Node::Const => false,
                Node::Input => trace.inputs[k][input_ix[&(n as u32)]],
                Node::Latch => state[index[&(n as u32)]],
                Node::And(a, b) => lv(v, a) && lv(v, b),
            };
        }
    };
    let expr_count = g
        .latches
        .iter()
        .filter(|l| matches!(l.init, Init::Expr(_)))
        .count();
    for k in 0..=depth {
        eval(&mut v, &state, k);
        if k == 0 && expr_count > 0 {
            // Inits given by an expression (Btor2) are whatever it says in
            // frame 0; iterate to fixpoint for chained Init::Expr latches.
            for _ in 0..expr_count {
                let mut changed = false;
                for (i, l) in g.latches.iter().enumerate() {
                    if let Init::Expr(x) = l.init {
                        let val = lv(&v, x);
                        if state[i] != val {
                            state[i] = val;
                            changed = true;
                        }
                    }
                }
                if !changed {
                    break;
                }
                eval(&mut v, &state, k);
            }
            for l in &g.latches {
                if let Init::Expr(x) = l.init {
                    if lv(&v, l.lit) != lv(&v, x) {
                        return Err("unsafe fails: trace violates init expression".into());
                    }
                }
            }
        }
        if g.constraints.iter().any(|&c| !lv(&v, c)) {
            return Err(format!(
                "unsafe fails: trace breaks a constraint in frame {k}"
            ));
        }
        if k == depth {
            break;
        }
        for (i, l) in g.latches.iter().enumerate() {
            state[i] = lv(&v, l.next);
        }
    }
    g.bads
        .iter()
        .position(|&b| lv(&v, b))
        .ok_or_else(|| "unsafe fails: simulated trace does not reach a bad state".into())
}
