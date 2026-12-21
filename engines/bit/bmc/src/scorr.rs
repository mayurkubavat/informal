//! Latch correspondence (van Eijk 1998; ABC's `scorr` restricted to
//! latches): find latches that are equal, opposite, or constant in every
//! reachable state, and merge each onto one representative.
//!
//! Candidates come from random simulation from the initial state. They
//! are then refined by 1-induction: assuming every candidate equality in
//! frame 0, a SAT model that breaks one in frame 1 splits the classes by
//! their frame-1 values, until no model exists. The surviving equalities
//! hold initially (all inits are constants) and are inductive together, so
//! they are invariants and merging keeps every verdict and counterexample
//! depth. The step assumes the constraints in frame 0 only: an equality
//! that needs them in frame 1 too may fail exactly where merging makes a
//! constraint hold that the original breaks. Uninitialized latches are simulated but never merged; runs that
//! break a constraint stop counting. Models with Btor2 expression inits
//! are left alone.

use crate::unroll::Unroll;
use informal_aig::preprocess::{InputMap, LatchMap};
use informal_aig::{is_neg, var, Aig, Init, Lit, Node, FALSE};
use informal_engine::RunContext;
use informal_sat::{Answer, Sat};
use std::collections::HashMap;

/// Simulation depth and rounds of 64 parallel runs.
const SIM_STEPS: usize = 128;
const SIM_ROUNDS: usize = 8;

/// Statistics and proved latch equalities returned by [`latch_correspondence`].
pub struct Stats {
    /// Total number of latches merged onto representatives or constants.
    pub merged: usize,
    /// Number of SAT refinement iterations executed.
    pub refinements: usize,
    /// The proved equalities, over the input model's literals: a merged
    /// latch and what it equals (its representative, possibly negated,
    /// or a constant). A certificate needs all of them, also the ones
    /// whose latches fall out of the cone once they are merged.
    pub equalities: Vec<(Lit, Lit)>,
}

/// One member of a class: AIG literal of the latch (or [`FALSE`] for the
/// constant) and whether it is the class representative's complement.
#[derive(Clone, Copy)]
struct Member {
    lit: Lit,
    phase: bool,
}

/// Simulate 64 runs for `steps` steps with random inputs, from the
/// initial states (`start` = None; uninitialized latches random) or from
/// one given state. Per latch and step its value word, and per step the
/// mask of runs that have kept every constraint so far.
pub(crate) fn simulate(
    g: &Aig,
    start: Option<&[bool]>,
    steps: usize,
    seed: u64,
) -> (Vec<Vec<u64>>, Vec<u64>) {
    let mut rng = informal_aig::XorShift64::new(seed);
    let mut rnd = move || rng.next_u64();
    let n = g.nodes.len();
    let mut vals = vec![0u64; n];
    let mut sig = vec![Vec::with_capacity(steps); g.latches.len()];
    let mut state: Vec<u64> = match start {
        Some(st) => st.iter().map(|&b| if b { !0 } else { 0 }).collect(),
        None => g
            .latches
            .iter()
            .map(|l| match l.init {
                Init::One => !0,
                Init::Zero => 0,
                _ => rnd(),
            })
            .collect(),
    };
    let w = |vals: &[u64], l: Lit| -> u64 {
        let x = vals[var(l) as usize];
        if is_neg(l) {
            !x
        } else {
            x
        }
    };
    let mut alive = !0u64;
    let mut live = Vec::with_capacity(steps);
    for _ in 0..steps {
        let mut li = 0;
        for v in 0..n {
            vals[v] = match g.nodes[v] {
                Node::Const => 0,
                Node::Input => rnd(),
                Node::Latch => {
                    li += 1;
                    state[li - 1]
                }
                Node::And(a, b) => w(&vals, a) & w(&vals, b),
            };
        }
        // Runs that break a constraint are dead from here on.
        for &c in &g.constraints {
            alive &= w(&vals, c);
        }
        live.push(alive);
        for (i, l) in g.latches.iter().enumerate() {
            sig[i].push(state[i]);
            state[i] = w(&vals, l.next);
        }
    }
    (sig, live)
}

/// Mix `x` into a pair of 64-bit hashes (128-bit rolling fingerprint).
#[inline]
fn mix_sig(h: &mut (u64, u64), x: u64) {
    h.0 = h.0.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ x;
    h.0 = h.0.rotate_left(27).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h.1 = h.1.wrapping_mul(0x94d0_49bb_1331_11eb) ^ x.wrapping_add(0x517c_c1b7_2722_0a95);
    h.1 = h.1.rotate_left(31).wrapping_mul(0x9e37_79b9_7f4a_7c15);
}

/// A member's rolling 128-bit signature over `sigs` masked by `live`.
fn signature_hash(m: &Member, row: &[usize], sigs: &[Vec<u64>], live: &[u64]) -> (u64, u64) {
    let mut h = (0u64, 0u64);
    let idx = row.get(var(m.lit) as usize).copied().unwrap_or(usize::MAX);
    if idx == usize::MAX {
        for _ in live {
            mix_sig(&mut h, 0);
        }
    } else {
        let flip = if m.phase { !0u64 } else { 0 };
        for (&x, &a) in sigs[idx].iter().zip(live) {
            mix_sig(&mut h, (x ^ flip) & a);
        }
    }
    h
}

/// Split classes by a per-member key (relative to the member's phase);
/// singletons drop out, and each new class is re-based on its first
/// member.
fn split<K: Eq + std::hash::Hash>(
    classes: Vec<Vec<Member>>,
    key: impl Fn(&Member) -> K,
) -> Vec<Vec<Member>> {
    let mut next = Vec::new();
    for c in classes {
        let mut groups: Vec<Vec<Member>> = Vec::new();
        let mut index: HashMap<K, usize> = HashMap::with_capacity(c.len().min(64));
        for m in c {
            let k = key(&m);
            match index.entry(k) {
                std::collections::hash_map::Entry::Occupied(e) => {
                    groups[*e.get()].push(m);
                }
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(groups.len());
                    groups.push(vec![m]);
                }
            }
        }
        for mut g in groups {
            if g.len() > 1 {
                let p0 = g[0].phase;
                for m in g.iter_mut() {
                    m.phase ^= p0;
                }
                next.push(g);
            }
        }
    }
    next
}

/// Dense table `var(latch.lit) -> index in g.latches` (`usize::MAX` for non-latches).
fn latch_rows(g: &Aig) -> Vec<usize> {
    let mut row = vec![usize::MAX; g.nodes.len()];
    for (i, l) in g.latches.iter().enumerate() {
        row[var(l.lit) as usize] = i;
    }
    row
}

/// Classes of candidates; the first member of each is the representative
/// (the constant when the class has one, else the lowest latch).
///
/// Uses streaming 128-bit fingerprints (zero per-step signature buffers) and
/// stops simulation early if `sim_deadline` or `ctx` expires so `refine` keeps
/// budget even on large folded cones.
fn candidates(g: &Aig, row: &[usize], ctx: &RunContext) -> Vec<Vec<Member>> {
    let now = std::time::Instant::now();
    let left = ctx.deadline.saturating_duration_since(now);
    // Reserve at least half of scorr's budget for SAT refinement.
    let sim_deadline = now + left / 2;

    let n = g.nodes.len();
    let nl = g.latches.len();
    let mut vals = vec![0u64; n];
    let mut state = vec![0u64; nl];
    let flips: Vec<u64> = g
        .latches
        .iter()
        .map(|l| if l.init == Init::One { !0u64 } else { 0 })
        .collect();
    let mut hashes = vec![(0u64, 0u64); nl];
    let mut const_hash = (0u64, 0u64);

    let w = |vals: &[u64], l: Lit| -> u64 {
        let x = vals[var(l) as usize];
        if is_neg(l) {
            !x
        } else {
            x
        }
    };

    'rounds: for r in 0..SIM_ROUNDS {
        if r > 0 && (ctx.should_stop() || std::time::Instant::now() >= sim_deadline) {
            break;
        }
        let mut rng = informal_aig::XorShift64::new(0x9e37_79b9_7f4a_7c15u64 ^ r as u64);
        let mut rnd = || rng.next_u64();
        for (i, l) in g.latches.iter().enumerate() {
            state[i] = match l.init {
                Init::One => !0,
                Init::Zero => 0,
                _ => rnd(),
            };
        }
        let mut alive = !0u64;
        for step in 0..SIM_STEPS {
            if step > 0
                && (step & 15) == 0
                && (ctx.should_stop() || (r > 0 && std::time::Instant::now() >= sim_deadline))
            {
                break 'rounds;
            }
            let mut li = 0;
            for v in 0..n {
                vals[v] = match g.nodes[v] {
                    Node::Const => 0,
                    Node::Input => rnd(),
                    Node::Latch => {
                        li += 1;
                        state[li - 1]
                    }
                    Node::And(a, b) => w(&vals, a) & w(&vals, b),
                };
            }
            for &c in &g.constraints {
                alive &= w(&vals, c);
            }
            mix_sig(&mut const_hash, 0);
            for (i, l) in g.latches.iter().enumerate() {
                mix_sig(&mut hashes[i], (state[i] ^ flips[i]) & alive);
                state[i] = w(&vals, l.next);
            }
            if alive == 0 {
                break;
            }
        }
    }
    // One class of every initialized latch and the constant; a member's
    // phase is its init value, so its normalized signature is
    // (value ^ init) on live runs.
    let mut all = vec![Member {
        lit: FALSE,
        phase: false,
    }];
    for l in &g.latches {
        // Uninitialized latches take part in simulation but never merge.
        if matches!(l.init, Init::Zero | Init::One) {
            all.push(Member {
                lit: l.lit,
                phase: l.init == Init::One,
            });
        }
    }
    let mut classes = split(vec![all], |m| {
        let idx = row.get(var(m.lit) as usize).copied().unwrap_or(usize::MAX);
        if idx == usize::MAX {
            const_hash
        } else {
            hashes[idx]
        }
    });
    classes.sort_by_key(|c| c[0].lit);
    classes
}

/// One step of `g` from 64 states at once (`state`: a word per latch)
/// with random inputs: writes the next-state word of every latch into `next`
/// using reusable scratch `vals`, and returns the mask of live runs.
fn step_words(
    g: &Aig,
    state: &[u64],
    vals: &mut [u64],
    next: &mut [u64],
    rnd: &mut impl FnMut() -> u64,
) -> u64 {
    let w = |vals: &[u64], l: Lit| -> u64 {
        let x = vals[var(l) as usize];
        if is_neg(l) {
            !x
        } else {
            x
        }
    };
    let mut li = 0;
    for v in 0..g.nodes.len() {
        vals[v] = match g.nodes[v] {
            Node::Const => 0,
            Node::Input => rnd(),
            Node::Latch => {
                li += 1;
                state[li - 1]
            }
            Node::And(a, b) => w(vals, a) & w(vals, b),
        };
    }
    let mut live = !0u64;
    for &c in &g.constraints {
        live &= w(vals, c);
    }
    for (i, l) in g.latches.iter().enumerate() {
        next[i] = w(vals, l.next);
    }
    live
}

/// Refutation without SAT: 64 random states in which every candidate
/// equality holds (each class gets one random word, its members follow
/// by phase; other latches are random), one step with random inputs, and
/// the classes split by the next-state values on the runs that meet the
/// constraints. Each such run is exactly a counterexample the induction
/// query could return. Repeats until `quiet` rounds in a row split
/// nothing. On the cv32e40x models the SAT loop alone peeled about one
/// member per query, at up to 160 ms a query, and never finished.
fn random_refine(
    g: &Aig,
    mut classes: Vec<Vec<Member>>,
    row: &[usize],
    seed: u64,
    quiet: usize,
    ctx: &RunContext,
) -> Vec<Vec<Member>> {
    let mut rng = informal_aig::XorShift64::new(seed);
    let mut rnd = move || rng.next_u64();
    let count = |cs: &[Vec<Member>]| cs.iter().map(Vec::len).sum::<usize>();
    let mut idle = 0;
    let mut state = vec![0u64; g.latches.len()];
    let mut next_state = vec![0u64; g.latches.len()];
    let mut vals = vec![0u64; g.nodes.len()];
    while idle < quiet && !classes.is_empty() && !ctx.should_stop() {
        for x in state.iter_mut() {
            *x = rnd();
        }
        for c in &classes {
            let r = if c[0].lit == FALSE { 0 } else { rnd() };
            for m in c {
                let idx = row.get(var(m.lit) as usize).copied().unwrap_or(usize::MAX);
                if idx != usize::MAX {
                    state[idx] = if m.phase { !r } else { r };
                }
            }
        }
        let live = step_words(g, &state, &mut vals, &mut next_state, &mut rnd);
        let before = (classes.len(), count(&classes));
        classes = split(classes, |m| {
            let idx = row.get(var(m.lit) as usize).copied().unwrap_or(usize::MAX);
            if idx == usize::MAX {
                0
            } else {
                (if m.phase {
                    !next_state[idx]
                } else {
                    next_state[idx]
                }) & live
            }
        });
        if (classes.len(), count(&classes)) == before {
            idle += 1;
        } else {
            idle = 0;
        }
    }
    classes
}

/// Refine classes until their equalities are inductive together. `None`
/// when time runs out.
fn refine(
    g: &Aig,
    mut classes: Vec<Vec<Member>>,
    row: &[usize],
    sat: Box<dyn Sat>,
    ctx: &RunContext,
    stats: &mut Stats,
) -> Option<Vec<Vec<Member>>> {
    let mut u = Unroll::new(g, sat, true);
    u.add_frame();
    // No constraints in frame 1: the equalities must follow from a valid
    // frame 0 alone. Merging changes how constraints evaluate, so an
    // equality that only holds when frame 1 also meets them is not safe to
    // merge (that gave false counterexamples on x-epic a16).
    u.add_frame_with(false);
    let t0 = std::time::Instant::now();
    let mut enc: HashMap<(Lit, Lit, bool), (i32, i32)> = HashMap::new();
    let random = std::env::var_os("INFORMAL_SCORR_NO_RANDOM").is_none();
    loop {
        if random {
            let before = classes.iter().map(|c| c.len() - 1).sum::<usize>();
            classes = random_refine(
                g,
                classes,
                row,
                0x2545_f491 ^ stats.refinements as u64,
                16,
                ctx,
            );
            if std::env::var_os("INFORMAL_IC3_STATS").is_some() {
                let after = classes.iter().map(|c| c.len() - 1).sum::<usize>();
                if after != before {
                    eprintln!(
                        "scorr: random steps cut {before} members to {after} ({:.2} s)",
                        t0.elapsed().as_secs_f64()
                    );
                }
            }
        }
        if ctx.should_stop() {
            if std::env::var_os("INFORMAL_IC3_STATS").is_some() {
                eprintln!(
                    "scorr: out of time after {} refinements ({:.1} s), {} members left",
                    stats.refinements,
                    t0.elapsed().as_secs_f64(),
                    classes.iter().map(|c| c.len() - 1).sum::<usize>()
                );
            }
            return None;
        }
        if classes.is_empty() {
            return Some(classes);
        }
        // Frame 0: assume every equality (under activation `a`); frame 1:
        // some equality fails.
        // Each (member, representative, phase) pair is encoded once: `s`
        // turns the frame-0 equality on, `d` means it breaks in frame 1.
        let a = u.new_var();
        let mut any = vec![-a];
        let mut assume = vec![a];
        for c in &classes {
            let r = c[0];
            for m in &c[1..] {
                let (s, d) = *enc.entry((m.lit, r.lit, m.phase)).or_insert_with(|| {
                    let ph = |x: i32| if m.phase { -x } else { x };
                    let (x0, r0) = (u.lit(0, m.lit), ph(u.lit(0, r.lit)));
                    let s = u.new_var();
                    u.sat.add_clause(&[-s, -x0, r0]);
                    u.sat.add_clause(&[-s, x0, -r0]);
                    let (x1, r1) = (u.lit(1, m.lit), ph(u.lit(1, r.lit)));
                    let d = u.new_var();
                    u.sat.add_clause(&[-d, x1, r1]);
                    u.sat.add_clause(&[-d, -x1, -r1]);
                    (s, d)
                });
                assume.push(s);
                any.push(d);
            }
        }
        u.sat.add_clause(&any);
        let r = u.sat.solve(&assume);
        match r {
            Answer::Unsat => {
                u.sat.add_clause(&[-a]);
                return Some(classes);
            }
            Answer::Unknown => {
                if std::env::var_os("INFORMAL_IC3_STATS").is_some() {
                    eprintln!(
                        "scorr: SAT query stopped after {} refinements ({:.1} s), {} members left",
                        stats.refinements,
                        t0.elapsed().as_secs_f64(),
                        classes.iter().map(|c| c.len() - 1).sum::<usize>()
                    );
                }
                return None;
            }
            Answer::Sat => {}
        }
        stats.refinements += 1;
        // Split by the frame-1 values, then by 64 random runs of 8 steps
        // from the frame-1 state: one SAT model refines many classes.
        let v1: Vec<bool> = g
            .latches
            .iter()
            .map(|l| u.sat.value(u.lit(1, l.lit)))
            .collect();
        let one = |m: &Member| {
            let idx = row.get(var(m.lit) as usize).copied().unwrap_or(usize::MAX);
            if idx == usize::MAX {
                false
            } else {
                v1[idx] ^ m.phase
            }
        };
        classes = split(classes, one);
        let (sigs, live) = simulate(g, Some(&v1), 8, 0x5851_f42d ^ stats.refinements as u64);
        let next = split(classes, |m| signature_hash(m, row, &sigs, &live));
        u.sat.add_clause(&[-a]);
        classes = next;
    }
}

/// `g` with proved-equivalent latches merged, and the map from `g`'s latches
/// to the result's literals, or `None` when nothing merges (or the model is
/// out of scope, or time runs out).
pub fn latch_correspondence(
    g: &Aig,
    sat: Box<dyn Sat>,
    ctx: &RunContext,
) -> Option<(Aig, Stats, LatchMap, InputMap)> {
    if g.latches.iter().any(|l| matches!(l.init, Init::Expr(_))) {
        return None;
    }
    let mut stats = Stats {
        merged: 0,
        refinements: 0,
        equalities: Vec::new(),
    };
    let row = latch_rows(g);
    let classes = candidates(g, &row, ctx);
    let dbg = std::env::var_os("INFORMAL_IC3_STATS").is_some();
    if dbg {
        eprintln!(
            "scorr: {} candidate classes, {} members",
            classes.len(),
            classes.iter().map(|c| c.len() - 1).sum::<usize>()
        );
    }
    if classes.is_empty() {
        return None;
    }
    let mut classes = refine(g, classes, &row, sat, ctx, &mut stats)?;
    // Preserve any free-running toggle clock latch (`next == !lit`, const init)
    // as its class representative so downstream `fold_clock` still fires after
    // `scorr` merges equivalent latches.
    for c in &mut classes {
        if c[0].lit == FALSE {
            continue;
        }
        if let Some(k) = c.iter().position(|m| {
            let idx = row.get(var(m.lit) as usize).copied().unwrap_or(usize::MAX);
            idx != usize::MAX && {
                let l = &g.latches[idx];
                l.next == (l.lit ^ 1) && matches!(l.init, Init::Zero | Init::One)
            }
        }) {
            if k != 0 {
                let p = c[k].phase;
                for m in c.iter_mut() {
                    m.phase ^= p;
                }
                c.swap(0, k);
            }
        }
    }
    // Member latch variable -> (representative literal, phase).
    let mut subst: HashMap<u32, (Lit, bool)> = HashMap::new();
    for c in &classes {
        for m in &c[1..] {
            subst.insert(var(m.lit), (c[0].lit, m.phase));
            stats
                .equalities
                .push((m.lit, c[0].lit ^ Lit::from(m.phase)));
        }
    }
    stats.merged = subst.len();
    if std::env::var_os("INFORMAL_SCORR_CHECK").is_some() {
        bmc_check(g, &classes, 8);
    }
    if subst.is_empty() {
        return None;
    }
    let (h, map, imap) = substitute(g, &subst);
    Some((h, stats, map, imap))
}

/// Rebuild `g` with each latch in `subst` replaced by its representative
/// (which may appear at any latch index, e.g. when a higher-index toggle
/// clock latch is kept as representative), then simplify.
fn substitute(g: &Aig, subst: &HashMap<u32, (Lit, bool)>) -> (Aig, LatchMap, InputMap) {
    let mut out = Aig::new();
    let mut map = vec![FALSE; g.nodes.len()];
    let m = |map: &[Lit], l: Lit| map[var(l) as usize] ^ (l & 1);
    let mut li = 0;
    let mut kept = Vec::new();
    // Pass 1: allocate inputs and non-substituted latches so every
    // representative has its mapped literal regardless of node order.
    for (v, n) in g.nodes.iter().enumerate() {
        match *n {
            Node::Const => map[v] = FALSE,
            Node::Input => {
                let l = out.input();
                if let Some(name) = g.names.get(&(v as u32)) {
                    out.names.insert(var(l), name.clone());
                }
                map[v] = l;
            }
            Node::Latch => {
                let latch = &g.latches[li];
                li += 1;
                if !subst.contains_key(&(v as u32)) {
                    let l = out.latch(latch.init);
                    if let Some(name) = g.names.get(&(v as u32)) {
                        out.names.insert(var(l), name.clone());
                    }
                    kept.push((l, latch.next));
                    map[v] = l;
                }
            }
            Node::And(..) => {}
        }
    }
    // Pass 2: bind substituted latches to their representative's literal.
    for (&v, &(rep, phase)) in subst {
        map[v as usize] = m(&map, rep) ^ phase as Lit;
    }
    // Pass 3: evaluate AND gates in topological order.
    for (v, n) in g.nodes.iter().enumerate() {
        if let Node::And(a, b) = *n {
            let (x, y) = (m(&map, a), m(&map, b));
            map[v] = out.and(x, y);
        }
    }
    for (l, next) in kept {
        let n = m(&map, next);
        out.set_next(l, n);
    }
    out.bads = g.bads.iter().map(|&b| m(&map, b)).collect();
    out.constraints = g.constraints.iter().map(|&c| m(&map, c)).collect();
    let to_out: LatchMap = g.latches.iter().map(|l| Some(m(&map, l.lit))).collect();
    let in_out: InputMap = g.inputs.iter().map(|&i| Some(m(&map, i))).collect();
    let (h, _, to_h, in_h) = informal_aig::preprocess::simplify_maps(&out);
    let lmap = informal_aig::preprocess::compose(&to_out, &out, &to_h);
    let imap = informal_aig::preprocess::compose_inputs(&in_out, &out, &in_h);
    (h, lmap, imap)
}

/// Debug (INFORMAL_SCORR_CHECK): BMC the equalities on `g` itself, from the
/// initial states, up to `depth`; prints the first one that fails.
fn bmc_check(g: &Aig, classes: &[Vec<Member>], depth: usize) {
    let mut u = Unroll::new(g, informal_sat::best(), false);
    for k in 0..=depth {
        u.add_frame();
        for c in classes {
            let r = c[0];
            for m in &c[1..] {
                let x = u.lit(k, m.lit);
                let y = u.lit(k, r.lit);
                let y = if m.phase { -y } else { y };
                // Is x != y possible at frame k?
                let d = u.new_var();
                u.sat.add_clause(&[-d, x, y]);
                u.sat.add_clause(&[-d, -x, -y]);
                if u.sat.solve(&[d]) == Answer::Sat {
                    eprintln!(
                        "scorr check: latch {} != {}latch {} at depth {k}",
                        m.lit,
                        if m.phase { "!" } else { "" },
                        r.lit
                    );
                    return;
                }
                u.sat.add_clause(&[-d]);
            }
        }
    }
    eprintln!("scorr check: all equalities hold to depth {depth}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn preserves_higher_index_toggle_clock_as_representative_for_folding() {
        // Latch 0 (`shadow`, lower index) tracks `!clk` via a non-trivial AND
        // expression; latch 1 (`clk`, higher index) is the syntactic toggle
        // clock `clk' = !clk`. `scorr` must keep `clk` as the class
        // representative so downstream `fold_clock` still recognizes it.
        let mut g = Aig::new();
        let en = g.input();
        let shadow = g.latch(Init::One);
        let clk = g.latch(Init::Zero);
        let data = g.latch(Init::Zero);
        // `shadow' = clk` written through an equivalent expression `(clk & en) | (clk & !en)`
        let t1 = g.and(clk, en);
        let t2 = g.and(clk, en ^ 1);
        let shadow_next = g.or(t1, t2);
        g.set_next(shadow, shadow_next);
        g.set_next(clk, clk ^ 1);
        // `data` latches `en` when `shadow` is 1 (`clk == 0`), and `mirror`
        // copies `data` when `clk == 1`; `bad = (data ^ mirror) & !clk` stays
        // in the COI of `clk` without collapsing to constant FALSE.
        let d_keep = g.and(data, shadow ^ 1);
        let d_load = g.and(en, shadow);
        let d_next = g.or(d_keep, d_load);
        g.set_next(data, d_next);

        let mirror = g.latch(Init::Zero);
        let m_keep = g.and(mirror, clk ^ 1);
        let m_load = g.and(data, clk);
        let m_next = g.or(m_keep, m_load);
        g.set_next(mirror, m_next);

        let diff_a = g.and(data, mirror ^ 1);
        let diff_b = g.and(data ^ 1, mirror);
        let diff = g.or(diff_a, diff_b);
        let bad = g.and(diff, clk ^ 1);
        g.bads.push(bad);

        let ctx = RunContext::new(Duration::from_secs(10));
        let (h, st, _lmap, _imap) =
            latch_correspondence(&g, informal_sat::best(), &ctx).expect("should merge shadow");
        assert!(st.merged >= 1);
        assert!(
            h.latches
                .iter()
                .any(|l| l.next == (l.lit ^ 1) && matches!(l.init, Init::Zero | Init::One)),
            "toggle clock was merged away: {:?}",
            h.latches
        );
        assert!(
            informal_aig::preprocess::fold_clock(&h).is_some(),
            "fold_clock must fire after scorr"
        );
    }
}
