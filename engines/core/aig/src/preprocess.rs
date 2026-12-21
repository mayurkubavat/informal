//! Model simplification before any engine runs, in the order the round-2
//! research recommends porting from ABC / rIC3: cone of influence and
//! constant propagation first (this module), structural hashing on the way
//! (every rebuilt AND goes through [`Aig::and`]); DAG-CNF elimination,
//! fraiging and rewriting come later.

use crate::{is_neg, var, Aig, Init, Lit, Node, FALSE, TRUE};

/// Before/after size statistics emitted by [`simplify`] and [`simplify_maps`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stats {
    /// Number of latches before simplification.
    pub latches_before: usize,
    /// Number of latches after simplification.
    pub latches_after: usize,
    /// Number of AND gates before simplification.
    pub ands_before: usize,
    /// Number of AND gates after simplification.
    pub ands_after: usize,
    /// Number of primary inputs before simplification.
    pub inputs_before: usize,
    /// Number of primary inputs after simplification.
    pub inputs_after: usize,
    /// Number of latches proven sequentially constant and folded away.
    pub constant_latches: usize,
}

/// Ternary value: Some(bool) known, None unknown.
type T = Option<bool>;

fn t_and(a: T, b: T) -> T {
    match (a, b) {
        (Some(false), _) | (_, Some(false)) => Some(false),
        (Some(true), Some(true)) => Some(true),
        _ => None,
    }
}

/// Latches that keep their initial value forever: assume every latch with
/// a constant init is stuck there, simulate one step with inputs unknown,
/// drop the ones whose next value differs, and repeat to a fixpoint.
/// Returns `None` if `stop()` triggers mid-fixpoint.
fn constant_latches_until(g: &Aig, stop: &dyn Fn() -> bool) -> Option<Vec<Option<bool>>> {
    let mut stuck: Vec<Option<bool>> = g
        .latches
        .iter()
        .map(|l| match l.init {
            Init::Zero => Some(false),
            Init::One => Some(true),
            _ => None,
        })
        .collect();
    let index: std::collections::HashMap<u32, usize> = g
        .latches
        .iter()
        .enumerate()
        .map(|(i, l)| (var(l.lit), i))
        .collect();
    let mut vals: Vec<T> = vec![None; g.nodes.len()];
    loop {
        if stop() {
            return None;
        }
        for (v, n) in g.nodes.iter().enumerate() {
            if (v & 4095) == 0 && stop() {
                return None;
            }
            vals[v] = match *n {
                Node::Const => Some(false),
                Node::Input => None,
                Node::Latch => stuck[index[&(v as u32)]],
                Node::And(a, b) => t_and(lit_t(&vals, a), lit_t(&vals, b)),
            };
        }
        let mut changed = false;
        for (i, l) in g.latches.iter().enumerate() {
            if let Some(c) = stuck[i] {
                if lit_t(&vals, l.next) != Some(c) {
                    stuck[i] = None;
                    changed = true;
                }
            }
        }
        if !changed {
            return Some(stuck);
        }
    }
}

fn lit_t(vals: &[T], l: Lit) -> T {
    vals[var(l) as usize].map(|b| b ^ is_neg(l))
}

/// For each latch of a model, by index: the literal of the simplified model
/// that always has the same value (a latch literal, possibly negated, or a
/// constant), or `None` for a latch that was dropped from the cone. A
/// certificate checker uses it to carry an invariant back to the original.
pub type LatchMap = Vec<Option<Lit>>;

/// The map from `g`'s latches to `c`'s literals when `b` was made from `g`
/// by `ab` and `c` from `b` by `bc`.
pub fn compose(ab: &[Option<Lit>], b: &Aig, bc: &[Option<Lit>]) -> LatchMap {
    let index: std::collections::HashMap<u32, usize> = b
        .latches
        .iter()
        .enumerate()
        .map(|(i, l)| (var(l.lit), i))
        .collect();
    ab.iter()
        .map(|&l| {
            let l = l?;
            if l == TRUE || l == FALSE {
                return Some(l);
            }
            bc[*index.get(&var(l))?].map(|x| x ^ (l & 1))
        })
        .collect()
}

/// Cone of influence of the bad and constraint outputs, constant latches
/// replaced by their value, and the rest rebuilt with structural hashing.
pub fn simplify(g: &Aig) -> (Aig, Stats) {
    let (out, stats, _) = simplify_map(g);
    (out, stats)
}

/// [`simplify`], also returning the [`LatchMap`] from `g` to the result.
pub fn simplify_map(g: &Aig) -> (Aig, Stats, LatchMap) {
    let (out, stats, lmap, _) = simplify_maps(g);
    (out, stats, lmap)
}

/// For each input of a model, by index: the input literal of the
/// simplified model that it became, or `None` when it fell out of the
/// cone (any value will do for it in a trace).
pub type InputMap = Vec<Option<Lit>>;

/// The input map from `g` to `c` through `b` (see [`compose`]).
pub fn compose_inputs(ab: &[Option<Lit>], b: &Aig, bc: &[Option<Lit>]) -> InputMap {
    let index: std::collections::HashMap<u32, usize> = b
        .inputs
        .iter()
        .enumerate()
        .map(|(i, &l)| (var(l), i))
        .collect();
    ab.iter()
        .map(|&l| {
            let l = l?;
            bc[*index.get(&var(l))?].map(|x| x ^ (l & 1))
        })
        .collect()
}

/// [`simplify`] with a cooperative stop predicate (`None` if cancelled).
pub fn simplify_until(g: &Aig, stop: &dyn Fn() -> bool) -> Option<(Aig, Stats)> {
    let (out, stats, _, _) = simplify_maps_until(g, stop)?;
    Some((out, stats))
}

/// [`simplify`] with both the [`LatchMap`] and the [`InputMap`].
pub fn simplify_maps(g: &Aig) -> (Aig, Stats, LatchMap, InputMap) {
    simplify_maps_until(g, &|| false).expect("non-cancelling simplify_maps cannot abort")
}

/// [`simplify_maps`] with a cooperative stop predicate polled during constant
/// latch fixpoint propagation, COI traversal, and structural hash rebuild.
/// Returns `None` when `stop()` becomes true.
pub fn simplify_maps_until(
    g: &Aig,
    stop: &dyn Fn() -> bool,
) -> Option<(Aig, Stats, LatchMap, InputMap)> {
    let stuck = constant_latches_until(g, stop)?;
    let mut stats = Stats {
        latches_before: g.latches.len(),
        ands_before: g.num_ands(),
        inputs_before: g.inputs.len(),
        constant_latches: stuck.iter().filter(|s| s.is_some()).count(),
        ..Default::default()
    };
    let latch_of: std::collections::HashMap<u32, usize> = g
        .latches
        .iter()
        .enumerate()
        .map(|(i, l)| (var(l.lit), i))
        .collect();

    // Cone of influence over the original graph.
    let mut need = vec![false; g.nodes.len()];
    let mut stack: Vec<u32> = g
        .bads
        .iter()
        .chain(&g.constraints)
        .chain(&g.fairness)
        .chain(g.justice.iter().flatten())
        .map(|&l| var(l))
        .collect();
    let mut pops = 0usize;
    while let Some(v) = stack.pop() {
        pops += 1;
        if (pops & 4095) == 0 && stop() {
            return None;
        }
        if std::mem::replace(&mut need[v as usize], true) {
            continue;
        }
        match g.nodes[v as usize] {
            Node::And(a, b) => stack.extend([var(a), var(b)]),
            Node::Latch => {
                let i = latch_of[&v];
                if stuck[i].is_none() {
                    let l = &g.latches[i];
                    stack.push(var(l.next));
                    if let Init::Expr(e) = l.init {
                        stack.push(var(e));
                    }
                }
            }
            _ => {}
        }
    }

    // Rebuild in node order; latch next functions are attached at the end.
    let mut out = Aig::new();
    let mut map = vec![FALSE; g.nodes.len()];
    let mut new_latches = Vec::new();
    for (v, n) in g.nodes.iter().enumerate() {
        if (v & 4095) == 0 && stop() {
            return None;
        }
        if !need[v] {
            continue;
        }
        map[v] = match *n {
            Node::Const => FALSE,
            Node::Input => {
                let l = out.input();
                if let Some(name) = g.names.get(&(v as u32)) {
                    out.names.insert(var(l), name.clone());
                }
                l
            }
            Node::Latch => {
                let i = latch_of[&(v as u32)];
                match stuck[i] {
                    Some(c) => {
                        if c {
                            TRUE
                        } else {
                            FALSE
                        }
                    }
                    None => {
                        // Expr inits are remapped below, once their cone exists.
                        let init = match g.latches[i].init {
                            Init::Expr(_) => Init::Free,
                            other => other,
                        };
                        let l = out.latch(init);
                        if let Some(name) = g.names.get(&(v as u32)) {
                            out.names.insert(var(l), name.clone());
                        }
                        new_latches.push((i, l));
                        l
                    }
                }
            }
            Node::And(a, b) => {
                let (x, y) = (
                    map[var(a) as usize] ^ (a & 1),
                    map[var(b) as usize] ^ (b & 1),
                );
                out.and(x, y)
            }
        };
    }
    let m = |map: &[Lit], l: Lit| map[var(l) as usize] ^ (l & 1);
    for (i, l) in new_latches {
        let old = &g.latches[i];
        out.set_next(l, m(&map, old.next));
        if let Init::Expr(e) = old.init {
            let e = m(&map, e);
            let init = match e {
                FALSE => Init::Zero,
                TRUE => Init::One,
                _ => Init::Expr(e),
            };
            out.set_init(l, init);
        }
    }
    out.bads = g.bads.iter().map(|&b| m(&map, b)).collect();
    // Constraints that became true carry no information.
    out.constraints = g
        .constraints
        .iter()
        .map(|&c| m(&map, c))
        .filter(|&c| c != TRUE)
        .collect();
    out.justice = g
        .justice
        .iter()
        .map(|j| j.iter().map(|&l| m(&map, l)).collect())
        .collect();
    out.fairness = g
        .fairness
        .iter()
        .map(|&f| m(&map, f))
        .filter(|&f| f != TRUE)
        .collect();
    stats.latches_after = out.latches.len();
    stats.ands_after = out.num_ands();
    stats.inputs_after = out.inputs.len();
    let lmap = g
        .latches
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let v = var(l.lit) as usize;
            if need[v] {
                Some(map[v])
            } else {
                stuck[i].map(|c| if c { TRUE } else { FALSE })
            }
        })
        .collect();
    let imap = g
        .inputs
        .iter()
        .map(|&i| {
            let v = var(i) as usize;
            need[v].then(|| map[v] ^ (i & 1))
        })
        .collect();
    Some((out, stats, lmap, imap))
}

/// What [`fold_clock`] did, for certificates on the model as loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fold {
    /// Index (in the loaded model's latches) of the clock latch.
    pub clock: usize,
    /// The clock's value in the states the folded model keeps (its init).
    pub phase: bool,
    /// The folded model's "constraints held in the last half-step" latch,
    /// when the model has constraints.
    pub ok: Option<Lit>,
}

/// Fold a free-running clock (H17 in docs/ic3-research.md). A latch with
/// a constant init and `next = NOT self` splits the reachable states
/// into two phases that alternate, so the model can be checked two steps
/// at a time on the initial phase alone. The result has the same latches
/// minus the clock (now a constant), two copies of the inputs, and one
/// step of it is two steps of `g`:
///
/// - next: the next-state functions applied twice;
/// - bad: bad in the first half-step, or bad in the second with the
///   second half-step's constraints holding;
/// - constraints: the first half-step's, plus a new latch `ok` (init 1)
///   that remembers whether the second half-step's constraints held, so a
///   path that broke them is cut off one step later and no real
///   counterexample is lost.
///
/// `None` when there is no such latch (or an init is not a constant).
/// The maps send the loaded model's latches and inputs to the folded
/// model's (inputs: the first half-step's copy).
pub fn fold_clock(g: &Aig) -> Option<(Aig, Fold, LatchMap, InputMap)> {
    if !g.justice.is_empty()
        || !g.fairness.is_empty()
        || g.latches.iter().any(|l| matches!(l.init, Init::Expr(_)))
    {
        return None;
    }
    let clock = g
        .latches
        .iter()
        .position(|l| l.next == (l.lit ^ 1) && matches!(l.init, Init::Zero | Init::One))?;
    let phase = g.latches[clock].init == Init::One;
    let konst = |b: bool| if b { TRUE } else { FALSE };
    let latch_of: std::collections::HashMap<u32, usize> = g
        .latches
        .iter()
        .enumerate()
        .map(|(i, l)| (var(l.lit), i))
        .collect();
    let m = |map: &[Lit], l: Lit| map[var(l) as usize] ^ (l & 1);

    let mut out = Aig::new();
    // First half-step: the state is the folded model's own.
    let mut m1 = vec![FALSE; g.nodes.len()];
    let mut new_latch: Vec<Option<Lit>> = vec![None; g.latches.len()];
    for (v, n) in g.nodes.iter().enumerate() {
        m1[v] = match *n {
            Node::Const => FALSE,
            Node::Input => {
                let l = out.input();
                if let Some(name) = g.names.get(&(v as u32)) {
                    out.names.insert(var(l), name.clone());
                }
                l
            }
            Node::Latch => {
                let i = latch_of[&(v as u32)];
                if i == clock {
                    konst(phase)
                } else {
                    let l = out.latch(g.latches[i].init);
                    if let Some(name) = g.names.get(&(v as u32)) {
                        out.names.insert(var(l), name.clone());
                    }
                    new_latch[i] = Some(l);
                    l
                }
            }
            Node::And(a, b) => {
                let (x, y) = (m(&m1, a), m(&m1, b));
                out.and(x, y)
            }
        };
    }
    // Second half-step: the state is the first one's next state.
    let mid: Vec<Lit> = g.latches.iter().map(|l| m(&m1, l.next)).collect();
    let mut m2 = vec![FALSE; g.nodes.len()];
    for (v, n) in g.nodes.iter().enumerate() {
        m2[v] = match *n {
            Node::Const => FALSE,
            Node::Input => out.input(),
            Node::Latch => mid[latch_of[&(v as u32)]],
            Node::And(a, b) => {
                let (x, y) = (m(&m2, a), m(&m2, b));
                out.and(x, y)
            }
        };
    }
    for (i, l) in g.latches.iter().enumerate() {
        if let Some(nl) = new_latch[i] {
            out.set_next(nl, m(&m2, l.next));
        }
    }
    let c2: Vec<Lit> = g.constraints.iter().map(|&c| m(&m2, c)).collect();
    let c2_all = out.and_all(&c2);
    out.constraints = g
        .constraints
        .iter()
        .map(|&c| m(&m1, c))
        .filter(|&c| c != TRUE)
        .collect();
    let ok = if g.constraints.is_empty() {
        None
    } else {
        let ok = out.latch(Init::One);
        out.set_next(ok, c2_all);
        out.constraints.push(ok);
        Some(ok)
    };
    out.bads = g
        .bads
        .iter()
        .map(|&b| {
            let (b1, b2) = (m(&m1, b), m(&m2, b));
            let late = out.and(b2, c2_all);
            out.or(b1, late)
        })
        .collect();
    let lmap = (0..g.latches.len())
        .map(|i| {
            if i == clock {
                Some(konst(phase))
            } else {
                new_latch[i]
            }
        })
        .collect();
    let imap = g.inputs.iter().map(|&i| Some(m(&m1, i))).collect();
    Some((out, Fold { clock, phase, ok }, lmap, imap))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::neg;

    #[test]
    fn drops_cone_and_constant_latches() {
        let mut g = Aig::new();
        let a = g.input();
        let unused = g.input();
        // `stuck` starts at 0 and stays 0: next = stuck & a.
        let stuck = g.latch(Init::Zero);
        let n = g.and(stuck, a);
        g.set_next(stuck, n);
        // `t` toggles.
        let t = g.latch(Init::Zero);
        g.set_next(t, neg(t));
        // Dead logic.
        let _ = g.and(unused, a);
        let bad = g.or(stuck, t);
        g.bads.push(bad);
        let (s, st) = simplify(&g);
        assert_eq!(st.constant_latches, 1);
        assert_eq!(s.latches.len(), 1);
        assert_eq!(s.inputs.len(), 0, "{}", s.summary());
        assert_eq!(s.num_ands(), 0, "bad is just the toggle latch");
        assert_eq!(s.bads[0], s.latches[0].lit);
    }

    /// Random small models with a toggle latch: 2k steps of the model and
    /// k steps of its fold agree on every latch at even steps and on
    /// "a bad state was hit while every constraint so far held".
    #[test]
    fn folded_clock_matches_two_steps() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut rnd = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        for round in 0..300 {
            let mut g = Aig::new();
            let ins: Vec<Lit> = (0..3).map(|_| g.input()).collect();
            let clk = g.latch(if rnd(2) == 0 { Init::Zero } else { Init::One });
            let lats: Vec<Lit> = (0..4)
                .map(|_| g.latch(if rnd(2) == 0 { Init::Zero } else { Init::One }))
                .collect();
            let mut pool: Vec<Lit> = ins.iter().chain(&lats).copied().chain([clk]).collect();
            for _ in 0..12 {
                let a = pool[rnd(pool.len() as u64) as usize] ^ rnd(2) as Lit;
                let b = pool[rnd(pool.len() as u64) as usize] ^ rnd(2) as Lit;
                let x = g.and(a, b);
                pool.push(x);
            }
            let pick = |rnd: &mut dyn FnMut(u64) -> u64| {
                pool[rnd(pool.len() as u64) as usize] ^ rnd(2) as Lit
            };
            g.set_next(clk, neg(clk));
            for &l in &lats {
                let n = pick(&mut rnd);
                g.set_next(l, n);
            }
            let bad = pick(&mut rnd);
            g.bads.push(bad);
            if round % 2 == 0 {
                let (a, b) = (pick(&mut rnd), pick(&mut rnd));
                let c = g.or(a, b);
                g.constraints.push(c);
            }
            let (f, fold, lmap, _) = fold_clock(&g).expect("has a toggle latch");
            assert_eq!(fold.clock, 0);

            // Run both with the same random inputs.
            let steps = 6;
            let inputs: Vec<Vec<bool>> = (0..2 * steps)
                .map(|_| (0..3).map(|_| rnd(2) == 1).collect())
                .collect();
            let init = |l: &crate::Latch| l.init == Init::One;
            let mut st: Vec<bool> = g.latches.iter().map(init).collect();
            let mut alive = true;
            let mut hit = vec![false; steps];
            let mut even_states = Vec::new();
            for t in 0..2 * steps {
                if t % 2 == 0 {
                    even_states.push(st.clone());
                }
                let v = g.eval(|l| match g.inputs.iter().position(|&i| i == l) {
                    Some(i) => inputs[t][i],
                    None => st[g.latches.iter().position(|x| x.lit == l).unwrap()],
                });
                alive &= g.constraints.iter().all(|&c| crate::lit_val(&v, c));
                if alive && crate::lit_val(&v, bad) {
                    hit[t / 2] = true;
                }
                st = g
                    .latches
                    .iter()
                    .map(|l| crate::lit_val(&v, l.next))
                    .collect();
            }
            let mut fst: Vec<bool> = f.latches.iter().map(init).collect();
            let mut falive = true;
            for j in 0..steps {
                // Latches agree at even steps.
                for (i, m) in lmap.iter().enumerate() {
                    let want = even_states[j][i];
                    let got = match m.unwrap() {
                        TRUE => true,
                        FALSE => false,
                        l => fst[f.latches.iter().position(|x| x.lit == l).unwrap()],
                    };
                    if falive {
                        assert_eq!(got, want, "round {round} step {j} latch {i}");
                    }
                }
                let v = f.eval(|l| match f.inputs.iter().position(|&i| i == l) {
                    Some(i) if i < 3 => inputs[2 * j][i],
                    Some(i) => inputs[2 * j + 1][i - 3],
                    None => fst[f.latches.iter().position(|x| x.lit == l).unwrap()],
                });
                falive &= f.constraints.iter().all(|&c| crate::lit_val(&v, c));
                let fhit = falive && crate::lit_val(&v, f.bads[0]);
                assert_eq!(fhit, hit[j], "round {round} step {j} bad");
                fst = f
                    .latches
                    .iter()
                    .map(|l| crate::lit_val(&v, l.next))
                    .collect();
            }
        }
    }

    #[test]
    fn simplify_maps_until_honors_stop_predicate() {
        let mut g = Aig::new();
        let x = g.input();
        let q = g.latch(Init::Zero);
        let nx = g.and(x, q ^ 1);
        g.set_next(q, nx);
        g.bads.push(q);
        assert!(simplify_maps_until(&g, &|| true).is_none());
        let (s1, st1, lm1, im1) = simplify_maps_until(&g, &|| false).unwrap();
        let (s2, st2, lm2, im2) = simplify_maps(&g);
        assert_eq!(st1, st2);
        assert_eq!(lm1, lm2);
        assert_eq!(im1, im2);
        assert_eq!(s1.num_ands(), s2.num_ands());
    }

    #[test]
    fn fold_clock_rejects_models_with_justice_or_fairness() {
        let mut g = Aig::new();
        let clk = g.latch(Init::Zero);
        g.set_next(clk, neg(clk));
        g.justice.push(vec![clk]);
        assert!(fold_clock(&g).is_none());

        g.justice.clear();
        g.fairness.push(clk);
        assert!(fold_clock(&g).is_none());
    }
}
