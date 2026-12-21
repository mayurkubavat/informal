//! Word-level Transition System (`Wts`), syntax-guided predicate mining,
//! and prophecy variable discovery for unblasted Btor2 arrays.

#[cfg(informal_bitwuzla)]
use crate::ffi::{collect_state_map, const_bits};
#[cfg(informal_bitwuzla)]
use anyhow::{anyhow, bail};
#[cfg(informal_bitwuzla)]
use informal_ir::{Model, Op, Sort};
#[cfg(informal_bitwuzla)]
use std::collections::{BTreeSet, HashMap, HashSet};

/// A prophecy state variable `p` (`p' = p`, unconstrained initial value) bound
/// to an array read index expression `bind_node` inside `Bad_P`.
#[cfg(informal_bitwuzla)]
#[derive(Debug, Clone)]
pub(crate) struct Prophecy {
    pub(crate) sort_id: u32,
    pub(crate) width: u32,
    /// Optional Btor2 node (signed) bound as `p == bind_node` in `Bad_P`.
    pub(crate) bind_node: Option<i64>,
}

/// Reference to a bit-vector term over state and prophecy variables.
#[cfg(informal_bitwuzla)]
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum TermRef {
    State(u32),
    Prophecy(usize),
    ArrayRead { arr_id: u32, p_idx: usize },
}

/// Canonical word-level Boolean state atom (evaluates over `(s, p)` only).
#[cfg(informal_bitwuzla)]
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Atom {
    /// A `bv1` Btor2 node evaluated on state variables (optionally substituting
    /// one input/index node `from_node` with `prophecy[p_idx]`).
    Syntax {
        node: u32,
        subst: Option<(u32, usize)>,
    },
    /// Bit-vector state equals MSB-first bit constant.
    StateEqConst { state_id: u32, bits: String },
    /// Prophecy-indexed array read equals MSB-first bit constant.
    ArrayReadEqConst {
        arr_id: u32,
        p_idx: usize,
        bits: String,
    },
    /// Equality between two state/prophecy/array-read terms of matching sort.
    TermEq(TermRef, TermRef),
}

/// Signed word-level literal over [`Atom`].
#[cfg(informal_bitwuzla)]
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct Lit {
    pub(crate) atom: Atom,
    pub(crate) neg: bool,
}

#[cfg(informal_bitwuzla)]
impl Lit {
    pub(crate) fn pos(atom: Atom) -> Self {
        Self { atom, neg: false }
    }
    pub(crate) fn not(self) -> Self {
        Self {
            atom: self.atom,
            neg: !self.neg,
        }
    }
    pub(crate) fn is_concrete(&self) -> bool {
        matches!(
            self.atom,
            Atom::StateEqConst { .. } | Atom::ArrayReadEqConst { .. }
        )
    }
}

/// A conjunction of state literals (blocking a cube adds the clause `\/ !lit`).
#[cfg(informal_bitwuzla)]
pub(crate) type Cube = Vec<Lit>;

/// Word-level transition system metadata + syntax-guided atom vocabulary.
#[cfg(informal_bitwuzla)]
pub(crate) struct Wts {
    pub(crate) bv_states: Vec<(u32, u32)>,
    pub(crate) arr_states: Vec<(u32, u32, u32)>, // (state_id, idx_sort, elem_sort)
    pub(crate) init: HashMap<u32, i64>,
    pub(crate) next: HashMap<u32, i64>,
    pub(crate) prophecies: Vec<Prophecy>,
    pub(crate) syntax_atoms: Vec<Atom>,
}

#[cfg(informal_bitwuzla)]
fn collect_deps(m: &Model) -> HashMap<u32, BTreeSet<u32>> {
    let mut deps: HashMap<u32, BTreeSet<u32>> = HashMap::new();
    for l in m.lines() {
        let mut s = BTreeSet::new();
        match l.op {
            Op::Input => {
                s.insert(l.id);
            }
            Op::State
            | Op::Zero
            | Op::One
            | Op::Ones
            | Op::Const
            | Op::Constd
            | Op::Consth
            | Op::Init
            | Op::Next
            | Op::Bad
            | Op::Constraint
            | Op::Output
            | Op::Fair
            | Op::Justice => {}
            _ => {
                for &a in &l.args {
                    if let Some(d) = deps.get(&(a.unsigned_abs() as u32)) {
                        s.extend(d.iter().copied());
                    }
                }
            }
        }
        deps.insert(l.id, s);
    }
    deps
}

#[cfg(informal_bitwuzla)]
fn cone_of(m: &Model, roots: &[u32]) -> HashSet<u32> {
    let mut seen = HashSet::new();
    let mut stack: Vec<u32> = roots.to_vec();
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        if let Some(l) = m.line(id) {
            for &a in &l.args {
                stack.push(a.unsigned_abs() as u32);
            }
        }
    }
    seen
}

#[cfg(informal_bitwuzla)]
fn is_predicate_op(op: Op) -> bool {
    matches!(
        op,
        Op::Eq
            | Op::Neq
            | Op::Ult
            | Op::Ulte
            | Op::Ugt
            | Op::Ugte
            | Op::Slt
            | Op::Slte
            | Op::Sgt
            | Op::Sgte
            | Op::Iff
            | Op::Implies
    )
}

#[cfg(informal_bitwuzla)]
fn is_const_op(op: Op) -> bool {
    matches!(
        op,
        Op::Zero | Op::One | Op::Ones | Op::Const | Op::Constd | Op::Consth
    )
}

#[cfg(informal_bitwuzla)]
impl Wts {
    /// Build a word-level transition system and mine syntax-guided predicates
    /// plus initial prophecy variables from array reads in `Bad`.
    pub(crate) fn from_model(m: &Model, extra_prophecies: usize) -> anyhow::Result<Self> {
        let mut bv_states = Vec::new();
        let mut arr_states = Vec::new();
        for l in m.with_op(Op::State) {
            let sid = l
                .sort
                .ok_or_else(|| anyhow!("state {} without sort", l.id))?;
            match m.sort(sid) {
                Some(Sort::BitVec(w)) => bv_states.push((l.id, w)),
                Some(Sort::Array { index, element }) => arr_states.push((l.id, index, element)),
                None => bail!("unknown sort {sid}"),
            }
        }
        let init = collect_state_map(m, Op::Init)?;
        let next = collect_state_map(m, Op::Next)?;

        let input_deps = collect_deps(m);
        let mut bad_roots = Vec::new();
        for l in m.with_op(Op::Bad) {
            let arg = *l
                .args
                .first()
                .ok_or_else(|| anyhow!("bad line {} missing operand", l.id))?;
            bad_roots.push(arg.unsigned_abs() as u32);
        }
        let bad_cone = cone_of(m, &bad_roots);

        // 1. Seed prophecy variables for every distinct array read index in `Bad`'s cone
        //    that depends on an input (capped at 4).
        let mut prophecies: Vec<Prophecy> = Vec::new();
        let mut bound_idx_nodes: HashSet<i64> = HashSet::new();
        for l in m.lines() {
            if l.op == Op::Read && bad_cone.contains(&l.id) && prophecies.len() < 4 {
                if let Some(&idx_arg) = l.args.get(1) {
                    let idx_id = idx_arg.unsigned_abs() as u32;
                    let has_inp = input_deps.get(&idx_id).is_some_and(|d| !d.is_empty());
                    if has_inp && bound_idx_nodes.insert(idx_arg) {
                        if let Some(sid) = m.line(idx_id).and_then(|il| il.sort) {
                            if let Some(w) = m.width(sid) {
                                prophecies.push(Prophecy {
                                    sort_id: sid,
                                    width: w,
                                    bind_node: Some(idx_arg),
                                });
                            }
                        }
                    }
                }
            }
        }
        // Extra refinement prophecies (unconstrained `p' = p`) for array states if requested.
        if extra_prophecies > 0 && !arr_states.is_empty() {
            let mut added = 0;
            for &(_, idx_sort, _) in &arr_states {
                if added >= extra_prophecies || prophecies.len() >= 4 {
                    break;
                }
                if let Some(w) = m.width(idx_sort) {
                    prophecies.push(Prophecy {
                        sort_id: idx_sort,
                        width: w,
                        bind_node: None,
                    });
                    added += 1;
                }
            }
        }

        let mut atoms_set: BTreeSet<Atom> = BTreeSet::new();
        let mut add_atom = |a: Atom| {
            atoms_set.insert(a);
        };

        // 2. State-only Boolean predicates & single-bit states from model syntax.
        for &(sid, w) in &bv_states {
            if w == 1 {
                add_atom(Atom::Syntax {
                    node: sid,
                    subst: None,
                });
            }
        }
        for l in m.lines() {
            let is_bv1 = l.sort.and_then(|s| m.width(s)) == Some(1);
            let deps = input_deps.get(&l.id);
            let state_only = deps.is_none_or(|d| d.is_empty());

            // `ite` condition is an important control predicate.
            if l.op == Op::Ite {
                if let Some(&cond_arg) = l.args.first() {
                    let cond_id = cond_arg.unsigned_abs() as u32;
                    if input_deps.get(&cond_id).is_none_or(|d| d.is_empty()) {
                        add_atom(Atom::Syntax {
                            node: cond_id,
                            subst: None,
                        });
                    }
                }
            }

            if is_bv1 && is_predicate_op(l.op) {
                if state_only {
                    add_atom(Atom::Syntax {
                        node: l.id,
                        subst: None,
                    });
                } else if let Some(d) = deps {
                    // Prophecy-lift any predicate depending on exactly ONE input variable
                    // whose sort matches a prophecy variable (e.g. `waddr < 16` -> `p0 < 16`,
                    // `read(mem, raddr) != 0` -> `read(mem, p0) != 0`)!
                    if d.len() == 1 {
                        if let Some(&only_inp) = d.iter().next() {
                            if let Some(inp_sort) = m.line(only_inp).and_then(|il| il.sort) {
                                for (p_idx, p) in prophecies.iter().enumerate() {
                                    if p.sort_id == inp_sort {
                                        add_atom(Atom::Syntax {
                                            node: l.id,
                                            subst: Some((only_inp, p_idx)),
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // Also lift bad roots themselves if they depend on a single input of prophecy sort.
        for &br in &bad_roots {
            if let Some(d) = input_deps.get(&br) {
                if d.is_empty() {
                    add_atom(Atom::Syntax {
                        node: br,
                        subst: None,
                    });
                } else if d.len() == 1 {
                    if let Some(&only_inp) = d.iter().next() {
                        if let Some(inp_sort) = m.line(only_inp).and_then(|il| il.sort) {
                            for (p_idx, p) in prophecies.iter().enumerate() {
                                if p.sort_id == inp_sort {
                                    add_atom(Atom::Syntax {
                                        node: br,
                                        subst: Some((only_inp, p_idx)),
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }

        // 3. Array constants & equalities projected through prophecies.
        let mut consts_by_width: HashMap<u32, BTreeSet<String>> = HashMap::new();
        for l in m.lines() {
            if is_const_op(l.op) {
                if let Some(w) = l.sort.and_then(|s| m.width(s)) {
                    if let Ok(bits) = const_bits(l, w) {
                        consts_by_width.entry(w).or_default().insert(bits);
                    }
                }
            }
        }
        for &(arr_id, idx_sort, elem_sort) in &arr_states {
            let elem_w = m.width(elem_sort);
            for (p_idx, p) in prophecies.iter().enumerate() {
                if p.sort_id != idx_sort {
                    continue;
                }
                if let Some(ew) = elem_w {
                    if let Some(cset) = consts_by_width.get(&ew) {
                        for bits in cset.iter().take(8) {
                            add_atom(Atom::ArrayReadEqConst {
                                arr_id,
                                p_idx,
                                bits: bits.clone(),
                            });
                        }
                    }
                    // Relate `read(arr, p)` to BV states of matching element width.
                    for &(sv, sw) in &bv_states {
                        if sw == ew {
                            add_atom(Atom::TermEq(
                                TermRef::ArrayRead { arr_id, p_idx },
                                TermRef::State(sv),
                            ));
                        }
                    }
                }
            }
        }
        // Relate pairs of arrays of matching sort through prophecies.
        for i in 0..arr_states.len() {
            for j in (i + 1)..arr_states.len() {
                let (a1, is1, es1) = arr_states[i];
                let (a2, is2, es2) = arr_states[j];
                if is1 == is2 && es1 == es2 {
                    for (p_idx, p) in prophecies.iter().enumerate() {
                        if p.sort_id == is1 {
                            add_atom(Atom::TermEq(
                                TermRef::ArrayRead { arr_id: a1, p_idx },
                                TermRef::ArrayRead { arr_id: a2, p_idx },
                            ));
                        }
                    }
                }
            }
        }
        // Relate prophecies to BV states of matching index width (e.g., `p == wr_ptr`).
        for (p_idx, p) in prophecies.iter().enumerate() {
            for &(sv, sw) in &bv_states {
                if sw == p.width && sw > 1 {
                    add_atom(Atom::TermEq(TermRef::Prophecy(p_idx), TermRef::State(sv)));
                }
            }
        }
        // Relate BV states of matching width if there are few of them.
        if bv_states.len() <= 16 {
            for i in 0..bv_states.len() {
                for j in (i + 1)..bv_states.len() {
                    if bv_states[i].1 == bv_states[j].1 && bv_states[i].1 > 1 {
                        add_atom(Atom::TermEq(
                            TermRef::State(bv_states[i].0),
                            TermRef::State(bv_states[j].0),
                        ));
                    }
                }
            }
        }

        Ok(Wts {
            bv_states,
            arr_states,
            init,
            next,
            prophecies,
            syntax_atoms: atoms_set.into_iter().collect(),
        })
    }
}
