//! Certificates as files that outside checkers read (decision D18).
//!
//! - **UNSAFE:** the counterexample in the AIGER witness format, checked by
//!   `aigsim` (AIGER tools).
//! - **SAFE:** a witness circuit in AIGER, checked by Certifaiger: the
//!   model with one new bad output, `P'`, such that `P'` holds in the
//!   initial states, is kept by every step, and implies the model's
//!   property. Certifaiger turns those three claims into SAT problems of
//!   its own and gives them to a SAT solver.
//!
//! [`crate::certify`] checks the same facts inside the tool, with its own
//! encoding; this module only writes them down. Three kinds of proof
//! become witness circuits ([`witness_circuit`]):
//!
//! - an inductive invariant (IC3): `P'` is "not bad, and the invariant";
//! - k-induction without the simple-path condition: the circuit also
//!   remembers the last `k - 1` states and inputs, and `P'` says that what
//!   it remembers is a path of good states, which starts in an initial
//!   state while it is shorter than `k`. Its inductive step is then the
//!   base and the step of the k-induction proof in one;
//! - a two-step invariant (IC3 on a clock-folded model): the circuit
//!   remembers one state and a bit that says whether the step count is odd;
//!   `P'` is the invariant on even steps, and on odd steps that the
//!   remembered state satisfied it and led here.
//!
//! A witness circuit holds only the part of the model the proof is about:
//! the cone of the bad outputs, the constraints and the invariant's
//! latches. On the CPU models of HWMCC'24, where one file carries one
//! property of hundreds, that is a small part, and Certifaiger compares
//! the two circuits latch by latch. That part is copied gate for gate, its
//! inputs and latches come first, and the symbol table maps each to its
//! literal in the model, which is how Certifaiger knows what is shared.
//!
//! A Btor2 model is checked at bit level: the bit-blasted model is written
//! next to its witness circuit, and the checker confirms the verdict for
//! that file. The bit-blaster stays trusted there (and liveness to safety,
//! when the model has a justice property).

use crate::certify::{self, Trace};
use anyhow::{bail, Context};
use informal_aig::{aiger, neg, var, Aig, Init, Lit, Node, FALSE, TRUE};
use informal_engine::{Certificate, Verdict};
use std::path::{Path, PathBuf};

/// `m`'s literal for the literal `l` of the model it was copied from.
fn at(m: &[Lit], l: Lit) -> Lit {
    m[var(l) as usize] ^ (l & 1)
}

fn or(w: &mut Aig, a: Lit, b: Lit) -> Lit {
    w.or(a, b)
}

fn same(w: &mut Aig, a: Lit, b: Lit) -> Lit {
    neg(w.xor(a, b))
}

fn mux(w: &mut Aig, sel: Lit, when_true: Lit, when_false: Lit) -> Lit {
    let t = w.and(sel, when_true);
    let f = w.and(neg(sel), when_false);
    or(w, t, f)
}

/// Every latch of `g` in `cone` has the same value in `a` and `b`.
fn latches_same(w: &mut Aig, g: &Aig, cone: &[bool], a: &[Lit], b: &[Lit]) -> Lit {
    let mut all = TRUE;
    for l in g.latches.iter().filter(|l| cone[var(l.lit) as usize]) {
        let eq = same(w, at(a, l.lit), at(b, l.lit));
        all = w.and(all, eq);
    }
    all
}

/// Some latch of `g` in `cone` differs between `a` and `b`.
fn latches_differ(w: &mut Aig, g: &Aig, cone: &[bool], a: &[Lit], b: &[Lit]) -> Lit {
    neg(latches_same(w, g, cone, a, b))
}

/// Every latch of `g` in `cone` stays unchanged in the next step of `m`.
fn stutters(w: &mut Aig, g: &Aig, cone: &[bool], m: &[Lit]) -> Lit {
    let mut all = TRUE;
    for l in g.latches.iter().filter(|l| cone[var(l.lit) as usize]) {
        let eq = same(w, at(m, l.lit), at(m, l.next));
        all = w.and(all, eq);
    }
    all
}

/// Every latch of `g` in `cone` in the next step of `m` equals its value in `target`.
fn next_equals_latches(w: &mut Aig, g: &Aig, cone: &[bool], m: &[Lit], target: &[Lit]) -> Lit {
    let mut all = TRUE;
    for l in g.latches.iter().filter(|l| cone[var(l.lit) as usize]) {
        let eq = same(w, at(m, l.next), at(target, l.lit));
        all = w.and(all, eq);
    }
    all
}

/// Latches of `w` that hold `leaf` when `hold` is false, and keep their own
/// value when `hold` is true (stutter-gated memory of inputs and latches in `cone`).
fn remember_if(w: &mut Aig, g: &Aig, cone: &[bool], hold: Lit, leaf: &[Lit]) -> Vec<Lit> {
    let mut held = vec![FALSE; g.nodes.len()];
    for (v, n) in g.nodes.iter().enumerate() {
        if cone[v] && matches!(n, Node::Input | Node::Latch) {
            let h = w.latch(Init::Zero);
            let nxt = mux(w, hold, h, leaf[v]);
            w.latches.last_mut().expect("just added").next = nxt;
            held[v] = h;
        }
    }
    held
}

/// A new latch of `w` that starts at 0 and takes `next`.
fn latch(w: &mut Aig, next: Lit) -> Lit {
    let l = w.latch(Init::Zero);
    w.latches.last_mut().expect("just added").next = next;
    l
}

/// Latches of `w` that hold the values `leaf` (by variable of `g`: its
/// inputs and latches in `cone`) had one step earlier.
fn remember(w: &mut Aig, g: &Aig, cone: &[bool], leaf: &[Lit]) -> Vec<Lit> {
    let mut held = vec![FALSE; g.nodes.len()];
    for (v, n) in g.nodes.iter().enumerate() {
        if cone[v] && matches!(n, Node::Input | Node::Latch) {
            held[v] = latch(w, leaf[v]);
        }
    }
    held
}

/// A copy of `g`'s logic in `w` (the nodes in `cone`) over other inputs
/// and latches: `leaf` by variable of `g`. Returns `w`'s literal for each
/// variable of `g`.
fn copy(w: &mut Aig, g: &Aig, cone: &[bool], leaf: &[Lit]) -> Vec<Lit> {
    let mut m = vec![FALSE; g.nodes.len()];
    for (v, n) in g.nodes.iter().enumerate() {
        if !cone[v] {
            continue;
        }
        m[v] = match *n {
            Node::Const => FALSE,
            Node::Input | Node::Latch => leaf[v],
            Node::And(a, b) => {
                let (x, y) = (at(&m, a), at(&m, b));
                w.and(x, y)
            }
        };
    }
    m
}

/// No bad output of `g` is true, in the copy `m`.
fn good(w: &mut Aig, g: &Aig, m: &[Lit]) -> Lit {
    let bads: Vec<Lit> = g.bads.iter().map(|&b| at(m, b)).collect();
    neg(w.or_all(&bads))
}

/// Every constraint of `g` holds, in the copy `m`.
fn constrained(w: &mut Aig, g: &Aig, m: &[Lit]) -> Lit {
    let cs: Vec<Lit> = g.constraints.iter().map(|&c| at(m, c)).collect();
    w.and_all(&cs)
}

/// Every clause holds, in the copy `m`.
fn holds(w: &mut Aig, clauses: &[Vec<Lit>], m: &[Lit]) -> Lit {
    let mut all = TRUE;
    for c in clauses {
        let lits: Vec<Lit> = c.iter().map(|&l| at(m, l)).collect();
        let x = w.or_all(&lits);
        all = w.and(all, x);
    }
    all
}

/// The copy `m` is an initial state of `g` (latches in `cone`).
fn initial(w: &mut Aig, g: &Aig, cone: &[bool], m: &[Lit]) -> Lit {
    let mut all = TRUE;
    for l in g.latches.iter().filter(|l| cone[var(l.lit) as usize]) {
        let x = at(m, l.lit);
        let ok = match l.init {
            Init::Zero => neg(x),
            Init::One => x,
            Init::Free => continue,
            Init::Expr(e) => same(w, x, at(m, e)),
        };
        all = w.and(all, ok);
    }
    all
}

/// One step of `g` leads from the copy `from` to the latches of `to`.
fn steps(w: &mut Aig, g: &Aig, cone: &[bool], from: &[Lit], to: &[Lit]) -> Lit {
    let mut all = TRUE;
    for l in g.latches.iter().filter(|l| cone[var(l.lit) as usize]) {
        let eq = same(w, at(to, l.lit), at(from, l.next));
        all = w.and(all, eq);
    }
    all
}

/// The clauses as they are, after checking that they only name latches.
fn latch_clauses(g: &Aig, clauses: &[Vec<Lit>]) -> Result<(), String> {
    for &l in clauses.iter().flatten() {
        if !g.is_latch(l) {
            return Err(format!(
                "certificate literal {l} is not a latch of the model"
            ));
        }
    }
    Ok(())
}

/// A witness circuit and what it shares with the model: the model's
/// literals for the circuit's first inputs and first latches, in order.
#[derive(Debug, Clone)]
pub struct Witness {
    pub circuit: Aig,
    pub inputs: Vec<Lit>,
    pub latches: Vec<Lit>,
}

/// The cone of the model, copied gate for gate, ready to get more latches
/// and its new bad output: the cone's inputs and latches in the model's
/// order, the constraints, no bad output yet. Also the circuit's literal
/// for each variable of `g` in the cone.
fn base(g: &Aig, cone: &[bool]) -> (Witness, Vec<Lit>) {
    let mut w = Aig::new();
    let mut now = vec![FALSE; g.nodes.len()];
    let in_cone = |l: Lit| cone[var(l) as usize];
    let inputs: Vec<Lit> = g.inputs.iter().copied().filter(|&i| in_cone(i)).collect();
    for &i in &inputs {
        now[var(i) as usize] = w.input();
    }
    let latches: Vec<Lit> = g
        .latches
        .iter()
        .map(|l| l.lit)
        .filter(|&l| in_cone(l))
        .collect();
    for &l in &latches {
        now[var(l) as usize] = w.latch(Init::Free);
    }
    for (v, n) in g.nodes.iter().enumerate() {
        if let (true, Node::And(a, b)) = (cone[v], *n) {
            now[v] = w.raw_and(at(&now, a), at(&now, b));
        }
    }
    for (k, l) in g.latches.iter().filter(|l| in_cone(l.lit)).enumerate() {
        w.latches[k].next = at(&now, l.next);
        w.latches[k].init = match l.init {
            Init::Expr(e) => Init::Expr(at(&now, e)),
            other => other,
        };
    }
    w.constraints = g.constraints.iter().map(|&c| at(&now, c)).collect();
    (
        Witness {
            circuit: w,
            inputs,
            latches,
        },
        now,
    )
}

/// The witness circuit of a k-induction proof at depth `k` (`k` good
/// states in a row that satisfy `clauses`, an inductive invariant, are
/// followed by a good state; no bad state within fewer than `k` steps).
/// `k = 1` with clauses that exclude the bad states is a plain inductive
/// invariant.
fn kind_circuit(g: &Aig, clauses: &[Vec<Lit>], k: usize) -> Result<Witness, String> {
    if k == 0 {
        return Err("k-induction at depth 0".into());
    }
    history_circuit(g, clauses, k, false)
}

/// The witness circuit of a k-induction proof made on the clock-folded
/// model at depth `k` ([`certify::check_kind_folded`]; `clauses` with the
/// fold's `ok` already replaced by true). It keeps `2k + 2` loaded states:
/// on an even step the last `2k + 1` of them are the step condition's
/// path, on an odd step all of them, and before that the base applies.
fn two_step_kind_circuit(g: &Aig, clauses: &[Vec<Lit>], k: usize) -> Result<Witness, String> {
    if k == 0 {
        return Err("k-induction at depth 0".into());
    }
    history_circuit(g, clauses, 2 * k + 2, true)
}

/// A witness circuit that keeps the last `n` states of the model (the
/// present one included) and says, in `P'`: the present state is good,
/// and meets the clauses; every remembered state is good, met the
/// constraints and the clauses, and led to the state after it; and while
/// fewer than `n` states are remembered, the oldest is an initial state.
/// With `two_step`, a latch counts the steps modulo 2 and the clauses are
/// only asked of the states on even steps (a two-step invariant); the
/// oldest state, while it is the initial one, is on step 0.
fn history_circuit(
    g: &Aig,
    clauses: &[Vec<Lit>],
    n: usize,
    two_step: bool,
) -> Result<Witness, String> {
    latch_clauses(g, clauses)?;
    let cone = certify::cone(g, clauses);
    let (mut out, now) = base(g, &cone);
    let w = &mut out.circuit;
    let odd = if two_step {
        let odd = w.latch(Init::Zero);
        w.latches.last_mut().expect("just added").next = neg(odd);
        Some(odd)
    } else {
        None
    };
    // States 0 (now) to n - 1 (the oldest remembered), with whether each
    // is there yet.
    let mut leaf = vec![now.clone()];
    let mut state = vec![now];
    let mut valid = vec![TRUE];
    for i in 1..n {
        valid.push(latch(w, valid[i - 1]));
        let held = remember(w, g, &cone, &leaf[i - 1]);
        state.push(copy(w, g, &cone, &held));
        leaf.push(held);
    }
    // The clauses where they are asked for: on every state, or on the
    // states of even steps (state i is i steps back).
    let invariant = |w: &mut Aig, i: usize, m: &[Lit]| {
        let x = holds(w, clauses, m);
        match odd {
            None => x,
            Some(odd) => or(w, if i.is_multiple_of(2) { odd } else { neg(odd) }, x),
        }
    };
    let mut p = good(w, g, &state[0]);
    let inv = invariant(w, 0, &state[0]);
    p = w.and(p, inv);
    for i in 1..n {
        // A remembered state is good, meets the constraints and the
        // invariant, and leads to the one after it.
        let mut body = steps(w, g, &cone, &state[i], &state[i - 1]);
        for x in [
            good(w, g, &state[i]),
            constrained(w, g, &state[i]),
            invariant(w, i, &state[i]),
        ] {
            body = w.and(body, x);
        }
        let x = or(w, neg(valid[i]), body);
        p = w.and(p, x);
        if i + 1 < n {
            let x = or(w, neg(valid[i + 1]), valid[i]);
            p = w.and(p, x);
        }
    }
    for i in 0..n - 1 {
        // While fewer than n states are remembered, the oldest is initial,
        // and (counting steps) step 0, an even one.
        let oldest = w.and(valid[i], neg(valid[i + 1]));
        let mut init = initial(w, g, &cone, &state[i]);
        if let Some(odd) = odd {
            let even = if i.is_multiple_of(2) { neg(odd) } else { odd };
            init = w.and(init, even);
        }
        let x = or(w, neg(oldest), init);
        p = w.and(p, x);
    }
    w.bads = vec![neg(p)];
    Ok(out)
}

/// The witness circuit of a two-step invariant ([`certify::check_folded`];
/// `clauses` with the fold's `ok` already replaced by true).
fn two_step_circuit(g: &Aig, clauses: &[Vec<Lit>]) -> Result<Witness, String> {
    latch_clauses(g, clauses)?;
    let cone = certify::cone(g, clauses);
    let (mut out, ident) = base(g, &cone);
    let w = &mut out.circuit;
    let odd = w.latch(Init::Zero);
    w.latches.last_mut().expect("just added").next = neg(odd);
    let held = remember(w, g, &cone, &ident);
    let before = copy(w, g, &cone, &held);
    let mut p = good(w, g, &ident);
    let inv = holds(w, clauses, &ident);
    let even = or(w, odd, inv);
    p = w.and(p, even);
    let mut body = steps(w, g, &cone, &before, &ident);
    for x in [constrained(w, g, &before), holds(w, clauses, &before)] {
        body = w.and(body, x);
    }
    let x = or(w, neg(odd), body);
    p = w.and(p, x);
    w.bads = vec![neg(p)];
    Ok(out)
}

/// Stutter-collapsed witness circuit for a `k = 1` simple-path k-induction
/// proof (`simple_path: true`).
///
/// At `k = 1`, the only repeated-state cycle is a self-loop (`s' == s`, which
/// matters when `Bad(s, i)` depends on primary inputs). The auxiliary memory
/// holds the most recent *distinct* predecessor `(prev_s, prev_i)` and freezes
/// whenever `s' == s`. Before the first state change (`has_prev == 0`), the
/// current state is still an initial state (covered by the `k = 1` base);
/// afterward (`has_prev == 1`), `prev_s != s` steps to `s` through a good,
/// constrained state meeting `clauses`, so every input on `s` is good by the
/// `k = 1` simple-path step condition.
fn stutter_kind_circuit(g: &Aig, clauses: &[Vec<Lit>]) -> Result<Witness, String> {
    latch_clauses(g, clauses)?;
    let cone = certify::cone(g, clauses);
    if g.latches
        .iter()
        .any(|l| cone[var(l.lit) as usize] && matches!(l.init, Init::Expr(_)))
    {
        return Err(
            "the k-induction proof needs the simple-path condition on expression-initialized latches, \
             which has no witness circuit yet"
                .into(),
        );
    }
    let (mut out, now) = base(g, &cone);
    let w = &mut out.circuit;
    let stutter = stutters(w, g, &cone, &now);
    let has_prev = w.latch(Init::Zero);
    let has_prev_next = or(w, has_prev, neg(stutter));
    w.latches.last_mut().expect("just added").next = has_prev_next;
    let held = remember_if(w, g, &cone, stutter, &now);
    let prev = copy(w, g, &cone, &held);

    let mut p = good(w, g, &now);
    let inv_now = holds(w, clauses, &now);
    p = w.and(p, inv_now);
    let init_now = initial(w, g, &cone, &now);
    let at_init = or(w, has_prev, init_now);
    p = w.and(p, at_init);
    let mut body = latches_differ(w, g, &cone, &prev, &now);
    for x in [
        steps(w, g, &cone, &prev, &now),
        good(w, g, &prev),
        constrained(w, g, &prev),
        holds(w, clauses, &prev),
    ] {
        body = w.and(body, x);
    }
    let moved = or(w, neg(has_prev), body);
    p = w.and(p, moved);
    w.bads = vec![neg(p)];
    Ok(out)
}

/// Stutter-collapsed witness circuit for a `k = 1` simple-path clock-folded
/// k-induction proof ([`certify::check_kind_folded`]).
///
/// Tracks step parity `odd`, the current even state `cur_e`, and the most
/// recent *distinct* even/odd predecessor pair `(hist_e, hist_o)`. On odd-to-even
/// transitions where the next even state equals `cur_e` (a two-step self-loop),
/// `(has_prev, hist_e, hist_o)` hold their values; otherwise they shift to
/// `(1, cur_e, now)`.
fn stutter_two_step_kind_circuit(g: &Aig, clauses: &[Vec<Lit>]) -> Result<Witness, String> {
    latch_clauses(g, clauses)?;
    let cone = certify::cone(g, clauses);
    if g.latches
        .iter()
        .any(|l| cone[var(l.lit) as usize] && matches!(l.init, Init::Expr(_)))
    {
        return Err(
            "the k-induction proof needs the simple-path condition on expression-initialized latches, \
             which has no witness circuit yet"
                .into(),
        );
    }
    let (mut out, now) = base(g, &cone);
    let w = &mut out.circuit;
    let odd = w.latch(Init::Zero);
    w.latches.last_mut().expect("just added").next = neg(odd);

    // `cur_e` captures `now` on even steps (`odd == 0`) and holds on odd steps (`odd == 1`).
    let cur_e_leaf = remember_if(w, g, &cone, odd, &now);
    let cur_e = copy(w, g, &cone, &cur_e_leaf);

    // On odd steps, check whether the upcoming even state repeats `cur_e`.
    let two_step_stutter = next_equals_latches(w, g, &cone, &now, &cur_e);
    // Hold history on even steps (`!odd`) OR on odd steps that stutter back to `cur_e`.
    let hold_hist = or(w, neg(odd), two_step_stutter);
    let has_prev = w.latch(Init::Zero);
    let has_prev_next = or(w, has_prev, neg(hold_hist));
    w.latches.last_mut().expect("just added").next = has_prev_next;
    let hist_e_leaf = remember_if(w, g, &cone, hold_hist, &cur_e_leaf);
    let hist_o_leaf = remember_if(w, g, &cone, hold_hist, &now);
    let hist_e = copy(w, g, &cone, &hist_e_leaf);
    let hist_o = copy(w, g, &cone, &hist_o_leaf);

    let hist_valid_to = |w: &mut Aig, target: &[Lit]| {
        let mut h = latches_differ(w, g, &cone, &hist_e, target);
        for x in [
            steps(w, g, &cone, &hist_e, &hist_o),
            steps(w, g, &cone, &hist_o, target),
            good(w, g, &hist_e),
            constrained(w, g, &hist_e),
            holds(w, clauses, &hist_e),
            good(w, g, &hist_o),
            constrained(w, g, &hist_o),
        ] {
            h = w.and(h, x);
        }
        h
    };

    // Even-step body (`!odd`): `now` is an even state.
    let mut even_ok = holds(w, clauses, &now);
    let init_even = initial(w, g, &cone, &now);
    let even_init = or(w, has_prev, init_even);
    even_ok = w.and(even_ok, even_init);
    let even_hist = hist_valid_to(w, &now);
    let even_moved = or(w, neg(has_prev), even_hist);
    even_ok = w.and(even_ok, even_moved);

    // Odd-step body (`odd`): `cur_e` led to `now`.
    let mut odd_ok = steps(w, g, &cone, &cur_e, &now);
    for x in [
        good(w, g, &cur_e),
        constrained(w, g, &cur_e),
        holds(w, clauses, &cur_e),
    ] {
        odd_ok = w.and(odd_ok, x);
    }
    let init_cur_e = initial(w, g, &cone, &cur_e);
    let odd_init = or(w, has_prev, init_cur_e);
    odd_ok = w.and(odd_ok, odd_init);
    let odd_hist = hist_valid_to(w, &cur_e);
    let odd_moved = or(w, neg(has_prev), odd_hist);
    odd_ok = w.and(odd_ok, odd_moved);

    let mut p = good(w, g, &now);
    let on_even = or(w, odd, even_ok);
    let on_odd = or(w, neg(odd), odd_ok);
    p = w.and(p, on_even);
    p = w.and(p, on_odd);
    w.bads = vec![neg(p)];
    Ok(out)
}

/// Append pure-state `aux_ands` into `w` over `m` (whose length starts at
/// `g.nodes.len()`), extending `m` so `at(&m, l)` resolves virtual aux literals.
fn eval_aux(w: &mut Aig, m: &mut Vec<Lit>, aux_ands: &[(Lit, Lit)]) {
    m.reserve(aux_ands.len());
    for &(a, b) in aux_ands {
        let (x, y) = (at(m, a), at(m, b));
        let g = w.and(x, y);
        m.push(g);
    }
}

/// Validate that every clause literal is either a latch of `g` or a valid
/// virtual aux variable `g.nodes.len() .. g.nodes.len() + aux_ands.len()`.
fn circuit_clauses(g: &Aig, aux_ands: &[(Lit, Lit)], clauses: &[Vec<Lit>]) -> Result<(), String> {
    certify::validate_aux_ands(g, aux_ands, false)?;
    let limit = g.nodes.len() + aux_ands.len();
    for &l in clauses.iter().flatten() {
        let v = var(l) as usize;
        if v >= limit || (v < g.nodes.len() && !matches!(g.nodes[v], Node::Const | Node::Latch)) {
            return Err(format!(
                "circuit certificate literal {l} is neither a latch nor an aux gate"
            ));
        }
    }
    Ok(())
}

/// Zero-extra-latch (for 1-step) or 2-step witness circuit for an inductive
/// invariant over latches plus pure-state combinational `aux_ands` (IC3-INN).
fn circuit_invariant_witness(
    g: &Aig,
    aux_ands: &[(Lit, Lit)],
    clauses: &[Vec<Lit>],
    two_step: bool,
) -> Result<Witness, String> {
    circuit_clauses(g, aux_ands, clauses)?;
    let cone = certify::cone_with_aux(g, aux_ands, clauses);
    let (mut out, mut ident) = base(g, &cone);
    let w = &mut out.circuit;
    if !two_step {
        eval_aux(w, &mut ident, aux_ands);
        let p = good(w, g, &ident);
        let inv = holds(w, clauses, &ident);
        let p = w.and(p, inv);
        w.bads = vec![neg(p)];
        return Ok(out);
    }
    let odd = w.latch(Init::Zero);
    w.latches.last_mut().expect("just added").next = neg(odd);
    let held = remember(w, g, &cone, &ident);
    let mut before = copy(w, g, &cone, &held);
    eval_aux(w, &mut ident, aux_ands);
    eval_aux(w, &mut before, aux_ands);
    let mut p = good(w, g, &ident);
    let inv = holds(w, clauses, &ident);
    let even = or(w, odd, inv);
    p = w.and(p, even);
    let mut body = steps(w, g, &cone, &before, &ident);
    for x in [constrained(w, g, &before), holds(w, clauses, &before)] {
        body = w.and(body, x);
    }
    let x = or(w, neg(odd), body);
    p = w.and(p, x);
    w.bads = vec![neg(p)];
    Ok(out)
}

/// The witness circuit for a SAFE certificate on the loaded model `g`, or
/// why there is none.
pub fn witness_circuit(g: &Aig, cert: &Certificate) -> Result<Witness, String> {
    match cert {
        Certificate::Invariant { clauses } => kind_circuit(g, clauses, 1),
        Certificate::CircuitInvariant {
            aux_ands,
            clauses,
            two_step,
        } => circuit_invariant_witness(g, aux_ands, clauses, *two_step),
        Certificate::KInduction {
            k: 1,
            clauses,
            simple_path: true,
        } => stutter_kind_circuit(g, clauses),
        Certificate::KInduction {
            simple_path: true, ..
        } => Err("the k-induction proof needs the simple-path condition, \
                  which has no witness circuit yet"
            .into()),
        Certificate::KInduction { k, clauses, .. } => kind_circuit(g, clauses, *k as usize),
        Certificate::TwoStep { clauses } => two_step_circuit(g, clauses),
        Certificate::TwoStepKInduction {
            k: 1,
            clauses,
            simple_path: true,
        } => stutter_two_step_kind_circuit(g, clauses),
        Certificate::TwoStepKInduction {
            simple_path: true, ..
        } => Err("the k-induction proof needs the simple-path condition, \
                  which has no witness circuit yet"
            .into()),
        Certificate::TwoStepKInduction { k, clauses, .. } => {
            two_step_kind_circuit(g, clauses, *k as usize)
        }
        Certificate::Trace { .. } => Err("a trace is not a proof".into()),
    }
}

fn witness_metadata(g: &Aig, w: &Witness, model_name: &str) -> String {
    let mut in_file = std::collections::HashMap::new();
    for (k, &i) in g.inputs.iter().enumerate() {
        in_file.insert(i, 2 * (k + 1));
    }
    for (k, l) in g.latches.iter().enumerate() {
        in_file.insert(l.lit, 2 * (g.inputs.len() + 1 + k));
    }
    let mut text = String::new();
    for (k, l) in w.inputs.iter().enumerate() {
        text += &format!("i{k} = {}\n", in_file[l]);
    }
    for (k, l) in w.latches.iter().enumerate() {
        text += &format!("l{k} = {}\n", in_file[l]);
    }
    text += &format!("c\nWITNESS b0 {model_name}\nwritten by InFormal\n");
    text
}

/// A witness circuit for the model `g` as a binary AIGER file for
/// Certifaiger: the circuit, the model's literal for each shared input and
/// latch in the symbol table (`i0 = 2`), and a comment that names the
/// model. The literals are those of the model's file, where inputs and
/// then latches are numbered from 2 in order: the same as in `g` for a
/// model read from AIGER, not for one bit-blasted from Btor2.
pub fn witness_file(g: &Aig, w: &Witness, model_name: &str) -> Vec<u8> {
    let mut out = aiger::write_binary(&w.circuit);
    out.extend(witness_metadata(g, w, model_name).bytes());
    out
}

/// [`witness_file`] in ASCII AIGER (`.aag`) format, used when the HWMCC
/// `<certificate.unsat>` output path ends in `.aag`.
pub fn witness_file_ascii(g: &Aig, w: &Witness, model_name: &str) -> String {
    let mut out = aiger::write_ascii(&w.circuit);
    out += &witness_metadata(g, w, model_name);
    out
}

fn parse_bits(s: &str, n: usize, what: &str) -> Result<Vec<bool>, String> {
    if s.len() != n || !s.bytes().all(|c| c == b'0' || c == b'1') {
        return Err(format!("trace: {what} is not {n} characters of 0 and 1"));
    }
    Ok(s.bytes().map(|c| c == b'1').collect())
}

/// The trace of a certificate, by latch and input index of `g`.
fn trace_of(g: &Aig, init: &str, inputs: &[String]) -> Result<Trace, String> {
    if inputs.is_empty() {
        return Err("trace: no steps".into());
    }
    Ok(Trace {
        init: parse_bits(init, g.latches.len(), "the initial state")?,
        inputs: inputs
            .iter()
            .map(|f| parse_bits(f, g.inputs.len(), "a step"))
            .collect::<Result<_, _>>()?,
    })
}

/// An UNSAFE certificate as an AIGER witness: `1`, the bad output reached,
/// the initial latch values, the input values of every step, `.`. The
/// trace is replayed on `g` first: one that does not reach a bad state is
/// an error, not a file.
pub fn aiger_witness(g: &Aig, init: &str, inputs: &[String]) -> Result<String, String> {
    if g.latches.iter().any(|l| matches!(l.init, Init::Expr(_))) {
        return Err(
            "an initial value given by an expression cannot be written as an AIGER witness".into(),
        );
    }
    let t = trace_of(g, init, inputs)?;
    let bad = certify::replay_unsafe_bad(g, inputs.len() - 1, &t)?;
    let mut s = format!("1\nb{bad}\n");
    for (l, &v) in g.latches.iter().zip(&t.init) {
        s.push(match l.init {
            Init::Zero => '0',
            Init::One => '1',
            _ if v => '1',
            _ => '0',
        });
    }
    s.push('\n');
    for f in inputs {
        s += f;
        s.push('\n');
    }
    s += ".\n";
    Ok(s)
}

fn msb_bits(bits: &[bool], offset: usize, width: usize) -> String {
    (offset..offset + width)
        .rev()
        .map(|i| if bits[i] { '1' } else { '0' })
        .collect()
}

fn push_btor_assignment(out: &mut String, idx: usize, val: &str, name: &str, suffix: &str) {
    use std::fmt::Write;
    if !name.is_empty() && name.bytes().all(|b| !b.is_ascii_whitespace()) {
        let _ = writeln!(out, "{idx} {val} {name}{suffix}");
    } else {
        let _ = writeln!(out, "{idx} {val}");
    }
}

/// An UNSAFE certificate as a native Btor2 witness for `BtorSim` (`btorsim -c`):
/// `sat`, `b<bad>`, `#0` (uninitialized bit-vector states, MSB-first),
/// `@0 .. @d` (inputs, plus `#k` for any state without a `next` line), `.`.
///
/// The bit-level trace is replayed on `g` first so only a sound trace that
/// holds all constraints and fires `b<bad>` at the last step is emitted.
pub fn btor2_witness(
    model: &informal_ir::Model,
    g: &Aig,
    init: &str,
    inputs: &[String],
) -> Result<String, String> {
    if model.lines().any(|l| l.op == informal_ir::Op::Justice) {
        return Err("liveness (justice) Btor2 witnesses are not supported yet".into());
    }
    let layout = informal_aig::btor::bit_layout(model).map_err(|e| format!("{e:#}"))?;
    if g.latches.len() != layout.total_latches || g.inputs.len() != layout.total_inputs {
        return Err(format!(
            "Btor2 bit layout mismatch: AIG has {} latches/{} inputs, layout has {}/{}",
            g.latches.len(),
            g.inputs.len(),
            layout.total_latches,
            layout.total_inputs
        ));
    }
    let t = trace_of(g, init, inputs)?;
    let bad = certify::replay_unsafe_bad(g, inputs.len() - 1, &t)?;
    let has_free_next = layout
        .states
        .iter()
        .any(|s| s.free_next_input_offset.is_some());

    let mut out = format!("sat\nb{bad}\n#0\n");
    for st in &layout.states {
        if !st.has_init {
            let val = msb_bits(&t.init, st.latch_offset, st.width);
            push_btor_assignment(&mut out, st.state_idx, &val, &st.name, "#0");
        }
    }
    for (k, frame) in t.inputs.iter().enumerate() {
        if k > 0 && has_free_next {
            use std::fmt::Write;
            let _ = writeln!(out, "#{k}");
            let prev = &t.inputs[k - 1];
            let suffix = format!("#{k}");
            for st in &layout.states {
                if let Some(off) = st.free_next_input_offset {
                    let val = msb_bits(prev, off, st.width);
                    push_btor_assignment(&mut out, st.state_idx, &val, &st.name, &suffix);
                }
            }
        }
        {
            use std::fmt::Write;
            let _ = writeln!(out, "@{k}");
        }
        let suffix = format!("@{k}");
        for inp in &layout.inputs {
            let val = msb_bits(frame, inp.input_offset, inp.width);
            push_btor_assignment(&mut out, inp.input_idx, &val, &inp.name, &suffix);
        }
    }
    out += ".\n";
    Ok(out)
}

/// What [`write`] wrote for one verdict: the summary it leaves in the
/// certificate directory as `<model>.cert.json`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Summary {
    /// Version of this summary's layout.
    pub informal_certificate: u32,
    /// The model the verdict is about, as it was given.
    pub model: String,
    pub verdict: String,
    pub engine: String,
    /// `invariant`, `k-induction`, `two-step`, `trace`, or `none`.
    pub evidence: String,
    /// The depth of a k-induction proof: `k` good states in a row are
    /// followed by a good one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub k: Option<u32>,
    /// The file to give the checker, in the same directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// `certifaiger` or `aigsim`; absent when there is nothing to check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checker: Option<String>,
    /// The AIGER model the checker reads when it is not `model` itself: a
    /// Btor2 model bit-blasted by InFormal, in the same directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bit_level_model: Option<String>,
    /// Why there is no file, or what the check does not cover.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl Summary {
    /// One line for the console.
    pub fn line(&self) -> String {
        match (&self.file, &self.checker) {
            (Some(f), Some(c)) => format!("certificate: {f} ({}, for {c})", self.evidence),
            _ => format!(
                "certificate: none ({})",
                self.note.as_deref().unwrap_or("no reason given")
            ),
        }
    }
}

/// Write the certificate of a definitive verdict on `model` into `dir`
/// (created when missing): the file for the outside checker when there is
/// one, and always `<model file name>.cert.json`, which says what was
/// written or why nothing could be. Returns the summary.
pub fn write(
    dir: &Path,
    model: &Path,
    engine: &str,
    verdict: &Verdict,
    cert: Option<&Certificate>,
) -> anyhow::Result<Summary> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let name = model
        .file_name()
        .and_then(|n| n.to_str())
        .context("the model path has no file name")?
        .to_string();
    let prefix = file_prefix(dir, &name, model);
    let mut s = Summary {
        informal_certificate: 1,
        model: model.display().to_string(),
        verdict: verdict.label().into(),
        engine: engine.into(),
        evidence: cert.map_or("none", |c| c.kind()).into(),
        k: match cert {
            Some(Certificate::KInduction { k, .. } | Certificate::TwoStepKInduction { k, .. }) => {
                Some(*k)
            }
            _ => None,
        },
        file: None,
        checker: None,
        bit_level_model: None,
        note: None,
    };
    let put = |file: &str, bytes: &[u8]| -> anyhow::Result<()> {
        let p = dir.join(file);
        std::fs::write(&p, bytes).with_context(|| format!("writing {}", p.display()))
    };
    let outcome: Result<(), String> = (|| {
        let cert = cert.ok_or_else(|| format!("{engine} gives no certificate"))?;
        let g = crate::load_aig(model).map_err(|e| format!("cannot reload the model: {e:#}"))?;
        let aiger = matches!(
            model.extension().and_then(|e| e.to_str()),
            Some("aig" | "aag")
        );
        let mut notes = Vec::new();
        if !aiger {
            if g.latches.iter().any(|l| matches!(l.init, Init::Expr(_))) {
                return Err(
                    "the model has initial values given by expressions, which AIGER cannot hold"
                        .into(),
                );
            }
            notes.push("checked at bit level: the bit-blaster is trusted");
            if g.names
                .values()
                .any(|n| n.starts_with(informal_aig::l2s::HELPER))
            {
                notes.push("a liveness property, checked as safety: that step is trusted too");
            }
        }
        let (file, bytes, checker) = match (verdict, cert) {
            (Verdict::Unsafe { .. }, Certificate::Trace { init, inputs }) => (
                format!("{prefix}.trace"),
                aiger_witness(&g, init, inputs)?.into_bytes(),
                "aigsim",
            ),
            (Verdict::Safe, c) if !matches!(c, Certificate::Trace { .. }) => {
                let w = witness_circuit(&g, c)?;
                let model_name = if aiger {
                    name.clone()
                } else {
                    format!("{prefix}.model.aig")
                };
                (
                    format!("{prefix}.cert.aig"),
                    witness_file(&g, &w, &model_name),
                    "certifaiger",
                )
            }
            _ => return Err("the certificate does not fit the verdict".into()),
        };
        let io = |e: anyhow::Error| format!("{e:#}");
        if !aiger {
            let m = format!("{prefix}.model.aig");
            put(&m, &aiger::write_binary(&g)).map_err(io)?;
            s.bit_level_model = Some(m);
        }
        put(&file, &bytes).map_err(io)?;
        s.file = Some(file);
        s.checker = Some(checker.into());
        if !notes.is_empty() {
            s.note = Some(notes.join("; "));
        }
        Ok(())
    })();
    if let Err(e) = outcome {
        s.note = Some(e);
    }
    let json = serde_json::to_string_pretty(&s)?;
    put(&format!("{prefix}.cert.json"), (json + "\n").as_bytes())?;
    Ok(s)
}

/// The start of the file names a model's certificate gets in `dir`: its
/// file name, unless `dir` already holds the summary of another model with
/// that file name (two `analog.aig` from different directories, say); then
/// the file name and a hash of the model's path, so neither overwrites the
/// other.
fn file_prefix(dir: &Path, name: &str, model: &Path) -> String {
    let path = model.display().to_string();
    let taken_by_other = std::fs::read_to_string(dir.join(format!("{name}.cert.json")))
        .ok()
        .and_then(|t| serde_json::from_str::<Summary>(&t).ok())
        .is_some_and(|s| s.model != path);
    if !taken_by_other {
        return name.to_string();
    }
    let h = path.bytes().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ b as u64).wrapping_mul(0x100000001b3)
    });
    format!("{name}~{:08x}", h as u32)
}

/// The summaries in a certificate directory, by file name.
pub fn summaries(dir: &Path) -> anyhow::Result<Vec<(PathBuf, Summary)>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let p = e?.path();
        if !p
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(".cert.json"))
        {
            continue;
        }
        let text = std::fs::read_to_string(&p)?;
        let Ok(s) = serde_json::from_str(&text) else {
            bail!("{} is not a certificate summary", p.display());
        };
        out.push((p, s));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use informal_sat::Sat;

    fn sat() -> Box<dyn Sat> {
        informal_sat::best()
    }

    /// What Certifaiger asks of a witness circuit for `g`, with this
    /// crate's own checks: the new bad output is unreachable by plain
    /// 1-induction (base and inductive step), and wherever it is false the
    /// model's bad outputs are false too. `w` may be the circuit as built
    /// or as read back from its file: the shared inputs and latches are
    /// its first ones. (Certifaiger's reset and transition conditions
    /// compare the shared latches, which are copies here.)
    fn accepted(g: &Aig, wit: &Witness, w: &Aig) -> Result<(), String> {
        assert_eq!(w.bads.len(), 1);
        assert_eq!(w.constraints.len(), g.constraints.len());
        certify::check_kind_paths(w, &[], false, 1, &sat, &|| false)?;
        // Safety: a state where P' holds but the model is bad. The model's
        // bad outputs are built again here, over the shared leaves.
        let mut leaf = vec![FALSE; g.nodes.len()];
        for (k, &i) in wit.inputs.iter().enumerate() {
            leaf[var(i) as usize] = w.inputs[k];
        }
        for (k, &l) in wit.latches.iter().enumerate() {
            let init = g.latches.iter().find(|x| x.lit == l).unwrap().init;
            assert!(matches!(init, Init::Expr(_)) || w.latches[k].init == init);
            leaf[var(l) as usize] = w.latches[k].lit;
        }
        let mut m = w.clone();
        let cone = certify::cone(g, &[]);
        let model = copy(&mut m, g, &cone, &leaf);
        let model_bad = neg(good(&mut m, g, &model));
        m.bads = vec![m.and(neg(w.bads[0]), model_bad)];
        m.latches.iter_mut().for_each(|l| l.init = Init::Free);
        match certify::check_unsafe(&m, 0, &sat, &|| false) {
            Err(e) if e.starts_with("unsafe fails: no counterexample") => Ok(()),
            Err(e) => Err(e),
            Ok(()) => Err("the witness property does not imply the model's".into()),
        }
    }

    fn check(g: &Aig, cert: &Certificate) -> Result<(), String> {
        let w = witness_circuit(g, cert).unwrap();
        accepted(g, &w, &w.circuit)
    }

    fn check_cert(g: &Aig, cert: &Certificate) -> Result<(), String> {
        check(g, cert)
    }

    /// Two latches that toggle together from 0; bad = they differ.
    fn twins() -> Aig {
        let mut g = Aig::new();
        let a = g.latch(Init::Zero);
        let b = g.latch(Init::Zero);
        g.set_next(a, neg(a));
        g.set_next(b, neg(b));
        let bad = g.xor(a, b);
        g.bads.push(bad);
        g
    }

    #[test]
    fn invariant_circuits_are_inductive_only_for_real_invariants() {
        let g = twins();
        let (a, b) = (g.latches[0].lit, g.latches[1].lit);
        let cert = |clauses| Certificate::Invariant { clauses };
        assert_eq!(
            check(&g, &cert(vec![vec![neg(a), b], vec![a, neg(b)]])),
            Ok(())
        );
        // Holds at first, not after a step.
        assert_eq!(
            check(&g, &cert(vec![vec![neg(a)], vec![neg(b)]])),
            Err("step fails".into())
        );
        // Does not hold at first.
        assert_eq!(check(&g, &cert(vec![vec![a]])), Err("base fails".into()));
        // A literal that is no latch is refused.
        assert!(witness_circuit(&g, &cert(vec![vec![g.bads[0]]])).is_err());
    }

    /// a' = in & !a, then b, c and d each take the one before: all from
    /// 0. a is never true twice in a row, so neither are two neighbours:
    /// bad = d & c is unreachable. That is 3-inductive and not 2-inductive
    /// (d & c in the next state is b & a two states before it).
    fn delay() -> Aig {
        let mut g = Aig::new();
        let i = g.input();
        let a = g.latch(Init::Zero);
        let b = g.latch(Init::Zero);
        let c = g.latch(Init::Zero);
        let d = g.latch(Init::Zero);
        let n = g.and(i, neg(a));
        g.set_next(a, n);
        g.set_next(b, a);
        g.set_next(c, b);
        g.set_next(d, c);
        let bad = g.and(d, c);
        g.bads.push(bad);
        g
    }

    #[test]
    fn k_induction_circuits_carry_base_and_step() {
        let g = delay();
        let kind = |k| Certificate::KInduction {
            k,
            clauses: vec![],
            simple_path: false,
        };
        // The proof depth itself, checked by certify.
        let never = || false;
        assert!(certify::check_kind_paths(&g, &[], false, 2, &sat, &never).is_err());
        assert_eq!(
            certify::check_kind_paths(&g, &[], false, 3, &sat, &never),
            Ok(0)
        );
        assert_eq!(check(&g, &kind(3)), Ok(()));
        // A larger depth is a proof too.
        assert_eq!(check(&g, &kind(5)), Ok(()));
        // Too shallow: the circuit is not inductive.
        assert_eq!(check(&g, &kind(2)), Err("step fails".into()));
        // With a strengthening invariant, depth 1 is enough.
        let (a, b, c) = (g.latches[0].lit, g.latches[1].lit, g.latches[2].lit);
        let inv = vec![vec![neg(a), neg(b)], vec![neg(b), neg(c)]];
        assert!(certify::check_kind_paths(&g, &[], false, 1, &sat, &never).is_err());
        assert_eq!(
            check(
                &g,
                &Certificate::KInduction {
                    k: 1,
                    clauses: inv,
                    simple_path: false,
                }
            ),
            Ok(())
        );
        // An unsafe variant (bad = d & a, reached at step 4): no depth
        // gives an inductive circuit, because the base is inside it.
        let mut u = delay();
        let (a, d) = (u.latches[0].lit, u.latches[3].lit);
        u.bads = vec![u.and(d, a)];
        assert!(certify::check_unsafe(&u, 4, &sat, &never).is_ok());
        for k in 1..=4 {
            assert!(check(&u, &kind(k)).is_err(), "depth {k}");
        }
        // A proof that needed the simple-path condition has no circuit.
        let sp = Certificate::KInduction {
            k: 3,
            clauses: vec![],
            simple_path: true,
        };
        assert!(witness_circuit(&g, &sp)
            .unwrap_err()
            .contains("simple-path"));
    }

    /// clk toggles from 0; a takes the clock (or an input that the
    /// constraint keeps low), b takes a. b is the clock two steps ago, so
    /// bad = b & !clk is unreachable; it is not inductive in one step.
    fn clocked() -> Aig {
        let mut g = Aig::new();
        let i = g.input();
        let clk = g.latch(Init::Zero);
        let a = g.latch(Init::Zero);
        let b = g.latch(Init::Zero);
        g.set_next(clk, neg(clk));
        let n = g.or(clk, i);
        g.set_next(a, n);
        g.set_next(b, a);
        g.constraints.push(neg(i));
        let bad = g.and(b, neg(clk));
        g.bads.push(bad);
        g
    }

    #[test]
    fn two_step_circuits_follow_the_folded_check() {
        let g = clocked();
        let (clk, b) = (g.latches[0].lit, g.latches[2].lit);
        // On even steps the clock is low and b is too.
        let inv = vec![vec![neg(clk)], vec![neg(b)]];
        assert_eq!(certify::check_folded(&g, &inv, &sat), Ok(()));
        assert_eq!(
            check(
                &g,
                &Certificate::TwoStep {
                    clauses: inv.clone(),
                }
            ),
            Ok(())
        );
        // The same clauses are not a one-step invariant.
        assert_eq!(
            check(&g, &Certificate::Invariant { clauses: inv }),
            Err("step fails".into())
        );
        // Without them nothing ties the remembered state down.
        assert!(certify::check_folded(&g, &[], &sat).is_err());
        assert_eq!(
            check(&g, &Certificate::TwoStep { clauses: vec![] }),
            Err("step fails".into())
        );
    }

    /// Whenever the tool's own check accepts a folded k-induction proof,
    /// its witness circuit is accepted too, at every depth, on a model
    /// where the proof needs depth and on one with constraints. (The
    /// circuit can be accepted where the check is not: it is a proof of
    /// its own, and on a safe model that is no error.) On an unsafe model
    /// neither is.
    #[test]
    fn folded_k_induction_circuits_agree_with_the_folded_check() {
        let never = || false;
        let fold = |k: usize, g: &Aig, inv: &[Vec<Lit>]| {
            let check = certify::check_kind_folded(g, inv, k, &sat, &never);
            let cert = Certificate::TwoStepKInduction {
                k: k as u32,
                clauses: inv.to_vec(),
                simple_path: false,
            };
            (check, check_cert(g, &cert))
        };
        // The delay line with a free-running clock beside it.
        let with_clock = |mut g: Aig| {
            let c = g.latch(Init::Zero);
            g.set_next(c, neg(c));
            g
        };
        let g = with_clock(delay());
        let phase = vec![vec![neg(g.latches[4].lit)]];
        let mut proved = 0;
        for k in 1..=3 {
            let (check, circuit) = fold(k, &g, &phase);
            // Otherwise the proof needed loop-free paths, or the depth is
            // too shallow for the check.
            if check == Ok(0) {
                assert_eq!(circuit, Ok(()), "depth {k}");
                proved += 1;
            }
        }
        assert!(proved > 0);
        // A reachable bad state (d & a, at step 4): no depth passes.
        let mut u = delay();
        let (a, d) = (u.latches[0].lit, u.latches[3].lit);
        u.bads = vec![u.and(d, a)];
        let u = with_clock(u);
        let phase_u = vec![vec![neg(u.latches[4].lit)]];
        for k in 1..=3 {
            let (check, circuit) = fold(k, &u, &phase_u);
            assert!(check.is_err() && circuit.is_err(), "depth {k}");
        }
        // clocked(), with its constraint: proved at depth 1 with the phase
        // and b low on even steps, and not with the wrong phase.
        let g = clocked();
        let (clk, b) = (g.latches[0].lit, g.latches[2].lit);
        let (check, circuit) = fold(1, &g, &[vec![neg(clk)], vec![neg(b)]]);
        assert_eq!((check, circuit), (Ok(0), Ok(())));
        let (check, circuit) = fold(1, &g, &[vec![clk]]);
        assert!(check.is_err() && circuit.is_err());
        // A proof at k >= 2 that needed loop-free paths still has no circuit.
        let sp = Certificate::TwoStepKInduction {
            k: 2,
            clauses: vec![],
            simple_path: true,
        };
        assert!(witness_circuit(&g, &sp)
            .unwrap_err()
            .contains("simple-path"));
    }

    /// A model with a Mealy bad output (depends on input `i`) and a self-looping
    /// unreachable latch state `x = 1`:
    /// - `x` starts at 0; `x' = x` (so `x` stays 0 on every reachable trace,
    ///   and `x = 1` self-loops forever).
    /// - `bad = x & i`.
    ///
    /// Plain 1-induction fails (`x = 1, i = 0` is good and steps to `x = 1, i = 1`
    /// which is bad), while `k = 1` simple-path k-induction succeeds (`x_0 != x_1`
    /// eliminates the self-loop!). The stutter-collapsed witness circuit must
    /// pass every Certifaiger obligation on this safe model and fail if `bad`
    /// becomes reachable.
    #[test]
    fn stutter_k1_simple_path_witness_certifies_mealy_self_loop_and_rejects_unsafe() {
        let mut g = Aig::new();
        let i = g.input();
        let x = g.latch(Init::Zero);
        let toggle = g.latch(Init::Zero);
        g.set_next(x, x);
        // `toggle` can either stutter (`i = 0`) or flip (`i = 1`), exercising both
        // stutter and non-stutter transitions on reachable traces.
        let t_next = g.xor(toggle, i);
        g.set_next(toggle, t_next);
        let bad = g.and(x, i);
        g.bads.push(bad);

        let never = || false;
        // Plain 1-induction fails; simple-path 1-induction succeeds with differ > 0.
        assert!(certify::check_kind_paths(&g, &[], false, 1, &sat, &never).is_err());
        let differ = certify::check_kind_paths(&g, &[], true, 1, &sat, &never).unwrap();
        assert!(differ > 0, "expected simple-path constraint to be required");

        // Stutter-collapsed witness circuit passes all Certifaiger checks!
        let sp_k1 = Certificate::KInduction {
            k: 1,
            clauses: vec![],
            simple_path: true,
        };
        assert_eq!(check(&g, &sp_k1), Ok(()));
        // Round-trip through binary AIGER witness file.
        let wit = witness_circuit(&g, &sp_k1).unwrap();
        let bytes = witness_file(&g, &wit, "mealy_stutter.aig");
        let parsed = aiger::read(&bytes).unwrap();
        assert_eq!(accepted(&g, &wit, &parsed), Ok(()));

        // If `x` can become 1 (unsafe!), the witness circuit MUST fail.
        let mut u = g.clone();
        u.set_next(x, i);
        assert!(check(&u, &sp_k1).is_err());

        // Folded (two-step) k = 1 simple-path variant with a toggling clock:
        let mut gf = Aig::new();
        let fi = gf.input();
        let clk = gf.latch(Init::Zero);
        let fx = gf.latch(Init::Zero);
        let ft = gf.latch(Init::Zero);
        gf.set_next(clk, neg(clk));
        gf.set_next(fx, fx);
        // `ft` updates only on odd steps (clk == 1) and can either stutter or flip.
        let step_en = gf.and(clk, fi);
        let ft_next = gf.xor(ft, step_en);
        gf.set_next(ft, ft_next);
        let fbad = gf.and(fx, fi);
        gf.bads.push(fbad);
        let phase = vec![vec![neg(clk)]];
        let fdiffer = certify::check_kind_folded(&gf, &phase, 1, &sat, &never).unwrap();
        assert!(fdiffer > 0, "expected folded simple-path to be required");
        let sp_f1 = Certificate::TwoStepKInduction {
            k: 1,
            clauses: phase.clone(),
            simple_path: true,
        };
        assert_eq!(check(&gf, &sp_f1), Ok(()));
        let mut uf = gf.clone();
        uf.set_next(fx, fi);
        assert!(check(&uf, &sp_f1).is_err());
    }

    #[test]
    fn circuit_invariant_witness_verifies_inductive_and_rejects_invalid_aux() {
        // Latches (a, b, c) start at (0, 0, 0); `a' = inp, b' = inp, c' = (a != b)`,
        // `bad = c`. `!bad` alone is NOT 1-step inductive (`a != b` steps to `c' = 1`),
        // so both `!(a & !b)` and `!(!a & b)` are needed. Express them via `aux_ands`
        // (`x = a & !b`, `y = !a & b`, clauses `[!x], [!y]`) with zero extra latches.
        let mut g = Aig::new();
        let inp = g.input();
        let a = g.latch(Init::Zero);
        let b = g.latch(Init::Zero);
        let c = g.latch(Init::Zero);
        let neq = g.xor(a, b);
        g.set_next(a, inp);
        g.set_next(b, inp);
        g.set_next(c, neq);
        g.bads.push(c);

        let n = g.nodes.len() as u32;
        let aux_x = 2 * n;
        let aux_y = 2 * (n + 1);
        let valid = Certificate::CircuitInvariant {
            aux_ands: vec![(a, neg(b)), (neg(a), b)],
            clauses: vec![vec![neg(c)], vec![neg(aux_x)], vec![neg(aux_y)]],
            two_step: false,
        };
        assert_eq!(check(&g, &valid), Ok(()));
        assert_eq!(
            certify::check_circuit(
                &g,
                &[(a, neg(b)), (neg(a), b)],
                &[vec![neg(c)], vec![neg(aux_x)], vec![neg(aux_y)]],
                &informal_sat::best
            ),
            Ok(())
        );
        let w = witness_circuit(&g, &valid).unwrap();
        assert_eq!(w.circuit.latches.len(), g.latches.len());

        // Weakening to only `[!c, !x]` fails consecution (`a=0, b=1, c=0 -> c'=1`).
        let weak = Certificate::CircuitInvariant {
            aux_ands: vec![(a, neg(b))],
            clauses: vec![vec![neg(c)], vec![neg(aux_x)]],
            two_step: false,
        };
        assert!(check(&g, &weak).is_err());

        // Referencing a primary input inside `aux_ands` must be rejected.
        let with_inp = Certificate::CircuitInvariant {
            aux_ands: vec![(a, inp)],
            clauses: vec![vec![neg(aux_x)]],
            two_step: false,
        };
        assert!(witness_circuit(&g, &with_inp).is_err());
    }

    #[test]
    fn folded_circuit_invariant_witness_verifies_two_step_and_rejects_weak() {
        // Period-2 toggle-clock AIG:
        // - `clk` starts at 0 and toggles every cycle (`clk' = !clk`).
        // - On even steps (`clk = 0`): `a' = inp, b' = !inp`, `c' = (a != b)`.
        // - On odd steps (`clk = 1`):  `a' = inp, b' = inp`,  `c' = 0`.
        // - `bad = c`.
        // On even steps `clk = 0, c = 0, a == b`, while on odd steps `clk = 1` and
        // `a != b`. Express `a == b` via pure-state `aux_ands` (`x = a & !b`,
        // `y = !a & b`, clauses `[!clk], [!c], [!x], [!y]`) with `two_step: true`.
        let mut g = Aig::new();
        let inp = g.input();
        let clk = g.latch(Init::Zero);
        let a = g.latch(Init::Zero);
        let b = g.latch(Init::Zero);
        let c = g.latch(Init::Zero);
        g.set_next(clk, neg(clk));
        g.set_next(a, inp);
        let b_next = mux(&mut g, clk, inp, neg(inp));
        g.set_next(b, b_next);
        let neq = g.xor(a, b);
        let c_next = g.and(neg(clk), neq);
        g.set_next(c, c_next);
        g.bads.push(c);

        let n = g.nodes.len() as u32;
        let aux_x = 2 * n;
        let aux_y = 2 * (n + 1);
        let aux_ands = vec![(a, neg(b)), (neg(a), b)];
        let clauses = vec![
            vec![neg(clk)],
            vec![neg(c)],
            vec![neg(aux_x)],
            vec![neg(aux_y)],
        ];
        assert_eq!(
            certify::check_folded_circuit(&g, &aux_ands, &clauses, &sat),
            Ok(())
        );
        let valid = Certificate::CircuitInvariant {
            aux_ands: aux_ands.clone(),
            clauses: clauses.clone(),
            two_step: true,
        };
        assert_eq!(check(&g, &valid), Ok(()));

        // Round-trip through binary AIGER witness file and re-verify.
        let w = witness_circuit(&g, &valid).unwrap();
        assert!(w.circuit.latches.len() > g.latches.len());
        let bytes = witness_file(&g, &w, "folded_circuit.aig");
        let parsed = aiger::read(&bytes).unwrap();
        assert_eq!(accepted(&g, &w, &parsed), Ok(()));

        // The same clauses are NOT a 1-step invariant (odd steps have clk = 1 and a != b).
        let one_step = Certificate::CircuitInvariant {
            aux_ands,
            clauses,
            two_step: false,
        };
        assert_eq!(check(&g, &one_step), Err("step fails".into()));

        // Weakening by dropping `[!aux_y]` allows `clk=0, a=0, b=1, c=0 -> c'=1`.
        let weak_aux = vec![(a, neg(b))];
        let weak_clauses = vec![vec![neg(clk)], vec![neg(c)], vec![neg(aux_x)]];
        assert!(certify::check_folded_circuit(&g, &weak_aux, &weak_clauses, &sat).is_err());
        let weak = Certificate::CircuitInvariant {
            aux_ands: weak_aux,
            clauses: weak_clauses,
            two_step: true,
        };
        assert!(check(&g, &weak).is_err());

        // Referencing a primary input inside `aux_ands` must be rejected by both
        // `check_folded_circuit` and `witness_circuit`.
        let inp_aux = vec![(a, inp)];
        let inp_clauses = vec![vec![neg(clk)], vec![neg(aux_x)]];
        assert!(certify::check_folded_circuit(&g, &inp_aux, &inp_clauses, &sat).is_err());
        let with_inp = Certificate::CircuitInvariant {
            aux_ands: inp_aux,
            clauses: inp_clauses,
            two_step: true,
        };
        assert!(witness_circuit(&g, &with_inp).is_err());
    }

    #[test]
    fn traces_become_aiger_witnesses_only_when_they_replay() {
        // counter2: 2-bit counter with enable, bad = (q == 3).
        let mut g = Aig::new();
        let en = g.input();
        let q0 = g.latch(Init::Zero);
        let q1 = g.latch(Init::Free);
        let n0 = g.xor(q0, en);
        let carry = g.and(q0, en);
        let n1 = g.xor(q1, carry);
        g.set_next(q0, n0);
        g.set_next(q1, n1);
        let bad = g.and(q0, q1);
        g.bads.push(bad);
        let steps = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        // q1 starts free: from 10 (q1 = 1) one enabled step reaches 3.
        // The constant latch is written with its reset whatever the trace says.
        assert_eq!(
            aiger_witness(&g, "11", &steps(&["1", "0"])).unwrap(),
            "1\nb0\n01\n1\n0\n.\n"
        );
        assert!(aiger_witness(&g, "00", &steps(&["1", "0"]))
            .unwrap_err()
            .contains("does not reach a bad state"));
        assert!(aiger_witness(&g, "0", &steps(&["1"])).is_err());
        assert!(aiger_witness(&g, "01", &[]).is_err());
    }

    #[test]
    fn a_proof_without_a_witness_circuit_leaves_a_summary_that_says_why() {
        let dir = std::env::temp_dir().join(format!("informal-cert-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/models/delay_safe.aag");
        let cert = Certificate::KInduction {
            k: 3,
            clauses: vec![],
            simple_path: true,
        };
        let s = write(&dir, &model, "informal-kind", &Verdict::Safe, Some(&cert)).unwrap();
        assert_eq!((s.file.clone(), s.checker.clone()), (None, None));
        assert_eq!(s.evidence, "k-induction");
        assert!(s.note.as_deref().unwrap().contains("simple-path"));
        assert!(s
            .line()
            .starts_with("certificate: none (the k-induction proof"));
        assert_eq!(summaries(&dir).unwrap()[0].1, s);
        // A trace for a SAFE verdict is refused the same way.
        let trace = Certificate::Trace {
            init: "0000".into(),
            inputs: vec!["0".into()],
        };
        let s = write(&dir, &model, "x", &Verdict::Safe, Some(&trace)).unwrap();
        assert!(s.note.unwrap().contains("does not fit the verdict"));
        // The same proof without the condition is written.
        let cert = Certificate::KInduction {
            k: 3,
            clauses: vec![],
            simple_path: false,
        };
        let s = write(&dir, &model, "informal-kind", &Verdict::Safe, Some(&cert)).unwrap();
        assert_eq!(s.file.as_deref(), Some("delay_safe.aag.cert.aig"));
        assert_eq!(s.k, Some(3));
        assert!(dir.join("delay_safe.aag.cert.aig").is_file());
        assert_eq!(s.note, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A bit-blasted Btor2 model is not numbered inputs first: the symbol
    /// table must name the literals of the model file that is written.
    #[test]
    fn the_mapping_uses_the_written_models_numbering() {
        let mut g = Aig::new();
        let a = g.latch(Init::One);
        let i = g.input();
        let b = g.latch(Init::Zero);
        let n = g.and(a, neg(i));
        g.set_next(a, n);
        g.set_next(b, neg(a));
        // a can only fall, and b is "a was low": never both.
        let bad = g.and(b, a);
        g.bads.push(bad);
        let inv = vec![vec![neg(a), neg(b)]];
        assert_eq!(certify::check(&g, &inv, &sat), Ok(()));
        let w = witness_circuit(&g, &Certificate::Invariant { clauses: inv }).unwrap();
        let file = aiger::read(&aiger::write_binary(&g)).unwrap();
        let bytes = witness_file(&g, &w, "m.aig");
        let text = String::from_utf8_lossy(&bytes);
        // In the file: input 2, then latches 4 (a, starts at 1) and 6 (b).
        assert!(text.contains("i0 = 2\nl0 = 4\nl1 = 6\nc\n"), "{text}");
        assert_eq!(file.inputs, [2]);
        assert_eq!(
            file.latches
                .iter()
                .map(|l| (l.lit, l.init))
                .collect::<Vec<_>>(),
            [(4, Init::One), (6, Init::Zero)]
        );
        let r = aiger::read(&bytes).unwrap();
        assert_eq!(
            (r.latches[0].init, r.latches[1].init),
            (Init::One, Init::Zero)
        );
    }

    #[test]
    fn witness_files_map_the_model_and_read_back() {
        let g = clocked();
        let w = two_step_circuit(
            &g,
            &[vec![neg(g.latches[0].lit)], vec![neg(g.latches[2].lit)]],
        )
        .unwrap();
        let bytes = witness_file(&g, &w, "clocked.aig");
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("i0 = 2\nl0 = 4\nl1 = 6\nl2 = 8\nc\nWITNESS b0 clocked.aig\n"));
        let r = aiger::read(&bytes).unwrap();
        assert_eq!(r.inputs.len(), 1);
        assert_eq!(r.latches.len(), w.circuit.latches.len());
        assert_eq!((r.bads.len(), r.constraints.len()), (1, 1));
        assert_eq!(accepted(&g, &w, &r), Ok(()));
    }

    fn verify_with_btorsim(btor_text: &str, witness_text: &str) {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let sim = root.join("tools/btor2tools/build/bin/btorsim");
        if !sim.is_file() {
            return;
        }
        let dir = std::env::temp_dir().join(format!(
            "informal-btor2-wit-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mpath = dir.join("model.btor2");
        let wpath = dir.join("witness.btor2");
        std::fs::write(&mpath, btor_text).unwrap();
        std::fs::write(&wpath, witness_text).unwrap();
        let out = std::process::Command::new(&sim)
            .arg("-c")
            .arg(&mpath)
            .arg(&wpath)
            .output()
            .unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            out.status.success(),
            "btorsim -c rejected witness:\n{}\nstdout: {}\nstderr: {}",
            witness_text,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
    }

    #[test]
    fn btor2_witness_handles_free_init_multibit_and_no_next_state() {
        // 4-bit counter with an uninitialized free start state, an expression-initialized
        // state, a 4-bit input, and a state without `next` (free every cycle).
        // Bad holds when x == 0b1010 and free_reg == 0b0101 after step 2.
        let btor_text = "\
1 sort bitvec 1
2 sort bitvec 4
3 zero 1
4 one 1
5 input 2 din
6 state 2 x
7 state 2 free_reg
8 const 2 1010
9 const 2 0101
10 add 2 6 5
11 next 2 6 10
12 eq 1 6 8
13 eq 1 7 9
14 and 1 12 13
15 state 1 seen
16 init 1 15 3
17 next 1 15 4
18 and 1 15 14
19 bad 18
";
        let model = informal_ir::parse(btor_text).unwrap();
        let g = informal_aig::btor::from_btor2(&model).unwrap();
        let t = certify::find_unsafe(&g, 1, &sat, &|| false).unwrap();
        let init: String = t.init.iter().map(|&b| if b { '1' } else { '0' }).collect();
        let inputs: Vec<String> = t
            .inputs
            .iter()
            .map(|f| f.iter().map(|&b| if b { '1' } else { '0' }).collect())
            .collect();
        let wit = btor2_witness(&model, &g, &init, &inputs).unwrap();
        assert!(wit.starts_with("sat\nb0\n#0\n"), "{wit}");
        assert!(
            wit.contains("#1\n"),
            "expected #1 for state without next:\n{wit}"
        );
        assert!(wit.contains("@0\n") && wit.contains("@1\n"), "{wit}");
        assert!(wit.ends_with(".\n"), "{wit}");
        verify_with_btorsim(btor_text, &wit);

        // A corrupted trace must be refused.
        let bad_init = "0".repeat(g.latches.len());
        let bad_in = vec!["0".repeat(g.inputs.len()); 2];
        assert!(btor2_witness(&model, &g, &bad_init, &bad_in).is_err());
    }

    #[test]
    fn btor2_witness_confirms_repo_counter_model() {
        let model_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("tests/models/counter.btor2");
        let btor_text = std::fs::read_to_string(&model_path).unwrap();
        let model = informal_ir::parse(&btor_text).unwrap();
        let g = informal_aig::btor::from_btor2(&model).unwrap();
        let t = certify::find_unsafe(&g, 7, &sat, &|| false).unwrap();
        let init: String = t.init.iter().map(|&b| if b { '1' } else { '0' }).collect();
        let inputs: Vec<String> = t
            .inputs
            .iter()
            .map(|f| f.iter().map(|&b| if b { '1' } else { '0' }).collect())
            .collect();
        let wit = btor2_witness(&model, &g, &init, &inputs).unwrap();
        assert!(wit.starts_with("sat\nb0\n#0\n"), "{wit}");
        verify_with_btorsim(&btor_text, &wit);
    }
}
