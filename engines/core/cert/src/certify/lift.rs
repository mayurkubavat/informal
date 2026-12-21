//! Independent check of a SAFE verdict: an inductive invariant, carried
//! back to the model as loaded (before simplification and latch merging),
//! checked with three fresh SAT queries.
//!
//! - **Init:** every initial state (that meets the constraints) satisfies
//!   the invariant.
//! - **Consecution:** from a state that satisfies the invariant and the
//!   constraints, every step into a state that meets the constraints
//!   satisfies it again.
//! - **Safety:** no state that satisfies the invariant and the
//!   constraints is bad.
//!
//! The queries use their own plain Tseitin encoding of the loaded AIG, not
//! the engines' CNF template, variable elimination or preprocessing, so a
//! bug there (the old `scorr` and lemma-import bugs were of that kind)
//! makes the check fail instead of passing silently. What is still
//! trusted: the AIGER/Btor2 reader and bit-blaster, this file, and the
//! SAT solver's UNSAT answers.

use informal_aig::preprocess::LatchMap;
use informal_aig::{var, Aig, Lit, Node, FALSE, TRUE};
use std::collections::HashMap;

/// A clause over AIG literals of the loaded model's latches.
pub type Clause = Vec<Lit>;

/// In an invariant of a clock-folded model ([`super::check_folded`]): the literal
/// "the constraints held in the half-step before this state" (the fold's
/// `ok` latch, which the loaded model does not have). `OK ^ 1` negates it.
pub const OK: Lit = u32::MAX - 1;

/// The invariant over the loaded model `orig`: IC3's `lemmas` (cubes over
/// `prepared`'s latch literals, each blocked: the clause is the cube's
/// negation), plus what preprocessing assumed: latches it found constant
/// and latches it merged (`map`, see [`LatchMap`]).
pub fn lift(
    orig: &Aig,
    map: &LatchMap,
    prepared: &Aig,
    lemmas: &[Vec<Lit>],
) -> Result<Vec<Clause>, String> {
    lift_reps(orig, map, prepared, lemmas).map(|(c, _)| c)
}

/// Clauses for equalities between literals of the loaded model's latches
/// (`x == y`, where `y` may be a constant): what latch correspondence
/// proved and merged. They are part of the invariant: the merged model's
/// lemmas only hold with them, and a merged latch that then fell out of
/// the cone appears nowhere else.
pub fn equalities(eqs: &[(Lit, Lit)]) -> Vec<Clause> {
    let mut out = Vec::new();
    for &(x, y) in eqs {
        if y == TRUE {
            out.push(vec![x]);
        } else if y == FALSE {
            out.push(vec![x ^ 1]);
        } else {
            out.push(vec![x ^ 1, y]);
            out.push(vec![x, y ^ 1]);
        }
    }
    out
}

/// [`lift`] for a clock-folded model: `ok` is the prepared model's
/// literal for the fold's `ok` latch (if it survived simplification as a
/// latch), which becomes [`OK`] in the result.
pub fn lift_folded(
    orig: &Aig,
    map: &LatchMap,
    prepared: &Aig,
    lemmas: &[Vec<Lit>],
    ok: Option<Lit>,
) -> Result<Vec<Clause>, String> {
    let extra = ok.filter(|&l| l != TRUE && l != FALSE).map(|l| (l, OK));
    lift_extra(orig, map, prepared, lemmas, extra).map(|(c, _)| c)
}

/// [`lift`], also returning, for each of `prepared`'s latches that some
/// loaded latch maps to, one loaded literal equal to it: two states differ
/// as `prepared` sees them exactly when they differ on these.
pub fn lift_reps(
    orig: &Aig,
    map: &LatchMap,
    prepared: &Aig,
    lemmas: &[Vec<Lit>],
) -> Result<(Vec<Clause>, Vec<Lit>), String> {
    lift_extra(orig, map, prepared, lemmas, None)
}

/// Build the prepared-latch representative map (`prepared_var -> loaded_lit`) and
/// preprocessing invariant clauses (constant latches and merged latch equalities)
/// shared by [`lift_extra`] and [`lift_circuit`].
fn lift_latch_map(
    orig: &Aig,
    map: &LatchMap,
    prepared: &Aig,
    extra: Option<(Lit, Lit)>,
) -> Result<(HashMap<u32, Lit>, Vec<Clause>), String> {
    if map.len() != orig.latches.len() {
        return Err(format!(
            "latch map has {} entries for {} latches",
            map.len(),
            orig.latches.len()
        ));
    }
    let prepared_latch: std::collections::HashSet<u32> =
        prepared.latches.iter().map(|l| var(l.lit)).collect();
    // Prepared latch variable -> the loaded model's literal equal to it.
    let mut rep: HashMap<u32, Lit> = HashMap::new();
    if let Some((p, o)) = extra {
        rep.insert(var(p), o ^ (p & 1));
    }
    let mut inv = Vec::new();
    for (l, m) in orig.latches.iter().zip(map) {
        let Some(m) = *m else { continue };
        let x = l.lit;
        if m == FALSE {
            inv.push(vec![x ^ 1]);
        } else if m == TRUE {
            inv.push(vec![x]);
        } else {
            if !prepared_latch.contains(&var(m)) {
                return Err(format!("latch map points at non-latch literal {m}"));
            }
            // x == m, so the prepared latch's positive literal equals x ^ neg(m).
            let x = x ^ (m & 1);
            match rep.get(&var(m)) {
                None => {
                    rep.insert(var(m), x);
                }
                Some(&y) => {
                    inv.push(vec![x ^ 1, y]);
                    inv.push(vec![x, y ^ 1]);
                }
            }
        }
    }
    Ok((rep, inv))
}

/// [`lift_reps`] with one more prepared literal and what it stands for.
fn lift_extra(
    orig: &Aig,
    map: &LatchMap,
    prepared: &Aig,
    lemmas: &[Vec<Lit>],
    extra: Option<(Lit, Lit)>,
) -> Result<(Vec<Clause>, Vec<Lit>), String> {
    let (rep, mut inv) = lift_latch_map(orig, map, prepared, extra)?;
    for cube in lemmas {
        let mut c = Vec::with_capacity(cube.len());
        for &l in cube {
            let Some(&y) = rep.get(&var(l)) else {
                return Err(format!(
                    "lemma literal {l} is not a latch of the loaded model"
                ));
            };
            c.push((y ^ (l & 1)) ^ 1);
        }
        inv.push(c);
    }
    let mut reps: Vec<Lit> = rep.into_values().filter(|&l| l | 1 != OK | 1).collect();
    reps.sort_unstable();
    Ok((inv, reps))
}

/// Lifted combinational pure-state AND definitions and invariant clauses.
pub type LiftedCircuit = (Vec<(Lit, Lit)>, Vec<Clause>);

/// Lift `lemmas` from `prepared` (whose literals may be latches OR pure-state
/// internal AND nodes of `prepared`, as produced by `IC3-INN`) back to `orig`.
/// Returns `(aux_ands, clauses)` where `aux_ands[k] = (a, b)` defines virtual
/// node variable `orig.nodes.len() + k` (literal `2 * (orig.nodes.len() + k)`).
/// Rejects any internal node that depends on a primary input.
pub fn lift_circuit(
    orig: &Aig,
    map: &LatchMap,
    prepared: &Aig,
    lemmas: &[Vec<Lit>],
    ok: Option<Lit>,
) -> Result<LiftedCircuit, String> {
    let extra = ok.filter(|&l| l != TRUE && l != FALSE).map(|l| (l, OK));
    let (rep, mut inv) = lift_latch_map(orig, map, prepared, extra)?;

    let base_vars = orig.nodes.len();
    let mut aux_ands: Vec<(Lit, Lit)> = Vec::new();
    let mut node_map: HashMap<u32, Lit> = HashMap::new();
    let mut memo_and: HashMap<(Lit, Lit), Lit> = HashMap::new();
    let mut work: Vec<(u32, bool)> = Vec::new();

    // Iterative post-order traversal avoids call-stack overflow on deep AIGs.
    let mut map_node_iter = |root: u32| -> Result<Lit, String> {
        if let Some(&mapped) = node_map.get(&root) {
            return Ok(mapped);
        }
        work.clear();
        work.push((root, false));
        while let Some((v, expanded)) = work.pop() {
            if node_map.contains_key(&v) {
                continue;
            }
            let node = *prepared
                .nodes
                .get(v as usize)
                .ok_or_else(|| format!("lemma variable {v} out of range"))?;
            match node {
                Node::Const => {
                    node_map.insert(v, FALSE);
                }
                Node::Input => {
                    return Err(format!(
                        "internal-signal lemma depends on primary input variable {v}"
                    ));
                }
                Node::Latch => {
                    let lit = *rep.get(&v).ok_or_else(|| {
                        format!("lemma latch variable {v} is not mapped to the loaded model")
                    })?;
                    node_map.insert(v, lit);
                }
                Node::And(a, b) if !expanded => {
                    work.push((v, true));
                    let va = var(a);
                    let vb = var(b);
                    if !node_map.contains_key(&vb) {
                        work.push((vb, false));
                    }
                    if !node_map.contains_key(&va) {
                        work.push((va, false));
                    }
                }
                Node::And(a, b) => {
                    let ma = node_map[&var(a)] ^ (a & 1);
                    let mb = node_map[&var(b)] ^ (b & 1);
                    let res = if ma == FALSE || mb == FALSE || ma == (mb ^ 1) {
                        FALSE
                    } else if ma == TRUE {
                        mb
                    } else if mb == TRUE || ma == mb {
                        ma
                    } else {
                        let key = if ma < mb { (ma, mb) } else { (mb, ma) };
                        if let Some(&cached) = memo_and.get(&key) {
                            cached
                        } else {
                            let idx = base_vars + aux_ands.len();
                            aux_ands.push(key);
                            let lit = 2 * idx as Lit;
                            memo_and.insert(key, lit);
                            lit
                        }
                    };
                    node_map.insert(v, res);
                }
            }
        }
        Ok(node_map[&root])
    };

    for cube in lemmas {
        let mut clause = Vec::with_capacity(cube.len());
        let mut tautology = false;
        for &l in cube {
            let mapped = map_node_iter(var(l))? ^ (l & 1);
            let cl_lit = mapped ^ 1;
            if cl_lit == TRUE {
                tautology = true;
                break;
            }
            if cl_lit != FALSE {
                clause.push(cl_lit);
            }
        }
        if !tautology {
            inv.push(clause);
        }
    }
    Ok((aux_ands, inv))
}
