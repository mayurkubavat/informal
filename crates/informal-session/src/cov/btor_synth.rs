//! Btor2 IR traversal and synthesis helpers for MC/DC, FEC, and FSM UNR obligations.

use crate::session::Session;
use informal_ir::{Entry, Model, Op, Sort};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;

/// Maximum recursion depth when expanding 1-bit Boolean DAGs for MC/DC and FEC.
pub(super) const MAX_BOOL_DAG_DEPTH: usize = 12;
/// Maximum atomic condition leaves per Boolean root.
const MAX_BOOL_LEAVES: usize = 16;

pub(super) fn session_clock_names(s: &Session) -> HashSet<String> {
    let top_prefix = s
        .design
        .top
        .as_deref()
        .map(|t| format!("{t}."))
        .unwrap_or_default();
    s.clocks
        .iter()
        .flat_map(|c| [c.signal.clone(), format!("{top_prefix}{}", c.signal)])
        .collect()
}

pub(super) fn is_internal_sym(sym: &str, clock_names: &HashSet<String>) -> bool {
    sym.starts_with("informal_")
        || sym.contains("_sva_")
        || sym.contains("_past_")
        || sym.contains("_was_")
        || sym.contains("_clk_")
        || sym.contains("_cov_")
        || clock_names.contains(sym)
}

pub(super) fn strip_targets(btor: &str) -> String {
    btor.lines()
        .filter(|l| {
            !matches!(
                l.split_whitespace().nth(1),
                Some("bad" | "fair" | "justice")
            )
        })
        .flat_map(|l| [l, "\n"])
        .collect()
}

pub(super) fn sanitize_sym(raw: &str) -> String {
    crate::sym_util::sanitize_cov_sym(raw)
}

pub(super) fn build_node_names(engine_m: &Model, full_m: &Model) -> HashMap<u32, String> {
    let mut names: HashMap<u32, String> = HashMap::new();
    for l in engine_m.lines() {
        if let Some(sym) = &l.symbol {
            names.entry(l.id).or_insert_with(|| sym.clone());
        }
    }
    for l in full_m.lines() {
        if l.op == Op::Output {
            if let (Some(&arg), Some(sym)) = (l.args.first(), &l.symbol) {
                let nid = arg.unsigned_abs() as u32;
                if engine_m.line(nid).is_some() {
                    names.entry(nid).or_insert_with(|| sym.clone());
                }
            }
        }
    }
    names
}

pub(super) fn describe_node(m: &Model, names: &HashMap<u32, String>, id: u32) -> String {
    if let Some(sym) = names.get(&id) {
        return sym.clone();
    }
    if let Some(l) = m.line(id) {
        if matches!(l.op, Op::Eq | Op::Neq) && l.args.len() == 2 {
            let a0 = l.args[0].unsigned_abs() as u32;
            let a1 = l.args[1].unsigned_abs() as u32;
            let op_s = if l.op == Op::Eq { "eq" } else { "neq" };
            if let (Some(lhs), Some(val)) = (names.get(&a0), const_u64(m, a1)) {
                return format!("{lhs}_{op_s}_{val}");
            }
            if let (Some(val), Some(rhs)) = (const_u64(m, a0), names.get(&a1)) {
                return format!("{rhs}_{op_s}_{val}");
            }
        }
    }
    format!("n{id}")
}

fn const_u64(m: &Model, id: u32) -> Option<u64> {
    let l = m.line(id)?;
    let w = l.sort.and_then(|s| m.width(s)).unwrap_or(1);
    match l.op {
        Op::Zero => Some(0),
        Op::One => Some(1),
        Op::Ones => Some(if w >= 64 { u64::MAX } else { (1u64 << w) - 1 }),
        Op::Const => u64::from_str_radix(l.nums.first()?, 2).ok(),
        Op::Constd => l.nums.first()?.parse::<u64>().ok(),
        Op::Consth => u64::from_str_radix(l.nums.first()?, 16).ok(),
        _ => None,
    }
}

pub(super) fn is_const_op(op: Op) -> bool {
    matches!(
        op,
        Op::Zero | Op::One | Op::Ones | Op::Const | Op::Constd | Op::Consth
    )
}

pub(super) fn is_bool_gate(m: &Model, id: u32) -> bool {
    let Some(l) = m.line(id) else { return false };
    let Some(srt) = l.sort else { return false };
    if m.width(srt) != Some(1) {
        return false;
    }
    matches!(
        l.op,
        Op::And
            | Op::Or
            | Op::Xor
            | Op::Nand
            | Op::Nor
            | Op::Xnor
            | Op::Not
            | Op::Iff
            | Op::Implies
            | Op::Ite
    )
}

pub(super) fn collect_rtl_nodes(
    engine_m: &Model,
    full_m: &Model,
    clock_names: &HashSet<String>,
) -> HashSet<u32> {
    let mut internal_ids: HashSet<u32> = HashSet::new();
    for l in engine_m.lines() {
        if matches!(l.op, Op::State | Op::Input) {
            if let Some(sym) = l.symbol.as_deref() {
                if is_internal_sym(sym, clock_names) {
                    internal_ids.insert(l.id);
                }
            }
        }
    }

    let mut todo: Vec<u32> = Vec::new();
    for l in engine_m.lines() {
        if l.op == Op::Next && l.args.len() >= 2 {
            let st_id = l.args[0].unsigned_abs() as u32;
            if !internal_ids.contains(&st_id) {
                todo.push(l.args[1].unsigned_abs() as u32);
            }
        }
    }
    for l in full_m.lines() {
        if l.op == Op::Output {
            let skip = l
                .symbol
                .as_deref()
                .is_some_and(|sym| is_internal_sym(sym, clock_names));
            if !skip {
                if let Some(&arg) = l.args.first() {
                    let nid = arg.unsigned_abs() as u32;
                    if engine_m.line(nid).is_some() {
                        todo.push(nid);
                    }
                }
            }
        }
    }

    let mut visited: HashSet<u32> = HashSet::new();
    while let Some(id) = todo.pop() {
        if !visited.insert(id) {
            continue;
        }
        let Some(l) = engine_m.line(id) else { continue };
        if matches!(l.op, Op::State | Op::Input) {
            continue;
        }
        for &arg in &l.args {
            todo.push(arg.unsigned_abs() as u32);
        }
    }
    visited
}

fn find_bv1_sort(m: &Model) -> Option<u32> {
    m.entries().iter().find_map(|e| match e {
        Entry::Sort {
            id,
            sort: Sort::BitVec(1),
            ..
        } => Some(*id),
        _ => None,
    })
}

fn emit_post_rst_gate(
    out: &mut String,
    next_id: &mut u32,
    sort1: u32,
    z1: u32,
    o1: u32,
    skip_steps: u32,
) -> Option<u32> {
    if skip_steps == 0 {
        return None;
    }
    let mut cur = o1;
    for step in 0..skip_steps {
        let st = *next_id;
        *next_id += 1;
        let ini = *next_id;
        *next_id += 1;
        let nxt = *next_id;
        *next_id += 1;
        let _ = writeln!(out, "{st} state {sort1} _cov_post_rst_{step}");
        let _ = writeln!(out, "{ini} init {sort1} {st} {z1}");
        let _ = writeln!(out, "{nxt} next {sort1} {st} {cur}");
        cur = st;
    }
    Some(cur)
}

pub(super) fn collect_bool_leaves(
    m: &Model,
    r: i64,
    depth: usize,
    visited: &mut HashSet<u32>,
    leaves: &mut Vec<u32>,
) {
    if leaves.len() >= MAX_BOOL_LEAVES {
        return;
    }
    let nid = r.unsigned_abs() as u32;
    if !visited.insert(nid) {
        return;
    }
    let Some(l) = m.line(nid) else { return };
    if is_const_op(l.op) {
        return;
    }
    if depth > 0 && is_bool_gate(m, nid) {
        for &arg in &l.args {
            collect_bool_leaves(m, arg, depth - 1, visited, leaves);
        }
    } else if l.sort.and_then(|s| m.width(s)) == Some(1) {
        leaves.push(nid);
    }
}

#[allow(clippy::too_many_arguments)]
fn subst_bool_dag(
    m: &Model,
    r: i64,
    target_leaf: u32,
    target_val: bool,
    sort1: u32,
    z1: u32,
    o1: u32,
    depth: usize,
    next_id: &mut u32,
    extra: &mut String,
    memo: &mut HashMap<u32, i64>,
) -> i64 {
    let nid = r.unsigned_abs() as u32;
    let neg = r < 0;
    if nid == target_leaf {
        return if target_val ^ neg {
            o1 as i64
        } else {
            z1 as i64
        };
    }
    if let Some(&cached) = memo.get(&nid) {
        return if neg { -cached } else { cached };
    }
    if depth == 0 || !is_bool_gate(m, nid) {
        return r;
    }
    let Some(line) = m.line(nid) else { return r };
    let mut new_args = Vec::with_capacity(line.args.len());
    for &arg in &line.args {
        let sub = subst_bool_dag(
            m,
            arg,
            target_leaf,
            target_val,
            sort1,
            z1,
            o1,
            depth - 1,
            next_id,
            extra,
            memo,
        );
        new_args.push(sub);
    }
    if new_args == line.args {
        memo.insert(nid, nid as i64);
        return r;
    }
    let new_id = *next_id;
    *next_id += 1;
    let _ = write!(extra, "{new_id} {} {sort1}", line.op.name());
    for a in &new_args {
        let _ = write!(extra, " {a}");
    }
    extra.push('\n');
    memo.insert(nid, new_id as i64);
    if neg {
        -(new_id as i64)
    } else {
        new_id as i64
    }
}

/// Build an isolated Btor2 model checking `(a_i == polarity) && (F|_{a_i=1} != F|_{a_i=0})`.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_cofactor_btor(
    base_btor: &str,
    m: &Model,
    root_ref: i64,
    leaf_id: u32,
    polarity: bool,
    skip_steps: u32,
    target_sym: &str,
) -> String {
    let mut next_id = m.last_id().unwrap_or(0) + 1;
    let mut extra = String::new();
    let sort1 = match find_bv1_sort(m) {
        Some(s) => s,
        None => {
            let s = next_id;
            next_id += 1;
            let _ = writeln!(extra, "{s} sort bitvec 1");
            s
        }
    };
    let z1 = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{z1} zero {sort1}");
    let o1 = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{o1} one {sort1}");

    let mut memo1 = HashMap::new();
    let cof1 = subst_bool_dag(
        m,
        root_ref,
        leaf_id,
        true,
        sort1,
        z1,
        o1,
        MAX_BOOL_DAG_DEPTH,
        &mut next_id,
        &mut extra,
        &mut memo1,
    );
    let mut memo0 = HashMap::new();
    let cof0 = subst_bool_dag(
        m,
        root_ref,
        leaf_id,
        false,
        sort1,
        z1,
        o1,
        MAX_BOOL_DAG_DEPTH,
        &mut next_id,
        &mut extra,
        &mut memo0,
    );

    let diff = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{diff} xor {sort1} {cof1} {cof0}");

    let lit = if polarity {
        leaf_id as i64
    } else {
        -(leaf_id as i64)
    };
    let cond = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{cond} and {sort1} {lit} {diff}");

    let final_cond = if let Some(post_rst) =
        emit_post_rst_gate(&mut extra, &mut next_id, sort1, z1, o1, skip_steps)
    {
        let g = next_id;
        next_id += 1;
        let _ = writeln!(extra, "{g} and {sort1} {post_rst} {cond}");
        g
    } else {
        cond
    };
    let bad = next_id;
    let _ = writeln!(extra, "{bad} bad {final_cond} {}", sanitize_sym(target_sym));

    let mut full = String::with_capacity(base_btor.len() + extra.len());
    full.push_str(base_btor);
    full.push_str(&extra);
    full
}

/// Build an isolated Btor2 model checking `(sel == polarity) && (t != e)` for a mux `ite(sel, t, e)`.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_mux_cond_btor(
    base_btor: &str,
    m: &Model,
    sel_ref: i64,
    then_ref: i64,
    else_ref: i64,
    polarity: bool,
    skip_steps: u32,
    target_sym: &str,
) -> String {
    let mut next_id = m.last_id().unwrap_or(0) + 1;
    let mut extra = String::new();
    let sort1 = match find_bv1_sort(m) {
        Some(s) => s,
        None => {
            let s = next_id;
            next_id += 1;
            let _ = writeln!(extra, "{s} sort bitvec 1");
            s
        }
    };
    let z1 = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{z1} zero {sort1}");
    let o1 = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{o1} one {sort1}");

    let diff = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{diff} neq {sort1} {then_ref} {else_ref}");

    let lit = if polarity { sel_ref } else { -sel_ref };
    let cond = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{cond} and {sort1} {lit} {diff}");

    let final_cond = if let Some(post_rst) =
        emit_post_rst_gate(&mut extra, &mut next_id, sort1, z1, o1, skip_steps)
    {
        let g = next_id;
        next_id += 1;
        let _ = writeln!(extra, "{g} and {sort1} {post_rst} {cond}");
        g
    } else {
        cond
    };
    let bad = next_id;
    let _ = writeln!(extra, "{bad} bad {final_cond} {}", sanitize_sym(target_sym));

    let mut full = String::with_capacity(base_btor.len() + extra.len());
    full.push_str(base_btor);
    full.push_str(&extra);
    full
}

pub(super) fn build_fsm_state_btor(
    base_btor: &str,
    m: &Model,
    state_id: u32,
    state_sort: u32,
    state_val: u64,
    skip_steps: u32,
    target_sym: &str,
) -> String {
    let mut next_id = m.last_id().unwrap_or(0) + 1;
    let mut extra = String::new();
    let sort1 = match find_bv1_sort(m) {
        Some(s) => s,
        None => {
            let s = next_id;
            next_id += 1;
            let _ = writeln!(extra, "{s} sort bitvec 1");
            s
        }
    };
    let z1 = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{z1} zero {sort1}");
    let o1 = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{o1} one {sort1}");

    let cval = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{cval} constd {state_sort} {state_val}");
    let eq = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{eq} eq {sort1} {state_id} {cval}");

    let final_cond = if let Some(post_rst) =
        emit_post_rst_gate(&mut extra, &mut next_id, sort1, z1, o1, skip_steps)
    {
        let g = next_id;
        next_id += 1;
        let _ = writeln!(extra, "{g} and {sort1} {post_rst} {eq}");
        g
    } else {
        eq
    };
    let bad = next_id;
    let _ = writeln!(extra, "{bad} bad {final_cond} {}", sanitize_sym(target_sym));

    let mut full = String::with_capacity(base_btor.len() + extra.len());
    full.push_str(base_btor);
    full.push_str(&extra);
    full
}

/// Returns `true` when `root_ref`'s combinational backward cone touches any
/// clock-phase or computed-clock helper state in `phase_states`.
fn depends_on_any_state(m: &Model, root_ref: i64, phase_states: &HashSet<u32>) -> bool {
    let mut stack = vec![root_ref.unsigned_abs() as u32];
    let mut seen = HashSet::new();
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        if phase_states.contains(&id) {
            return true;
        }
        let Some(l) = m.line(id) else { continue };
        if matches!(l.op, Op::State | Op::Input) {
            continue;
        }
        for &arg in &l.args {
            stack.push(arg.unsigned_abs() as u32);
        }
    }
    false
}

/// Detects the clock-edge enable expression `clk_edge` wrapping `Op::Next` of
/// `state_id` in dual-edge or multi-clock models (`ite(clk_edge, next_val, state_id)`
/// or `ite(rst, rst_val, ite(clk_edge, next_val, state_id))`), returning `None`
/// for single-clock single-edge registers so genuine data-enable self-loops stay intact.
fn detect_fsm_clk_edge(m: &Model, state_id: u32) -> Option<i64> {
    let phase_states: HashSet<u32> = m
        .lines()
        .filter(|l| {
            l.op == Op::State
                && l.symbol.as_deref().is_some_and(|s| {
                    s.ends_with("_clock_phase")
                        || s.starts_with("informal_clk_")
                        || s.starts_with("svlang_clk_")
                })
        })
        .map(|l| l.id)
        .collect();
    if phase_states.is_empty() {
        return None;
    }
    let mut cur = m
        .lines()
        .find(|l| l.op == Op::Next && l.args.first().copied() == Some(state_id as i64))?
        .args
        .get(1)
        .copied()?;
    for _ in 0..4 {
        if cur <= 0 {
            return None;
        }
        let l = m.line(cur as u32)?;
        if l.op != Op::Ite || l.args.len() < 3 {
            return None;
        }
        let (cond, then_arg, else_arg) = (l.args[0], l.args[1], l.args[2]);
        if else_arg == state_id as i64 && depends_on_any_state(m, cond, &phase_states) {
            return Some(cond);
        }
        if then_arg == state_id as i64 && depends_on_any_state(m, cond, &phase_states) {
            return Some(-cond);
        }
        cur = else_arg;
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_fsm_trans_btor(
    base_btor: &str,
    m: &Model,
    state_id: u32,
    state_sort: u32,
    from_val: u64,
    to_val: u64,
    skip_steps: u32,
    target_sym: &str,
) -> String {
    let clk_edge = detect_fsm_clk_edge(m, state_id);
    let mut next_id = m.last_id().unwrap_or(0) + 1;
    let mut extra = String::new();
    let sort1 = match find_bv1_sort(m) {
        Some(s) => s,
        None => {
            let s = next_id;
            next_id += 1;
            let _ = writeln!(extra, "{s} sort bitvec 1");
            s
        }
    };
    let z1 = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{z1} zero {sort1}");
    let o1 = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{o1} one {sort1}");

    let post_rst =
        emit_post_rst_gate(&mut extra, &mut next_id, sort1, z1, o1, skip_steps).unwrap_or(o1);

    // Track 1-cycle previous state and post-reset validity so constraints hold at both cycles.
    // On dual-edge/multi-clock models (`clk_edge` present), latch previous state only on active
    // clock edges and gate the transition arc with `clk_edge` so idle hold steps never trigger
    // spurious `S -> S` self-loops.
    let z_st = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{z_st} zero {state_sort}");
    let prev_st = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{prev_st} state {state_sort} _cov_fsm_prev_st");
    let prev_st_ini = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{prev_st_ini} init {state_sort} {prev_st} {z_st}");
    let prev_st_src = if let Some(ce) = clk_edge {
        let upd = next_id;
        next_id += 1;
        let _ = writeln!(extra, "{upd} ite {state_sort} {ce} {state_id} {prev_st}");
        upd
    } else {
        state_id
    };
    let prev_st_nxt = next_id;
    next_id += 1;
    let _ = writeln!(
        extra,
        "{prev_st_nxt} next {state_sort} {prev_st} {prev_st_src}"
    );

    let prev_v = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{prev_v} state {sort1} _cov_fsm_prev_valid");
    let prev_v_ini = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{prev_v_ini} init {sort1} {prev_v} {z1}");
    let prev_v_src = if let Some(ce) = clk_edge {
        let upd = next_id;
        next_id += 1;
        let _ = writeln!(extra, "{upd} ite {sort1} {ce} {post_rst} {prev_v}");
        upd
    } else {
        post_rst
    };
    let prev_v_nxt = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{prev_v_nxt} next {sort1} {prev_v} {prev_v_src}");

    let c_from = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{c_from} constd {state_sort} {from_val}");
    let c_to = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{c_to} constd {state_sort} {to_val}");

    let eq_from = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{eq_from} eq {sort1} {prev_st} {c_from}");
    let eq_to = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{eq_to} eq {sort1} {state_id} {c_to}");
    let arc = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{arc} and {sort1} {eq_from} {eq_to}");
    let gated_arc = if let Some(ce) = clk_edge {
        let ga = next_id;
        next_id += 1;
        let _ = writeln!(extra, "{ga} and {sort1} {arc} {ce}");
        ga
    } else {
        arc
    };
    let valid = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{valid} and {sort1} {prev_v} {post_rst}");
    let final_cond = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{final_cond} and {sort1} {valid} {gated_arc}");
    let bad = next_id;
    let _ = writeln!(extra, "{bad} bad {final_cond} {}", sanitize_sym(target_sym));

    let mut full = String::with_capacity(base_btor.len() + extra.len());
    full.push_str(base_btor);
    full.push_str(&extra);
    full
}

pub(super) fn collect_fsm_constants(m: &Model, state_id: u32, width: u32) -> (BTreeSet<u64>, bool) {
    let mut vals = BTreeSet::new();
    let mut compared_to_const = false;
    let max_val = if width >= 64 {
        u64::MAX
    } else {
        (1u64 << width) - 1
    };
    for l in m.lines() {
        match l.op {
            Op::Init if l.args.first().map(|a| a.unsigned_abs() as u32) == Some(state_id) => {
                if let Some(&arg) = l.args.get(1) {
                    if let Some(v) = const_u64(m, arg.unsigned_abs() as u32) {
                        vals.insert(v & max_val);
                    }
                }
            }
            Op::Eq | Op::Neq if l.args.len() == 2 => {
                let a0 = l.args[0].unsigned_abs() as u32;
                let a1 = l.args[1].unsigned_abs() as u32;
                if a0 == state_id {
                    if let Some(v) = const_u64(m, a1) {
                        vals.insert(v & max_val);
                        compared_to_const = true;
                    }
                } else if a1 == state_id {
                    if let Some(v) = const_u64(m, a0) {
                        vals.insert(v & max_val);
                        compared_to_const = true;
                    }
                }
            }
            _ => {}
        }
    }
    // Also collect constant leaves inside `Next(state_id, ...)` cone of the same width.
    let mut todo: Vec<u32> = m
        .lines()
        .filter(|l| {
            l.op == Op::Next && l.args.first().map(|a| a.unsigned_abs() as u32) == Some(state_id)
        })
        .filter_map(|l| l.args.get(1).map(|a| a.unsigned_abs() as u32))
        .collect();
    let mut seen = HashSet::new();
    while let Some(nid) = todo.pop() {
        if !seen.insert(nid) {
            continue;
        }
        let Some(l) = m.line(nid) else { continue };
        if l.sort.and_then(|s| m.width(s)) == Some(width) {
            if let Some(v) = const_u64(m, nid) {
                vals.insert(v & max_val);
                continue;
            }
        }
        if matches!(l.op, Op::Ite) && l.args.len() == 3 {
            todo.push(l.args[1].unsigned_abs() as u32);
            todo.push(l.args[2].unsigned_abs() as u32);
        }
    }
    (vals, compared_to_const)
}
