//! Candidate discovery and exact SAT-backed verification of AIG automorphisms.
//!
//! A permutation `sigma` of AIG inputs and latches is an exact structural
//! automorphism of `(I, T, C, B)` iff:
//! 1. Every latch preserves its initial state: `init[sigma(l)] == init[l]`
//!    (and for `Init::Expr`, `sigma(init_expr(l)) == init_expr(sigma(l))`).
//! 2. For every latch `l`, `sigma(next(l)) <-> next(sigma(l))` is a tautology.
//! 3. `sigma(and_constraints) <-> and_constraints` and `sigma(or_bads) <-> or_bads`
//!    are tautologies.

use informal_aig::{is_neg, neg, var, Aig, Init, Lit, Node, FALSE, TRUE};
use informal_sat::{Answer, Sat};
use std::collections::{BTreeMap, HashMap};

/// Bijection on AIG input and latch indices (`0..inputs.len()`, `0..latches.len()`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AigPermutation {
    /// Human-readable label identifying this generator (e.g. `slot:rot(4)`).
    pub label: String,
    /// `input_perm[i] = j` maps input index `i` to input index `j`.
    pub input_perm: Vec<usize>,
    /// `latch_perm[i] = j` maps latch index `i` to latch index `j`.
    pub latch_perm: Vec<usize>,
    /// Precomputed AIG variable map (`old_var -> new_var`) for inputs and latches.
    var_map: HashMap<u32, u32>,
}

impl AigPermutation {
    /// Construct and validate a bijection on `g`'s inputs and latches.
    pub fn new(
        label: impl Into<String>,
        g: &Aig,
        input_perm: Vec<usize>,
        latch_perm: Vec<usize>,
    ) -> Result<Self, String> {
        if input_perm.len() != g.inputs.len() {
            return Err(format!(
                "input_perm len {} != inputs len {}",
                input_perm.len(),
                g.inputs.len()
            ));
        }
        if latch_perm.len() != g.latches.len() {
            return Err(format!(
                "latch_perm len {} != latches len {}",
                latch_perm.len(),
                g.latches.len()
            ));
        }
        check_bijection(&input_perm, "input_perm")?;
        check_bijection(&latch_perm, "latch_perm")?;

        let mut var_map = HashMap::with_capacity(input_perm.len() + latch_perm.len());
        for (src, &dst) in input_perm.iter().enumerate() {
            var_map.insert(var(g.inputs[src]), var(g.inputs[dst]));
        }
        for (src, &dst) in latch_perm.iter().enumerate() {
            var_map.insert(var(g.latches[src].lit), var(g.latches[dst].lit));
        }

        Ok(Self {
            label: label.into(),
            input_perm,
            latch_perm,
            var_map,
        })
    }

    /// Map a latch or input literal `lit` through this permutation.
    #[inline]
    pub fn map_lit(&self, lit: Lit) -> Lit {
        if lit <= TRUE {
            return lit;
        }
        let v = var(lit);
        let mapped_v = self.var_map.get(&v).copied().unwrap_or(v);
        let base = mapped_v << 1;
        if is_neg(lit) {
            neg(base)
        } else {
            base
        }
    }

    /// True if every input and latch maps to itself.
    pub fn is_identity(&self) -> bool {
        self.input_perm.iter().enumerate().all(|(i, &d)| i == d)
            && self.latch_perm.iter().enumerate().all(|(i, &d)| i == d)
    }
}

fn check_bijection(perm: &[usize], name: &str) -> Result<(), String> {
    let n = perm.len();
    let mut seen = vec![false; n];
    for &dst in perm {
        if dst >= n || seen[dst] {
            return Err(format!("{name} is not a valid bijection on 0..{n}"));
        }
        seen[dst] = true;
    }
    Ok(())
}

/// Summary of verifying a set of candidate generators against an [`Aig`].
#[derive(Debug, Clone)]
pub struct AutomorphismAudit {
    /// Candidate generators proved to be exact automorphisms of `(I, T, C, B)`.
    pub verified: Vec<AigPermutation>,
    /// Rejected candidates as `(label, failure_reason)` pairs.
    pub rejected: Vec<(String, String)>,
}

/// Discover candidate cyclic rotation and adjacent-swap permutations from indexed
/// AIG names of the form `prefix[i]suffix` (matching both latches and inputs).
pub fn discover_indexed_candidates(g: &Aig) -> Vec<AigPermutation> {
    // Group indexed latches and inputs by prefix -> slot_idx -> (suffix -> index).
    let mut latch_groups: BTreeMap<String, BTreeMap<usize, BTreeMap<String, usize>>> =
        BTreeMap::new();
    let mut input_groups: BTreeMap<String, BTreeMap<usize, BTreeMap<String, usize>>> =
        BTreeMap::new();

    for (li, l) in g.latches.iter().enumerate() {
        if let Some(name) = g.names.get(&var(l.lit)) {
            if let Some((prefix, idx, suffix)) = split_bracket_index(name) {
                latch_groups
                    .entry(prefix)
                    .or_default()
                    .entry(idx)
                    .or_default()
                    .insert(suffix, li);
            }
        }
    }
    for (ii, &inp) in g.inputs.iter().enumerate() {
        if let Some(name) = g.names.get(&var(inp)) {
            if let Some((prefix, idx, suffix)) = split_bracket_index(name) {
                input_groups
                    .entry(prefix)
                    .or_default()
                    .entry(idx)
                    .or_default()
                    .insert(suffix, ii);
            }
        }
    }

    let mut candidates = Vec::new();
    for (scope, lslots) in &latch_groups {
        let count = lslots.len();
        if count < 2 || !(0..count).all(|i| lslots.contains_key(&i)) {
            continue;
        }
        let template: Vec<&String> = lslots[&0].keys().collect();
        if !(1..count).all(|i| lslots[&i].keys().collect::<Vec<_>>() == template) {
            continue;
        }

        // Check if inputs also share the same indexed scope & slot count.
        let matching_islots = input_groups.get(scope).filter(|islots| {
            islots.len() == count && (0..count).all(|i| islots.contains_key(&i)) && {
                let itemp: Vec<&String> = islots[&0].keys().collect();
                (1..count).all(|i| islots[&i].keys().collect::<Vec<_>>() == itemp)
            }
        });

        let build_slot_perm = |label: String, slot_map: &[usize]| -> Option<AigPermutation> {
            let mut lperm: Vec<usize> = (0..g.latches.len()).collect();
            for (src_slot, &dst_slot) in slot_map.iter().enumerate() {
                for (suf, &src_li) in &lslots[&src_slot] {
                    let dst_li = lslots[&dst_slot][suf];
                    lperm[src_li] = dst_li;
                }
            }
            let mut iperm: Vec<usize> = (0..g.inputs.len()).collect();
            if let Some(islots) = matching_islots {
                for (src_slot, &dst_slot) in slot_map.iter().enumerate() {
                    for (suf, &src_ii) in &islots[&src_slot] {
                        let dst_ii = islots[&dst_slot][suf];
                        iperm[src_ii] = dst_ii;
                    }
                }
            }
            AigPermutation::new(label, g, iperm, lperm).ok()
        };

        // Generator 1: cyclic rotation (0 -> 1 -> ... -> count-1 -> 0).
        let mut rot: Vec<usize> = (1..count).collect();
        rot.push(0);
        if let Some(p) = build_slot_perm(format!("{scope}:rot({count})"), &rot) {
            candidates.push(p);
        }

        // Generator 2: adjacent transposition (0 <-> 1) when count > 2.
        if count > 2 {
            let mut swap: Vec<usize> = (0..count).collect();
            swap.swap(0, 1);
            if let Some(p) = build_slot_perm(format!("{scope}:swap(0,1)"), &swap) {
                candidates.push(p);
            }
        }
    }

    candidates
}

fn split_bracket_index(name: &str) -> Option<(String, usize, String)> {
    let open = name.find('[')?;
    let rest = &name[open + 1..];
    let close = rest.find(']')?;
    let idx_str = &rest[..close];
    if idx_str.is_empty() || !idx_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let idx: usize = idx_str.parse().ok()?;
    Some((name[..open].to_string(), idx, rest[close + 1..].to_string()))
}

/// Formally verify that `perm` is an exact automorphism of `g` using a fresh SAT solver.
///
/// # Soundness invariant
/// Both `orig_var` and `perm_var` share the same leaf SAT variables (with
/// `perm_var[v] = orig_var[perm(v)]`), so `lhs XOR rhs` is UNSAT iff `sigma`
/// commutes semantically with every `Init::Expr`, every latch next-state
/// function, the constraint conjunction, and the bad-state disjunction.
/// `Answer::Unknown` (timeout/cancel) is conservatively rejected as `Err`.
///
/// Returns `Ok(())` only when init, next-state transitions, constraints, and bad-state
/// disjunction are all proved semantically invariant under `perm`.
pub fn verify_automorphism(
    g: &Aig,
    perm: &AigPermutation,
    make_sat: &dyn Fn() -> Box<dyn Sat>,
) -> Result<(), String> {
    if perm.is_identity() {
        return Ok(());
    }

    // 1. Check constant init preservation first (fast O(|L|) check).
    for (src, &dst) in perm.latch_perm.iter().enumerate() {
        match (g.latches[src].init, g.latches[dst].init) {
            (Init::Zero, Init::Zero) | (Init::One, Init::One) | (Init::Free, Init::Free) => {}
            (Init::Expr(_), Init::Expr(_)) => {}
            (a, b) => {
                return Err(format!("latch {src}->{dst} init mismatch: {a:?} != {b:?}"));
            }
        }
    }

    // 2. Build a single Tseitin SAT instance encoding BOTH the original AIG `g`
    //    (variables `orig_var[v]`) and the permuted AIG `sigma(g)` (variables `perm_var[v]`)
    //    over the SAME input and latch variables (where `sigma(g)` reads `perm(v)` at leaves!).
    let mut sat = make_sat();
    let mut next_cnf_var: i32 = 1;
    let mut alloc = || {
        let v = next_cnf_var;
        next_cnf_var += 1;
        v
    };

    // Reserve constant FALSE variable (forced false).
    let false_v = alloc();
    sat.add_clause(&[-false_v]);

    let mut orig_var = vec![0i32; g.nodes.len()];
    orig_var[0] = false_v;
    for (v, node) in g.nodes.iter().enumerate().skip(1) {
        let cv = alloc();
        orig_var[v] = cv;
        if let Node::And(a, b) = *node {
            let la = to_cnf(&orig_var, a);
            let lb = to_cnf(&orig_var, b);
            emit_and(&mut *sat, cv, la, lb);
        }
    }

    // Build permuted cone: leaves map `v -> orig_var[perm(v)]`, AND gates allocate fresh vars.
    let mut perm_var = vec![0i32; g.nodes.len()];
    perm_var[0] = false_v;
    for (v, node) in g.nodes.iter().enumerate().skip(1) {
        match *node {
            Node::Const => perm_var[v] = false_v,
            Node::Input | Node::Latch => {
                let mapped_v = perm.var_map.get(&(v as u32)).copied().unwrap_or(v as u32);
                perm_var[v] = orig_var[mapped_v as usize];
            }
            Node::And(a, b) => {
                let cv = alloc();
                perm_var[v] = cv;
                let la = to_cnf(&perm_var, a);
                let lb = to_cnf(&perm_var, b);
                emit_and(&mut *sat, cv, la, lb);
            }
        }
    }

    // Helper: check `lhs <-> rhs` is a tautology (i.e. `lhs XOR rhs` is UNSAT).
    let check_equiv = |sat: &mut dyn Sat, lhs: i32, rhs: i32, what: &str| -> Result<(), String> {
        if lhs == rhs {
            return Ok(());
        }
        if sat.solve(&[lhs, -rhs]) != Answer::Unsat || sat.solve(&[-lhs, rhs]) != Answer::Unsat {
            return Err(format!("{what} not invariant under {}", perm.label));
        }
        Ok(())
    };

    // 3. Verify `Init::Expr` preservation (if any).
    for (src, &dst) in perm.latch_perm.iter().enumerate() {
        if let (Init::Expr(e_src), Init::Expr(e_dst)) = (g.latches[src].init, g.latches[dst].init) {
            let lhs = to_cnf(&perm_var, e_src);
            let rhs = to_cnf(&orig_var, e_dst);
            check_equiv(
                &mut *sat,
                lhs,
                rhs,
                &format!("latch {src}->{dst} init_expr"),
            )?;
        }
    }

    // 4. Verify `sigma(next(src)) <-> next(dst)` for every latch!
    for (src, &dst) in perm.latch_perm.iter().enumerate() {
        let lhs = to_cnf(&perm_var, g.latches[src].next);
        let rhs = to_cnf(&orig_var, g.latches[dst].next);
        check_equiv(&mut *sat, lhs, rhs, &format!("latch {src}->{dst} next"))?;
    }

    // 5. Verify constraint conjunction invariance.
    if !g.constraints.is_empty() {
        let c_orig = encode_and_list(&mut *sat, &mut alloc, &orig_var, &g.constraints);
        let c_perm = encode_and_list(&mut *sat, &mut alloc, &perm_var, &g.constraints);
        check_equiv(&mut *sat, c_perm, c_orig, "constraints")?;
    }

    // 6. Verify bad-state disjunction invariance.
    if !g.bads.is_empty() {
        let b_orig = encode_or_list(&mut *sat, &mut alloc, &orig_var, &g.bads);
        let b_perm = encode_or_list(&mut *sat, &mut alloc, &perm_var, &g.bads);
        check_equiv(&mut *sat, b_perm, b_orig, "bad outputs")?;
    }

    Ok(())
}

#[inline]
fn to_cnf(vars: &[i32], lit: Lit) -> i32 {
    if lit == FALSE {
        return vars[0];
    }
    if lit == TRUE {
        return -vars[0];
    }
    let cv = vars[var(lit) as usize];
    if is_neg(lit) {
        -cv
    } else {
        cv
    }
}

fn emit_and(sat: &mut dyn Sat, out: i32, a: i32, b: i32) {
    sat.add_clause(&[-out, a]);
    sat.add_clause(&[-out, b]);
    sat.add_clause(&[out, -a, -b]);
}

fn encode_and_list(
    sat: &mut dyn Sat,
    alloc: &mut impl FnMut() -> i32,
    vars: &[i32],
    lits: &[Lit],
) -> i32 {
    let mut acc = to_cnf(vars, lits[0]);
    for &l in &lits[1..] {
        let next = alloc();
        let rhs = to_cnf(vars, l);
        emit_and(sat, next, acc, rhs);
        acc = next;
    }
    acc
}

fn encode_or_list(
    sat: &mut dyn Sat,
    alloc: &mut impl FnMut() -> i32,
    vars: &[i32],
    lits: &[Lit],
) -> i32 {
    // OR(l_i) == !AND(!l_i)
    let mut acc = -to_cnf(vars, lits[0]);
    for &l in &lits[1..] {
        let next = alloc();
        let rhs = -to_cnf(vars, l);
        emit_and(sat, next, acc, rhs);
        acc = next;
    }
    -acc
}
