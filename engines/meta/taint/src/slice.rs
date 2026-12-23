//! Selective 2-copy self-composition miter builder over [`informal_ir::Model`].

use crate::analyze::{
    analyze_taint_cone, validate_taint_roots, verify_cone_closure, TaintCone, TaintReport,
    TaintSpec,
};
use informal_ir::{Model, Op, Sort};
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;

/// Errors raised while building a selective 2-copy miter.
#[derive(Debug, Error)]
pub enum TaintError {
    /// An observed node ID does not exist in the input Btor2 model.
    #[error("observation node {0} does not exist in model")]
    MissingObserveNode(u32),
    /// The computed taint cone had a crossing edge into an untainted node or state.
    #[error("taint cone failed closure audit: {0}")]
    ClosureViolation(String),
    /// A taint root ID is missing or is not an allowed `Op::Input` / `Op::State` root.
    #[error("invalid taint root node {id}: {reason}")]
    InvalidRoot {
        /// Offending Btor2 node ID.
        id: u32,
        /// Explanation of why the node cannot serve as a taint root.
        reason: String,
    },
    /// The emitted two-copy Btor2 miter failed re-parsing.
    #[error("generated miter failed Btor2 parse check: {0}")]
    InvalidMiter(String),
}

/// Output of [`build_selective_two_copy`] or [`build_full_two_copy`].
#[derive(Debug, Clone)]
pub struct SlicedMiter {
    /// Resulting self-composed Btor2 model text (ready for `informal-aig` / `informal-bmc`).
    pub btor2: String,
    /// Parsed Btor2 [`Model`] of the miter.
    pub model: Model,
    /// Observation nodes proven structurally non-interfering (outside the taint cone).
    pub statically_safe_observes: Vec<u32>,
    /// Observation nodes checked dynamically via `bad (obs_A != obs_B)` in `model`.
    pub checked_observes: Vec<u32>,
    /// Taint-cone reduction report.
    pub report: TaintReport,
}

/// Build a **selective 2-copy self-composition miter**: untainted nodes/states are
/// shared as a single copy, while only `cone.tainted_nodes` are duplicated into Copy B.
pub fn build_selective_two_copy(
    model: &Model,
    spec: &TaintSpec,
    observe_ids: &[u32],
) -> Result<SlicedMiter, TaintError> {
    validate_taint_roots(model, spec)
        .map_err(|(id, reason)| TaintError::InvalidRoot { id, reason })?;
    let cone = analyze_taint_cone(model, spec);
    verify_cone_closure(model, &cone).map_err(TaintError::ClosureViolation)?;
    emit_two_copy(model, &cone, observe_ids)
}

/// Build a **full (naive) 2-copy self-composition miter** duplicating every state and
/// combinational node (used as a differential oracle against [`build_selective_two_copy`]).
pub fn build_full_two_copy(
    model: &Model,
    spec: &TaintSpec,
    observe_ids: &[u32],
) -> Result<SlicedMiter, TaintError> {
    validate_taint_roots(model, spec)
        .map_err(|(id, reason)| TaintError::InvalidRoot { id, reason })?;
    let mut tainted_nodes = BTreeSet::new();
    let mut tainted_states = BTreeSet::new();
    for line in model.lines() {
        match line.op {
            Op::State => {
                tainted_nodes.insert(line.id);
                tainted_states.insert(line.id);
            }
            Op::Input => {
                if spec.secret_ids.contains(&line.id) {
                    tainted_nodes.insert(line.id);
                }
            }
            Op::Bad
            | Op::Constraint
            | Op::Fair
            | Op::Justice
            | Op::Output
            | Op::Init
            | Op::Next => {}
            _ => {
                tainted_nodes.insert(line.id);
            }
        }
    }
    let base = analyze_taint_cone(model, spec);
    let full_cone = TaintCone {
        roots: base.roots,
        tainted_nodes,
        tainted_states,
        report: TaintReport {
            total_states: base.report.total_states,
            tainted_states: base.report.total_states,
            shared_states: 0,
            total_state_bits: base.report.total_state_bits,
            tainted_state_bits: base.report.total_state_bits,
            shared_bit_fraction: 0.0,
        },
    };
    emit_two_copy(model, &full_cone, observe_ids)
}

fn emit_two_copy(
    model: &Model,
    cone: &TaintCone,
    observe_ids: &[u32],
) -> Result<SlicedMiter, TaintError> {
    for &obs in observe_ids {
        if model.line(obs).is_none() {
            return Err(TaintError::MissingObserveNode(obs));
        }
    }

    let mut out = String::new();
    let mut next_id = model.last_id().unwrap_or(0) + 1;
    let mut bool_sort_id: Option<u32> = None;

    // Collect every state that already has an explicit `Op::Init` in `model`.
    let states_with_init: BTreeSet<u32> = model
        .lines()
        .filter(|line| line.op == Op::Init && line.args.len() == 2)
        .map(|line| line.args[0].unsigned_abs() as u32)
        .collect();

    // 1. Copy A: emit all sorts and lines except original `bad` / `fair` / `justice` / `output`,
    //    and drop `Op::Init` for root states symmetrically with Copy B so secret/X root states
    //    can diverge freely at time 0 in both copies.
    for entry in model.entries() {
        match entry {
            informal_ir::Entry::Sort { id, sort, symbol } => {
                if *sort == Sort::BitVec(1) && bool_sort_id.is_none() {
                    bool_sort_id = Some(*id);
                }
                write_sort(&mut out, *id, *sort, symbol.as_deref());
            }
            informal_ir::Entry::Line(line) => {
                if matches!(line.op, Op::Bad | Op::Fair | Op::Justice | Op::Output) {
                    continue;
                }
                if line.op == Op::Init && line.args.len() == 2 {
                    let sid = line.args[0].unsigned_abs() as u32;
                    if cone.roots.contains(&sid) {
                        continue;
                    }
                }
                write_line(
                    &mut out,
                    line.id,
                    line.op,
                    line.sort,
                    &line.args,
                    &line.nums,
                    line.symbol.as_deref(),
                );
            }
        }
    }

    let bool_sort = match bool_sort_id {
        Some(id) => id,
        None => {
            let id = next_id;
            next_id += 1;
            write_sort(&mut out, id, Sort::BitVec(1), None);
            id
        }
    };

    // 2. Copy B: duplicate ONLY nodes in `cone.tainted_nodes` (and constraints touching them).
    let mut copy_b: BTreeMap<u32, u32> = BTreeMap::new();
    let mut first_step_id: Option<u32> = None;
    let map_arg = |arg: i64, map: &BTreeMap<u32, u32>| -> i64 {
        let abs = arg.unsigned_abs() as u32;
        let mapped = map.get(&abs).copied().unwrap_or(abs);
        if arg < 0 {
            -i64::from(mapped)
        } else {
            i64::from(mapped)
        }
    };

    for line in model.lines() {
        match line.op {
            Op::Bad | Op::Fair | Op::Justice | Op::Output => continue,
            Op::Init if line.args.len() == 2 => {
                let sid = line.args[0].unsigned_abs() as u32;
                if let Some(&sid_b) = copy_b.get(&sid) {
                    // Taint roots are allowed to diverge freely at time 0; non-root tainted
                    // states keep identical reset initialization in Copy B.
                    if !cone.roots.contains(&sid) {
                        let init_b = map_arg(line.args[1], &copy_b);
                        let id = next_id;
                        next_id += 1;
                        write_line(
                            &mut out,
                            id,
                            Op::Init,
                            line.sort,
                            &[i64::from(sid_b), init_b],
                            &[],
                            None,
                        );
                    }
                }
            }
            Op::Next if line.args.len() == 2 => {
                let sid = line.args[0].unsigned_abs() as u32;
                if let Some(&sid_b) = copy_b.get(&sid) {
                    let expr_b = map_arg(line.args[1], &copy_b);
                    let id = next_id;
                    next_id += 1;
                    write_line(
                        &mut out,
                        id,
                        Op::Next,
                        line.sort,
                        &[i64::from(sid_b), expr_b],
                        &[],
                        None,
                    );
                }
            }
            Op::Constraint if line.args.len() == 1 => {
                let arg_id = line.args[0].unsigned_abs() as u32;
                if copy_b.contains_key(&arg_id) {
                    let c_b = map_arg(line.args[0], &copy_b);
                    let id = next_id;
                    next_id += 1;
                    write_line(&mut out, id, Op::Constraint, None, &[c_b], &[], None);
                }
            }
            _ => {
                if cone.tainted_nodes.contains(&line.id) {
                    let id_b = next_id;
                    next_id += 1;
                    let args_b: Vec<i64> = line.args.iter().map(|&a| map_arg(a, &copy_b)).collect();
                    let sym_b = line.symbol.as_ref().map(|s| format!("{s}__copy_b"));
                    write_line(
                        &mut out,
                        id_b,
                        line.op,
                        line.sort,
                        &args_b,
                        &line.nums,
                        sym_b.as_deref(),
                    );
                    copy_b.insert(line.id, id_b);
                    // Non-root uninitialized states duplicated into Copy B (e.g. in full
                    // two-copy or when tainted via `next`) must start equal to Copy A:
                    // `r_B(0) == r_A(0)`. Gate `eq(r_A, r_B)` with a single lazy 1-bit
                    // `taint_first_step` latch (`init 1`, `next 0`) instead of `Init::Expr`.
                    if line.op == Op::State
                        && !cone.roots.contains(&line.id)
                        && !states_with_init.contains(&line.id)
                    {
                        let fs_id = match first_step_id {
                            Some(id) => id,
                            None => {
                                let z1 = next_id;
                                next_id += 1;
                                write_line(&mut out, z1, Op::Zero, Some(bool_sort), &[], &[], None);
                                let o1 = next_id;
                                next_id += 1;
                                write_line(&mut out, o1, Op::One, Some(bool_sort), &[], &[], None);
                                let fs = next_id;
                                next_id += 1;
                                write_line(
                                    &mut out,
                                    fs,
                                    Op::State,
                                    Some(bool_sort),
                                    &[],
                                    &[],
                                    Some("taint_first_step"),
                                );
                                let fs_init = next_id;
                                next_id += 1;
                                write_line(
                                    &mut out,
                                    fs_init,
                                    Op::Init,
                                    Some(bool_sort),
                                    &[i64::from(fs), i64::from(o1)],
                                    &[],
                                    None,
                                );
                                let fs_next = next_id;
                                next_id += 1;
                                write_line(
                                    &mut out,
                                    fs_next,
                                    Op::Next,
                                    Some(bool_sort),
                                    &[i64::from(fs), i64::from(z1)],
                                    &[],
                                    None,
                                );
                                first_step_id = Some(fs);
                                fs
                            }
                        };
                        let eq_id = next_id;
                        next_id += 1;
                        write_line(
                            &mut out,
                            eq_id,
                            Op::Eq,
                            Some(bool_sort),
                            &[i64::from(line.id), i64::from(id_b)],
                            &[],
                            None,
                        );
                        let imp_id = next_id;
                        next_id += 1;
                        write_line(
                            &mut out,
                            imp_id,
                            Op::Implies,
                            Some(bool_sort),
                            &[i64::from(fs_id), i64::from(eq_id)],
                            &[],
                            None,
                        );
                        let con_id = next_id;
                        next_id += 1;
                        write_line(
                            &mut out,
                            con_id,
                            Op::Constraint,
                            None,
                            &[i64::from(imp_id)],
                            &[],
                            None,
                        );
                    }
                }
            }
        }
    }

    // 3. Emit non-interference / X-divergence bad outputs for observed nodes.
    let mut statically_safe_observes = Vec::new();
    let mut checked_observes = Vec::new();
    for &obs in observe_ids {
        if let Some(&obs_b) = copy_b.get(&obs) {
            let neq_id = next_id;
            next_id += 1;
            write_line(
                &mut out,
                neq_id,
                Op::Neq,
                Some(bool_sort),
                &[i64::from(obs), i64::from(obs_b)],
                &[],
                None,
            );
            let bad_id = next_id;
            next_id += 1;
            let label = format!("taint_leak_{obs}");
            write_line(
                &mut out,
                bad_id,
                Op::Bad,
                None,
                &[i64::from(neq_id)],
                &[],
                Some(&label),
            );
            checked_observes.push(obs);
        } else {
            statically_safe_observes.push(obs);
        }
    }

    let parsed = informal_ir::parse(&out).map_err(|e| TaintError::InvalidMiter(e.to_string()))?;
    Ok(SlicedMiter {
        btor2: out,
        model: parsed,
        statically_safe_observes,
        checked_observes,
        report: cone.report.clone(),
    })
}

fn write_sort(out: &mut String, id: u32, sort: Sort, symbol: Option<&str>) {
    use std::fmt::Write;
    match sort {
        Sort::BitVec(w) => {
            let _ = write!(out, "{id} sort bitvec {w}");
        }
        Sort::Array { index, element } => {
            let _ = write!(out, "{id} sort array {index} {element}");
        }
    }
    if let Some(s) = symbol {
        let _ = write!(out, " {s}");
    }
    out.push('\n');
}

fn write_line(
    out: &mut String,
    id: u32,
    op: Op,
    sort: Option<u32>,
    args: &[i64],
    nums: &[String],
    symbol: Option<&str>,
) {
    use std::fmt::Write;
    let _ = write!(out, "{id} {}", op.name());
    if let Some(s) = sort {
        let _ = write!(out, " {s}");
    }
    for a in args {
        let _ = write!(out, " {a}");
    }
    for n in nums {
        let _ = write!(out, " {n}");
    }
    if let Some(sym) = symbol {
        let _ = write!(out, " {sym}");
    }
    out.push('\n');
}
