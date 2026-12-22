//! Independent check of a SAFE verdict: an inductive invariant, carried
//! back to the model as loaded (before simplification and latch merging),
//! checked with three fresh SAT queries.

mod lift;
mod trace;

#[cfg(test)]
mod tests;

pub use lift::{equalities, lift, lift_circuit, lift_folded, lift_reps, Clause, LiftedCircuit, OK};
pub use trace::{check_unsafe, find_unsafe, replay_unsafe, replay_unsafe_bad, Trace};

use informal_aig::{is_neg, var, Aig, Init, Lit, Node};
use informal_sat::{Answer, Sat};
use std::collections::HashMap;

/// SAT literal of every AIG variable in one time frame.
pub(super) struct Frame(pub(super) Vec<i32>);

impl Frame {
    fn lit(&self, l: Lit) -> i32 {
        let x = self.0[var(l) as usize];
        if is_neg(l) {
            -x
        } else {
            x
        }
    }
}

/// The SAT literal of `l` in `f`, with `ok` standing for [`OK`].
fn lit_ok(f: &Frame, l: Lit, ok: i32) -> i32 {
    if l | 1 == OK | 1 {
        if l == OK {
            ok
        } else {
            -ok
        }
    } else {
        f.lit(l)
    }
}

pub(super) struct Enc {
    pub(super) sat: Box<dyn Sat>,
    next: i32,
}

impl Enc {
    pub(super) fn new(mut sat: Box<dyn Sat>) -> Self {
        sat.reserve(1);
        sat.add_clause(&[1]); // variable 1 is true
        Enc { sat, next: 2 }
    }
    fn fresh(&mut self) -> i32 {
        self.sat.reserve(1);
        self.next += 1;
        self.next - 1
    }
    /// One frame of `g` over the nodes in `cone` (others stay unencoded);
    /// latch values from `latch` (by latch index) or free.
    pub(super) fn frame(&mut self, g: &Aig, cone: &[bool], latch: Option<&[i32]>) -> Frame {
        let index: HashMap<u32, usize> = g
            .latches
            .iter()
            .enumerate()
            .map(|(i, l)| (var(l.lit), i))
            .collect();
        let mut f = Frame(vec![0; g.nodes.len()]);
        for (v, n) in g.nodes.iter().enumerate() {
            if !cone[v] {
                continue;
            }
            f.0[v] = match *n {
                Node::Const => -1,
                Node::Input => self.fresh(),
                Node::Latch => match latch {
                    Some(vals) => {
                        let x = vals[index[&(v as u32)]];
                        debug_assert!(x != 0, "next state outside the cone");
                        x
                    }
                    None => self.fresh(),
                },
                Node::And(a, b) => {
                    let (a, b) = (f.lit(a), f.lit(b));
                    let x = self.fresh();
                    self.sat.add_clause(&[-x, a]);
                    self.sat.add_clause(&[-x, b]);
                    self.sat.add_clause(&[x, -a, -b]);
                    x
                }
            };
        }
        f
    }
    /// Append pure-state auxiliary AND gate definitions `aux_ands` (at virtual
    /// variable indices `g.nodes.len() .. g.nodes.len() + aux_ands.len()`) to `f`.
    fn extend_aux(&mut self, f: &mut Frame, aux_ands: &[(Lit, Lit)], ok: i32) {
        if aux_ands.is_empty() {
            return;
        }
        f.0.reserve(aux_ands.len());
        for &(a, b) in aux_ands {
            let la = lit_ok(f, a, ok);
            let lb = lit_ok(f, b, ok);
            let x = self.fresh();
            self.sat.add_clause(&[-x, la]);
            self.sat.add_clause(&[-x, lb]);
            self.sat.add_clause(&[x, -la, -lb]);
            f.0.push(x);
        }
    }
    fn assert_inv(&mut self, f: &Frame, inv: &[Clause]) {
        self.assert_inv_ok(f, inv, 1)
    }
    /// [`Self::assert_inv`] with the value of [`OK`] in this frame.
    fn assert_inv_ok(&mut self, f: &Frame, inv: &[Clause], ok: i32) {
        for c in inv {
            let c: Vec<i32> = c.iter().map(|&l| lit_ok(f, l, ok)).collect();
            self.sat.add_clause(&c);
        }
    }
    /// Some clause of `inv` is false in `f`; returns the selector to assume.
    fn violate_inv(&mut self, f: &Frame, inv: &[Clause]) -> i32 {
        self.violate_inv_ok(f, inv, 1)
    }
    /// [`Self::violate_inv`] with the value of [`OK`] in this frame.
    fn violate_inv_ok(&mut self, f: &Frame, inv: &[Clause], ok: i32) -> i32 {
        let any = self.fresh();
        let mut or = vec![-any];
        for c in inv {
            let s = self.fresh();
            for &l in c {
                self.sat.add_clause(&[-s, -lit_ok(f, l, ok)]);
            }
            or.push(s);
        }
        self.sat.add_clause(&or);
        any
    }
    pub(super) fn constraints(&mut self, g: &Aig, f: &Frame) {
        for &c in &g.constraints {
            let l = f.lit(c);
            self.sat.add_clause(&[l]);
        }
    }
    fn unsat(&mut self, assume: &[i32], what: &str) -> Result<(), String> {
        match self.sat.solve(assume) {
            Answer::Unsat => Ok(()),
            Answer::Sat => Err(format!("{what} fails")),
            Answer::Unknown => Err(format!("{what} check stopped")),
        }
    }
}

/// Nodes the queries can depend on: the cone of the bad and constraint
/// outputs and of the invariant's latches, through latch next states and
/// inits. Everything outside is unconstrained by the queries, so leaving
/// it out changes no answer (the big CPU models have many unrelated
/// properties' logic in one file).
pub(crate) fn cone(g: &Aig, inv: &[Clause]) -> Vec<bool> {
    cone_with_aux(g, &[], inv)
}

/// Cone of `g` needed for `inv` plus pure-state auxiliary AND definitions
/// `aux_ands` (virtual variables `>= g.nodes.len()`).
pub(crate) fn cone_with_aux(g: &Aig, aux_ands: &[(Lit, Lit)], inv: &[Clause]) -> Vec<bool> {
    let n = g.nodes.len();
    let index: HashMap<u32, usize> = g
        .latches
        .iter()
        .enumerate()
        .map(|(i, l)| (var(l.lit), i))
        .collect();
    let mut need = vec![false; n];
    let mut stack: Vec<u32> = g
        .bads
        .iter()
        .copied()
        .chain(g.constraints.iter().copied())
        .chain(inv.iter().flatten().copied().filter(|&l| l | 1 != OK | 1))
        .chain(
            aux_ands
                .iter()
                .flat_map(|&(a, b)| [a, b])
                .filter(|&l| l | 1 != OK | 1),
        )
        .map(var)
        .filter(|&v| (v as usize) < n)
        .collect();
    while let Some(v) = stack.pop() {
        if std::mem::replace(&mut need[v as usize], true) {
            continue;
        }
        match g.nodes[v as usize] {
            Node::And(a, b) => stack.extend([var(a), var(b)]),
            Node::Latch => {
                let l = &g.latches[index[&v]];
                stack.push(var(l.next));
                if let Init::Expr(e) = l.init {
                    stack.push(var(e));
                }
            }
            _ => {}
        }
    }
    need
}

impl Enc {
    /// The initial-state constraints on frame `f`.
    pub(super) fn init(&mut self, g: &Aig, cone: &[bool], f: &Frame) {
        for l in g.latches.iter().filter(|l| cone[var(l.lit) as usize]) {
            let x = f.lit(l.lit);
            match l.init {
                Init::Zero => self.sat.add_clause(&[-x]),
                Init::One => self.sat.add_clause(&[x]),
                Init::Expr(i) => {
                    let y = f.lit(i);
                    self.sat.add_clause(&[-x, y]);
                    self.sat.add_clause(&[x, -y]);
                }
                Init::Free => {}
            }
        }
    }
    /// The frame after `f`.
    pub(super) fn step(&mut self, g: &Aig, cone: &[bool], f: &Frame) -> Frame {
        let next: Vec<i32> = g
            .latches
            .iter()
            .map(|l| {
                if cone[var(l.lit) as usize] {
                    f.lit(l.next)
                } else {
                    0
                }
            })
            .collect();
        self.frame(g, cone, Some(&next))
    }
    /// A literal true when some bad output is true in `f`.
    pub(super) fn any_bad(&mut self, g: &Aig, f: &Frame) -> i32 {
        let any = self.fresh();
        let mut or = vec![-any];
        or.extend(g.bads.iter().map(|&b| f.lit(b)));
        self.sat.add_clause(&or);
        // and back: any <- each bad, so that -any means no bad.
        for &b in &g.bads {
            self.sat.add_clause(&[any, -f.lit(b)]);
        }
        any
    }
}

/// Init and consecution: `inv` holds in every reachable state.
fn check_inductive(
    g: &Aig,
    cone: &[bool],
    inv: &[Clause],
    new_sat: &dyn Fn() -> Box<dyn Sat>,
) -> Result<(), String> {
    let mut e = Enc::new(new_sat());
    let f0 = e.frame(g, cone, None);
    e.init(g, cone, &f0);
    e.constraints(g, &f0);
    let s = e.violate_inv(&f0, inv);
    e.unsat(&[s], "init")?;

    let mut e = Enc::new(new_sat());
    let f0 = e.frame(g, cone, None);
    e.assert_inv(&f0, inv);
    e.constraints(g, &f0);
    let f1 = e.step(g, cone, &f0);
    e.constraints(g, &f1);
    let s = e.violate_inv(&f1, inv);
    e.unsat(&[s], "consecution")
}

/// Validate that every literal in `inv` refers to a valid state/aux variable in
/// `0 .. g.nodes.len() + aux_len` (only `Node::Const` or `Node::Latch` for
/// variables `< g.nodes.len()`, or [`OK`] when `allow_ok` is true).
fn validate_inv_lits(
    g: &Aig,
    aux_len: usize,
    inv: &[Clause],
    allow_ok: bool,
) -> Result<(), String> {
    let n = g.nodes.len();
    let limit = n
        .checked_add(aux_len)
        .ok_or_else(|| "invariant variable limit overflow".to_string())?;
    for &l in inv.iter().flatten() {
        if allow_ok && (l | 1 == OK | 1) {
            continue;
        }
        let v = var(l) as usize;
        if v >= limit {
            return Err(format!(
                "invariant literal {l} (var {v}) out of range (limit {limit})"
            ));
        }
        if v < n && !matches!(g.nodes[v], Node::Const | Node::Latch) {
            return Err(format!(
                "invariant literal {l} (var {v}) is not a state node ({:?})",
                g.nodes[v]
            ));
        }
    }
    Ok(())
}

/// Check that `inv` (possibly referencing pure-state `aux_ands`) is an
/// inductive invariant of `g` that excludes every bad state.
pub fn check_circuit(
    g: &Aig,
    aux_ands: &[(Lit, Lit)],
    inv: &[Clause],
    new_sat: &dyn Fn() -> Box<dyn Sat>,
) -> Result<(), String> {
    validate_aux_ands(g, aux_ands, false)?;
    validate_inv_lits(g, aux_ands.len(), inv, false)?;
    let cone = cone_with_aux(g, aux_ands, inv);
    // Init.
    let mut e = Enc::new(new_sat());
    let mut f0 = e.frame(g, &cone, None);
    e.extend_aux(&mut f0, aux_ands, 1);
    e.init(g, &cone, &f0);
    e.constraints(g, &f0);
    let s = e.violate_inv(&f0, inv);
    e.unsat(&[s], "init")?;
    // Consecution.
    let mut e = Enc::new(new_sat());
    let mut f0 = e.frame(g, &cone, None);
    e.extend_aux(&mut f0, aux_ands, 1);
    e.assert_inv(&f0, inv);
    e.constraints(g, &f0);
    let mut f1 = e.step(g, &cone, &f0);
    e.extend_aux(&mut f1, aux_ands, 1);
    e.constraints(g, &f1);
    let s = e.violate_inv(&f1, inv);
    e.unsat(&[s], "consecution")?;
    // Safety.
    let mut e = Enc::new(new_sat());
    let mut f0 = e.frame(g, &cone, None);
    e.extend_aux(&mut f0, aux_ands, 1);
    e.assert_inv(&f0, inv);
    e.constraints(g, &f0);
    let any = e.any_bad(g, &f0);
    e.unsat(&[any], "safety")
}

/// Check that `inv` (possibly referencing pure-state `aux_ands` and [`OK`])
/// is a 2-step folded invariant of `g`.
pub fn check_folded_circuit(
    g: &Aig,
    aux_ands: &[(Lit, Lit)],
    inv: &[Clause],
    new_sat: &dyn Fn() -> Box<dyn Sat>,
) -> Result<(), String> {
    validate_aux_ands(g, aux_ands, true)?;
    validate_inv_lits(g, aux_ands.len(), inv, true)?;
    let cone = cone_with_aux(g, aux_ands, inv);
    // Init.
    let mut e = Enc::new(new_sat());
    let mut f0 = e.frame(g, &cone, None);
    e.extend_aux(&mut f0, aux_ands, 1);
    e.init(g, &cone, &f0);
    e.constraints(g, &f0);
    let s = e.violate_inv_ok(&f0, inv, 1);
    e.unsat(&[s], "init")?;
    // 2-step consecution.
    let mut e = Enc::new(new_sat());
    let mut f0 = e.frame(g, &cone, None);
    e.extend_aux(&mut f0, aux_ands, 1);
    e.assert_inv_ok(&f0, inv, 1);
    e.constraints(g, &f0);
    let f1 = e.step(g, &cone, &f0);
    e.constraints(g, &f1);
    let mut f2 = e.step(g, &cone, &f1);
    e.extend_aux(&mut f2, aux_ands, 1);
    e.constraints(g, &f2);
    let s = e.violate_inv_ok(&f2, inv, 1);
    e.unsat(&[s], "consecution")?;
    // Safety now and one step on.
    let mut e = Enc::new(new_sat());
    let mut f0 = e.frame(g, &cone, None);
    e.extend_aux(&mut f0, aux_ands, 1);
    e.assert_inv_ok(&f0, inv, 1);
    e.constraints(g, &f0);
    let bad0 = e.any_bad(g, &f0);
    e.unsat(&[bad0], "safety")?;
    let f1 = e.step(g, &cone, &f0);
    e.constraints(g, &f1);
    let bad1 = e.any_bad(g, &f1);
    e.unsat(&[bad1], "safety in the second half-step")
}

/// Verify that `aux_ands` is acyclic and depends only on `Const`, `Latch`es
/// of `g` (plus `OK` when `allow_ok`), and earlier `aux_ands` (never inputs).
pub(crate) fn validate_aux_ands(
    g: &Aig,
    aux_ands: &[(Lit, Lit)],
    allow_ok: bool,
) -> Result<(), String> {
    let n = g.nodes.len();
    for (k, &(a, b)) in aux_ands.iter().enumerate() {
        let limit = n
            .checked_add(k)
            .ok_or_else(|| "aux_and variable limit overflow".to_string())?;
        for l in [a, b] {
            if allow_ok && (l | 1 == OK | 1) {
                continue;
            }
            let v = var(l) as usize;
            if v >= limit {
                return Err(format!("aux_and[{k}] references non-earlier variable {v}"));
            }
            if v < n && !matches!(g.nodes[v], Node::Const | Node::Latch) {
                return Err(format!(
                    "aux_and[{k}] references non-state node {v} ({:?})",
                    g.nodes[v]
                ));
            }
        }
    }
    Ok(())
}

/// Check that `inv` is an inductive invariant of `g` that excludes every
/// bad state. Each query gets a fresh solver from `new_sat`.
pub fn check(g: &Aig, inv: &[Clause], new_sat: &dyn Fn() -> Box<dyn Sat>) -> Result<(), String> {
    validate_inv_lits(g, 0, inv, false)?;
    let cone = cone(g, inv);
    check_inductive(g, &cone, inv, new_sat)?;
    let mut e = Enc::new(new_sat());
    let f0 = e.frame(g, &cone, None);
    e.assert_inv(&f0, inv);
    e.constraints(g, &f0);
    let any = e.any_bad(g, &f0);
    e.unsat(&[any], "safety")
}

/// Check a k-induction proof at depth `k` (k >= 1) on `g`: `inv` (the
/// strengthening, and what preprocessing assumed) is an inductive
/// invariant; no bad state is reachable in fewer than `k` steps; and on
/// every path of `k` good states that satisfy `inv` and differ pairwise,
/// the next state is good. The simple-path constraints are added lazily,
/// as the engine does, but with this file's own encoding.
///
/// Two states differ when they differ on some latch of the cone this
/// file computes itself on `g` (bad and constraint outputs and the
/// invariant's latches, through next states). The engine's own notion of
/// "differ" (the latches its preprocessing kept) is not taken on trust:
/// distinctness over fewer latches than the cone has would cut real
/// paths and could let a wrong proof pass. Where preprocessing merged or
/// fixed latches correctly, `inv` says so and is assumed in every frame,
/// so both notions agree and no correct proof is lost.
pub fn check_kind(
    g: &Aig,
    inv: &[Clause],
    k: usize,
    new_sat: &dyn Fn() -> Box<dyn Sat>,
    stop: &dyn Fn() -> bool,
) -> Result<(), String> {
    check_kind_paths(g, inv, true, k, new_sat, stop).map(|_| ())
}

/// [`check_kind`], returning how many pairs of states the step had to be
/// told to differ on: 0 means the proof holds without the simple-path
/// condition. Without `simple_path` no such constraint is ever added, so
/// the step must hold as it is (plain k-induction).
pub fn check_kind_paths(
    g: &Aig,
    inv: &[Clause],
    simple_path: bool,
    k: usize,
    new_sat: &dyn Fn() -> Box<dyn Sat>,
    stop: &dyn Fn() -> bool,
) -> Result<usize, String> {
    if k == 0 {
        return Err("k-induction at depth 0".into());
    }
    if k.checked_add(1).is_none() {
        return Err("k-induction depth overflow".into());
    }
    validate_inv_lits(g, 0, inv, false)?;
    let cone = cone(g, inv);
    let state: Vec<Lit> = g
        .latches
        .iter()
        .map(|l| l.lit)
        .filter(|&l| cone[var(l) as usize])
        .collect();
    let reps = &state[..];
    check_inductive(g, &cone, inv, new_sat)?;

    // Base: no bad state in frames 0..k-1 from the initial states.
    let mut e = Enc::new(new_sat());
    let mut f = e.frame(g, &cone, None);
    e.init(g, &cone, &f);
    for j in 0..k {
        if stop() {
            return Err("base check stopped".into());
        }
        if j > 0 {
            f = e.step(g, &cone, &f);
        }
        e.constraints(g, &f);
        let bad = e.any_bad(g, &f);
        e.unsat(&[bad], "base")?;
        e.sat.add_clause(&[-bad]);
    }

    // Step: frames 0..k-1 good and in inv, frame k bad.
    let mut e = Enc::new(new_sat());
    let mut frames = vec![e.frame(g, &cone, None)];
    for j in 0..=k {
        if j > 0 {
            let f = e.step(g, &cone, &frames[j - 1]);
            frames.push(f);
        }
        let f = &frames[j];
        e.assert_inv(f, inv);
        e.constraints(g, f);
    }
    for f in &frames[..k] {
        let bad = e.any_bad(g, f);
        e.sat.add_clause(&[-bad]);
    }
    let bad = e.any_bad(g, &frames[k]);
    let mut differ = 0;
    loop {
        if stop() {
            return Err("step check stopped".into());
        }
        match e.sat.solve(&[bad]) {
            Answer::Unsat => return Ok(differ),
            Answer::Unknown => return Err("step check stopped".into()),
            Answer::Sat if !simple_path => return Err("step fails".into()),
            Answer::Sat => {}
        }
        differ += 1;
        // Two equal states on the path: require them to differ.
        let val = |f: &Frame, e: &Enc| -> Vec<bool> {
            reps.iter().map(|&r| e.sat.value(f.lit(r))).collect()
        };
        let vals: Vec<Vec<bool>> = frames.iter().map(|f| val(f, &e)).collect();
        let pair = (0..=k)
            .flat_map(|i| (i + 1..=k).map(move |j| (i, j)))
            .find(|&(i, j)| vals[i] == vals[j]);
        let Some((i, j)) = pair else {
            return Err("step fails".into());
        };
        let mut or = Vec::new();
        for &r in reps {
            let (x, y) = (frames[i].lit(r), frames[j].lit(r));
            let d = e.fresh();
            // d -> x != y
            e.sat.add_clause(&[-d, x, y]);
            e.sat.add_clause(&[-d, -x, -y]);
            or.push(d);
        }
        e.sat.add_clause(&or);
    }
}

/// Check the invariant of a clock-folded model (`preprocess::fold_clock`)
/// on `g` as loaded. `inv` is over `g`'s latches and [`OK`]; it must
/// contain the clock's phase as a unit clause (the fold's latch map gives
/// it). One step of the folded model is two of `g`, so the invariant is
/// checked as a 2-step one, on the states of the clock's initial phase:
///
/// - **Init:** every initial state satisfies it (with OK true).
/// - **Consecution:** from a state that satisfies it (OK true) and the
///   constraints, two constraint-meeting steps on, it holds again in a
///   state that meets the constraints (OK true again).
/// - **Safety:** such a state is not bad, and neither is its successor
///   when the successor meets the constraints.
///
/// Then every state on a path that keeps the constraints is good: even
/// steps by induction over pairs of steps, odd steps by the second half
/// of safety.
pub fn check_folded(
    g: &Aig,
    inv: &[Clause],
    new_sat: &dyn Fn() -> Box<dyn Sat>,
) -> Result<(), String> {
    validate_inv_lits(g, 0, inv, true)?;
    let cone = cone(g, inv);
    check_folded_inductive(g, &cone, inv, new_sat)?;

    // Safety now, and one step on.
    let mut e = Enc::new(new_sat());
    let f0 = e.frame(g, &cone, None);
    e.assert_inv_ok(&f0, inv, 1);
    e.constraints(g, &f0);
    let bad0 = e.any_bad(g, &f0);
    e.unsat(&[bad0], "safety")?;
    let f1 = e.step(g, &cone, &f0);
    e.constraints(g, &f1);
    let bad1 = e.any_bad(g, &f1);
    e.unsat(&[bad1], "safety in the second half-step")
}

/// Init and 2-step consecution of [`check_folded`].
fn check_folded_inductive(
    g: &Aig,
    cone: &[bool],
    inv: &[Clause],
    new_sat: &dyn Fn() -> Box<dyn Sat>,
) -> Result<(), String> {
    let cone = cone.to_vec();
    // Init.
    let mut e = Enc::new(new_sat());
    let f0 = e.frame(g, &cone, None);
    e.init(g, &cone, &f0);
    e.constraints(g, &f0);
    let s = e.violate_inv_ok(&f0, inv, 1);
    e.unsat(&[s], "init")?;

    // Consecution over two steps.
    let mut e = Enc::new(new_sat());
    let f0 = e.frame(g, &cone, None);
    e.assert_inv_ok(&f0, inv, 1);
    e.constraints(g, &f0);
    let f1 = e.step(g, &cone, &f0);
    e.constraints(g, &f1);
    let f2 = e.step(g, &cone, &f1);
    // As in the 1-step check, the invariant only has to hold in states
    // that meet the constraints, and both steps into it must have met
    // them (so OK is true there). Houdini's lemmas are proved in exactly
    // this sense: its two frames both carry the constraints.
    e.constraints(g, &f2);
    let s = e.violate_inv_ok(&f2, inv, 1);
    e.unsat(&[s], "consecution")
}

/// Check a k-induction proof made on the clock-folded model at depth `k`
/// (k >= 1), on `g` as loaded. One folded step is two loaded steps, and
/// folded states are the loaded states of the clock's initial phase, so:
///
/// - `inv` (the fold's latch map, scorr's merges and any strengthening,
///   with the clock's phase as a unit clause) is a 2-step invariant, as
///   in [`check_folded`];
/// - **base:** from the initial states no bad state is reachable in
///   loaded steps `0..2k`, with the constraints held up to the bad step;
/// - **step:** on every loaded path `x0 .. x(2k+1)` that meets the
///   constraints in steps `0..=2k`, has `inv` in the even states, no bad
///   state in steps `0..2k` and pairwise different even states, neither
///   `x(2k)` is bad nor `x(2k+1)` is bad while meeting the constraints.
///
/// As in [`check_kind`], states differ on some latch of the cone computed
/// here, not on a list from the engine.
pub fn check_kind_folded(
    g: &Aig,
    inv: &[Clause],
    k: usize,
    new_sat: &dyn Fn() -> Box<dyn Sat>,
    stop: &dyn Fn() -> bool,
) -> Result<usize, String> {
    check_kind_folded_paths(g, inv, true, k, new_sat, stop)
}

/// [`check_kind_folded`], with `simple_path` controlling whether pairwise
/// even-state distinctness constraints may be added to close the step.
pub fn check_kind_folded_paths(
    g: &Aig,
    inv: &[Clause],
    simple_path: bool,
    k: usize,
    new_sat: &dyn Fn() -> Box<dyn Sat>,
    stop: &dyn Fn() -> bool,
) -> Result<usize, String> {
    if k == 0 {
        return Err("k-induction at depth 0".into());
    }
    let two_k = k
        .checked_mul(2)
        .ok_or_else(|| "k-induction folded depth overflow".to_string())?;
    let two_k_plus_1 = two_k
        .checked_add(1)
        .ok_or_else(|| "k-induction folded depth overflow".to_string())?;
    if two_k.checked_add(2).is_none() {
        return Err("k-induction folded depth overflow".into());
    }
    validate_inv_lits(g, 0, inv, true)?;
    let cone = cone(g, inv);
    let state: Vec<Lit> = g
        .latches
        .iter()
        .map(|l| l.lit)
        .filter(|&l| cone[var(l) as usize])
        .collect();
    check_folded_inductive(g, &cone, inv, new_sat)?;

    // Base: no bad state in loaded steps 0..2k from the initial states.
    let mut e = Enc::new(new_sat());
    let mut f = e.frame(g, &cone, None);
    e.init(g, &cone, &f);
    for j in 0..two_k {
        if stop() {
            return Err("base check stopped".into());
        }
        if j > 0 {
            f = e.step(g, &cone, &f);
        }
        e.constraints(g, &f);
        let bad = e.any_bad(g, &f);
        e.unsat(&[bad], "base")?;
        e.sat.add_clause(&[-bad]);
    }

    // Step.
    let mut e = Enc::new(new_sat());
    let mut frames = vec![e.frame(g, &cone, None)];
    for j in 1..=two_k_plus_1 {
        let f = e.step(g, &cone, &frames[j - 1]);
        frames.push(f);
    }
    for (j, f) in frames.iter().enumerate() {
        if j % 2 == 0 {
            e.assert_inv_ok(f, inv, 1);
        }
        if j <= two_k {
            e.constraints(g, f);
        }
        if j < two_k {
            let bad = e.any_bad(g, f);
            e.sat.add_clause(&[-bad]);
        }
    }
    // bad(2k), or bad(2k+1) with that step's constraints.
    let bad0 = e.any_bad(g, &frames[two_k]);
    let bad1 = e.any_bad(g, &frames[two_k_plus_1]);
    let late = e.fresh();
    e.sat.add_clause(&[-late, bad1]);
    for &c in &g.constraints {
        let l = frames[two_k_plus_1].lit(c);
        e.sat.add_clause(&[-late, l]);
    }
    let goal = e.fresh();
    e.sat.add_clause(&[-goal, bad0, late]);
    let even: Vec<usize> = (0..=k).map(|j| 2 * j).collect();
    let mut differ = 0;
    loop {
        if stop() {
            return Err("step check stopped".into());
        }
        match e.sat.solve(&[goal]) {
            Answer::Unsat => return Ok(differ),
            Answer::Unknown => return Err("step check stopped".into()),
            Answer::Sat if !simple_path => return Err("step fails".into()),
            Answer::Sat => {}
        }
        differ += 1;
        let vals: Vec<Vec<bool>> = even
            .iter()
            .map(|&j| {
                state
                    .iter()
                    .map(|&r| e.sat.value(frames[j].lit(r)))
                    .collect()
            })
            .collect();
        let pair = (0..=k)
            .flat_map(|i| (i + 1..=k).map(move |j| (i, j)))
            .find(|&(i, j)| vals[i] == vals[j]);
        let Some((i, j)) = pair else {
            return Err("step fails".into());
        };
        let (fi, fj) = (even[i], even[j]);
        let mut or = Vec::new();
        for &r in &state {
            let (x, y) = (frames[fi].lit(r), frames[fj].lit(r));
            let d = e.fresh();
            e.sat.add_clause(&[-d, x, y]);
            e.sat.add_clause(&[-d, -x, -y]);
            or.push(d);
        }
        e.sat.add_clause(&or);
    }
}
