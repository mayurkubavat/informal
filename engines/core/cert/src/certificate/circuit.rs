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

use crate::certify;
use informal_aig::{aiger, neg, var, Aig, Init, Lit, Node, FALSE, TRUE};
use informal_engine::Certificate;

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

pub(super) fn mux(w: &mut Aig, sel: Lit, when_true: Lit, when_false: Lit) -> Lit {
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
pub(super) fn copy(w: &mut Aig, g: &Aig, cone: &[bool], leaf: &[Lit]) -> Vec<Lit> {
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
pub(super) fn good(w: &mut Aig, g: &Aig, m: &[Lit]) -> Lit {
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
    /// Certifaiger witness AIG whose single bad output is `!P'`.
    pub circuit: Aig,
    /// Loaded-model input literals corresponding to `circuit.inputs`.
    pub inputs: Vec<Lit>,
    /// Loaded-model latch literals corresponding to `circuit.latches[..latches.len()]`.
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
pub(super) fn two_step_kind_circuit(
    g: &Aig,
    clauses: &[Vec<Lit>],
    k: usize,
) -> Result<Witness, String> {
    if k == 0 {
        return Err("k-induction at depth 0".into());
    }
    let n = k
        .checked_mul(2)
        .and_then(|v| v.checked_add(2))
        .ok_or_else(|| "k-induction folded depth overflow".to_string())?;
    history_circuit(g, clauses, n, true)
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
pub(super) fn two_step_circuit(g: &Aig, clauses: &[Vec<Lit>]) -> Result<Witness, String> {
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
    let limit = g
        .nodes
        .len()
        .checked_add(aux_ands.len())
        .ok_or_else(|| "circuit certificate variable limit overflow".to_string())?;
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
