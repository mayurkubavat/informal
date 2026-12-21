//! Concrete CEX feasibility checking and lazy word-level relational predicate
//! synthesis (`a == b`, `a - b == c`, range bounds, control-predicate
//! equivalences and implications) with independent inductive verification.
//!
//! # Soundness Invariant
//! Every synthesized [`WordInvariant`] and [`ProvedAxiom`] is checked on the
//! full concrete Btor2 model before being admitted:
//! - `AlwaysConst` and `Implies` require either 0-step combinational implication
//!   from previously proved invariants (`Assumed => P`) or 1-step induction
//!   (`Init => P` and `Assumed /\ P /\ T => P'`).
//! - `InitConst` requires `Init => P` at frame 0.
//! - Cooperative cancellation (`stop`) aborts candidate probes cleanly without
//!   ever treating an interrupted/unknown SAT call as `Unsat`.

use crate::partition::{ProvedAxiom, SplitPartition};
use anyhow::{anyhow, Result};
use informal_aig::btor::from_btor2;
use informal_aig::Aig;
use informal_bmc::certify::{self, Trace};
use informal_bmc::unroll::Unroll;
use informal_ir::{Model, Op, Sort};
use informal_sat::{Answer, Sat};
use serde::Serialize;
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;

/// A word-level datapath invariant proved inductively on the concrete model.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub enum WordInvariant {
    /// Two equal-width datapath states are always equal: `a == b`.
    Eq {
        /// First Btor2 state ID.
        a: u32,
        /// Second Btor2 state ID.
        b: u32,
        /// Human-readable invariant description.
        label: String,
    },
    /// Difference relation over three equal-width datapath states: `a - b == c`.
    DiffEq {
        /// Minuend Btor2 state ID.
        a: u32,
        /// Subtrahend Btor2 state ID.
        b: u32,
        /// Difference Btor2 state ID.
        c: u32,
        /// Human-readable invariant description.
        label: String,
    },
    /// Unsigned upper bound against a model constant: `a <= const_id`.
    UleConst {
        /// Bounded Btor2 state ID.
        a: u32,
        /// Btor2 constant node ID giving the upper bound.
        const_id: u32,
        /// Human-readable invariant description.
        label: String,
    },
}

impl WordInvariant {
    /// Return the human-readable label of this word-level invariant.
    pub fn label(&self) -> &str {
        match self {
            WordInvariant::Eq { label, .. }
            | WordInvariant::DiffEq { label, .. }
            | WordInvariant::UleConst { label, .. } => label,
        }
    }
}

/// Check whether the concrete model actually has a counterexample at `depth`.
/// If feasible, returns a replay-verified [`Trace`] on `concrete_aig`.
pub fn check_concrete_cex(
    concrete_aig: &Aig,
    depth: usize,
    make_sat: &(dyn Fn() -> Box<dyn Sat> + Sync),
) -> Option<Trace> {
    check_concrete_cex_until(concrete_aig, depth, make_sat, &|| false)
}

/// [`check_concrete_cex`] with cooperative cancellation via `stop`.
pub fn check_concrete_cex_until(
    concrete_aig: &Aig,
    depth: usize,
    make_sat: &(dyn Fn() -> Box<dyn Sat> + Sync),
    stop: &dyn Fn() -> bool,
) -> Option<Trace> {
    if stop() {
        return None;
    }
    certify::find_unsafe(concrete_aig, depth, make_sat, stop).ok()
}

/// Build an augmented Btor2 model from `base` with `assumed_word_invs` and
/// `assumed_axioms` added as `constraint`s, and `probe_bad` added as the sole
/// `bad` output (replacing existing `bad` lines).
fn build_probe_model(
    base: &Model,
    assumed_word_invs: &[WordInvariant],
    assumed_axioms: &[ProvedAxiom],
    emit_probe: impl FnOnce(&mut String, &mut u32, u32) -> Result<u32>,
) -> Result<Aig> {
    let mut text = String::new();
    let mut one_bit_sort: Option<u32> = None;
    let mut next_id = base.last_id().unwrap_or(0) + 1;

    for entry in base.entries() {
        match entry {
            informal_ir::Entry::Sort { id, sort, symbol } => {
                match sort {
                    Sort::BitVec(w) => {
                        if *w == 1 && one_bit_sort.is_none() {
                            one_bit_sort = Some(*id);
                        }
                        let _ = write!(text, "{id} sort bitvec {w}");
                    }
                    Sort::Array { index, element } => {
                        let _ = write!(text, "{id} sort array {index} {element}");
                    }
                }
                if let Some(sym) = symbol {
                    let _ = write!(text, " {sym}");
                }
                text.push('\n');
            }
            informal_ir::Entry::Line(line) => {
                // Drop original `bad`/`fair`/`justice` lines; keep all state/init/next/constraints.
                if matches!(line.op, Op::Bad | Op::Fair | Op::Justice) {
                    continue;
                }
                let _ = write!(text, "{} {}", line.id, line.op.name());
                if let Some(s) = line.sort {
                    let _ = write!(text, " {s}");
                }
                for &a in &line.args {
                    let _ = write!(text, " {a}");
                }
                for n in &line.nums {
                    let _ = write!(text, " {n}");
                }
                if let Some(sym) = &line.symbol {
                    let _ = write!(text, " {sym}");
                }
                text.push('\n');
            }
        }
    }

    let bit1 = match one_bit_sort {
        Some(s) => s,
        None => {
            let id = next_id;
            next_id += 1;
            let _ = writeln!(text, "{id} sort bitvec 1");
            id
        }
    };

    // Add previously proved word-level invariants as constraints.
    for inv in assumed_word_invs {
        let hold = emit_word_inv_node(base, inv, &mut text, &mut next_id, bit1)?;
        let c = next_id;
        next_id += 1;
        let _ = writeln!(text, "{c} constraint {hold}");
    }

    // Add previously proved interface axioms (state-level) as constraints.
    for ax in assumed_axioms {
        match ax {
            ProvedAxiom::Implies {
                lhs_id,
                lhs_val,
                rhs_id,
                rhs_val,
                ..
            } => {
                let l = if *lhs_val {
                    i64::from(*lhs_id)
                } else {
                    -i64::from(*lhs_id)
                };
                let r = if *rhs_val {
                    i64::from(*rhs_id)
                } else {
                    -i64::from(*rhs_id)
                };
                let imp = next_id;
                next_id += 1;
                let _ = writeln!(text, "{imp} implies {bit1} {l} {r}");
                let c = next_id;
                next_id += 1;
                let _ = writeln!(text, "{c} constraint {imp}");
            }
            ProvedAxiom::AlwaysConst { node_id, value, .. } => {
                let lit = if *value {
                    i64::from(*node_id)
                } else {
                    -i64::from(*node_id)
                };
                let c = next_id;
                next_id += 1;
                let _ = writeln!(text, "{c} constraint {lit}");
            }
            ProvedAxiom::InitConst { .. } => {}
        }
    }

    // Emit the target predicate `hold` (1 when predicate holds), then `bad = !hold`.
    let hold_id = emit_probe(&mut text, &mut next_id, bit1)?;
    let bad_id = next_id;
    let _ = writeln!(text, "{bad_id} bad -{hold_id}");

    let parsed =
        informal_ir::parse(&text).map_err(|e| anyhow!("probe Btor2 parse failed: {e}\n{text}"))?;
    from_btor2(&parsed)
}

fn emit_word_inv_node(
    base: &Model,
    inv: &WordInvariant,
    text: &mut String,
    next_id: &mut u32,
    bit1: u32,
) -> Result<u32> {
    match inv {
        WordInvariant::Eq { a, b, .. } => {
            let id = *next_id;
            *next_id += 1;
            let _ = writeln!(text, "{id} eq {bit1} {a} {b}");
            Ok(id)
        }
        WordInvariant::DiffEq { a, b, c, .. } => {
            let sort = base
                .line(*a)
                .and_then(|l| l.sort)
                .ok_or_else(|| anyhow!("missing sort for state {a}"))?;
            let sub_id = *next_id;
            *next_id += 1;
            let _ = writeln!(text, "{sub_id} sub {sort} {a} {b}");
            let eq_id = *next_id;
            *next_id += 1;
            let _ = writeln!(text, "{eq_id} eq {bit1} {sub_id} {c}");
            Ok(eq_id)
        }
        WordInvariant::UleConst { a, const_id, .. } => {
            let id = *next_id;
            *next_id += 1;
            let _ = writeln!(text, "{id} ulte {bit1} {a} {const_id}");
            Ok(id)
        }
    }
}

/// Check whether `bad` (negation of candidate predicate) is unreachable at frame 0.
fn check_init_holds(
    probe_aig: &Aig,
    make_sat: &(dyn Fn() -> Box<dyn Sat> + Sync),
    stop: &dyn Fn() -> bool,
) -> bool {
    if stop() {
        return false;
    }
    let mut u = Unroll::new(probe_aig, make_sat(), false);
    if u.add_frame_until(true, stop).is_none() || stop() {
        return false;
    }
    let bad = u.lit(0, probe_aig.bads[0]);
    u.sat.solve(&[bad]) == Answer::Unsat
}

/// Check whether `bad` is unreachable in any state satisfying the constraints
/// (0-step combinational implication: `assumed => pred`).
fn check_comb_implied(
    probe_aig: &Aig,
    make_sat: &(dyn Fn() -> Box<dyn Sat> + Sync),
    stop: &dyn Fn() -> bool,
) -> bool {
    if stop() {
        return false;
    }
    let mut u = Unroll::new(probe_aig, make_sat(), true);
    if u.add_frame_until(true, stop).is_none() || stop() {
        return false;
    }
    let bad = u.lit(0, probe_aig.bads[0]);
    u.sat.solve(&[bad]) == Answer::Unsat
}

/// Check 1-step consecution: assuming `!bad` in frame 0 (plus constraints in
/// frames 0 and 1), is `bad` UNSAT in frame 1?
fn check_step_inductive(
    probe_aig: &Aig,
    make_sat: &(dyn Fn() -> Box<dyn Sat> + Sync),
    stop: &dyn Fn() -> bool,
) -> bool {
    if stop() {
        return false;
    }
    let mut u = Unroll::new(probe_aig, make_sat(), true);
    if u.add_frame_until(true, stop).is_none() || u.add_frame_until(true, stop).is_none() || stop()
    {
        return false;
    }
    let hold_0 = -u.lit(0, probe_aig.bads[0]);
    let bad_1 = u.lit(1, probe_aig.bads[0]);
    u.sat.solve(&[hold_0, bad_1]) == Answer::Unsat
}

/// Check full 1-step induction (`Init => P` and `Assumed /\ P /\ T => P'`).
fn check_inductive(
    probe_aig: &Aig,
    make_sat: &(dyn Fn() -> Box<dyn Sat> + Sync),
    stop: &dyn Fn() -> bool,
) -> bool {
    check_init_holds(probe_aig, make_sat, stop) && check_step_inductive(probe_aig, make_sat, stop)
}

/// Synthesize and inductively prove word-level datapath invariants (`a == b`,
/// `a - b == c`, `a <= const`) on the concrete model.
pub fn synthesize_word_invariants(
    model: &Model,
    partition: &SplitPartition,
    make_sat: &(dyn Fn() -> Box<dyn Sat> + Sync),
) -> Result<Vec<WordInvariant>> {
    synthesize_word_invariants_until(model, partition, make_sat, &|| false)
}

/// [`synthesize_word_invariants`] with cooperative cancellation via `stop`.
pub fn synthesize_word_invariants_until(
    model: &Model,
    partition: &SplitPartition,
    make_sat: &(dyn Fn() -> Box<dyn Sat> + Sync),
    stop: &dyn Fn() -> bool,
) -> Result<Vec<WordInvariant>> {
    // Group non-array datapath states by bit-vector width.
    let mut by_width: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for &sid in &partition.datapath_sids {
        if let Some(Sort::BitVec(w)) = model
            .line(sid)
            .and_then(|l| l.sort)
            .and_then(|s| model.sort(s))
        {
            by_width.entry(w).or_default().push(sid);
        }
    }

    // Collect constant nodes by bit-vector width for range bounds.
    let mut consts_by_width: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for line in model.lines() {
        if matches!(line.op, Op::Constd | Op::Const | Op::Consth | Op::Ones) {
            if let Some(Sort::BitVec(w)) = line.sort.and_then(|s| model.sort(s)) {
                if w >= 4 {
                    consts_by_width.entry(w).or_default().push(line.id);
                }
            }
        }
    }

    let name_of = |sid: u32| -> String {
        partition
            .state_names
            .get(&sid)
            .cloned()
            .unwrap_or_else(|| format!("s{sid}"))
    };

    let mut candidates = Vec::new();
    for (w, sids) in &by_width {
        let cap = sids.len().min(8);
        let slice = &sids[..cap];
        // Pair equalities `a == b`.
        for i in 0..slice.len() {
            for j in (i + 1)..slice.len() {
                let (a, b) = (slice[i], slice[j]);
                candidates.push(WordInvariant::Eq {
                    a,
                    b,
                    label: format!("{} == {}", name_of(a), name_of(b)),
                });
            }
        }
        // Difference invariants `a - b == c` (e.g. `wr_ptr - rd_ptr == cnt`).
        for &a in slice {
            for &b in slice {
                if a == b {
                    continue;
                }
                for &c in slice {
                    if c == a || c == b {
                        continue;
                    }
                    candidates.push(WordInvariant::DiffEq {
                        a,
                        b,
                        c,
                        label: format!("{} - {} == {}", name_of(a), name_of(b), name_of(c)),
                    });
                }
            }
        }
        // Upper range bounds `a <= K`.
        if let Some(ks) = consts_by_width.get(w) {
            for &a in slice {
                for &k in ks.iter().take(4) {
                    let k_str = model
                        .line(k)
                        .and_then(|l| l.nums.first())
                        .cloned()
                        .unwrap_or_else(|| format!("n{k}"));
                    candidates.push(WordInvariant::UleConst {
                        a,
                        const_id: k,
                        label: format!("{} <= {k_str}", name_of(a)),
                    });
                }
            }
        }
    }

    let mut proved: Vec<WordInvariant> = Vec::new();
    let mut seen: HashSet<WordInvariant> = HashSet::new();
    // Two passes allow a newly proved invariant (e.g. `wr_ptr - rd_ptr == cnt`)
    // to assist in proving a dependent bound (`cnt <= MAX`).
    for _pass in 0..2 {
        if stop() {
            break;
        }
        let mut added = false;
        for cand in &candidates {
            if stop() {
                break;
            }
            if seen.contains(cand) {
                continue;
            }
            let Ok(probe) = build_probe_model(model, &proved, &[], |text, nid, bit1| {
                emit_word_inv_node(model, cand, text, nid, bit1)
            }) else {
                continue;
            };
            if check_inductive(&probe, make_sat, stop) {
                seen.insert(cand.clone());
                proved.push(cand.clone());
                added = true;
            }
        }
        if !added {
            break;
        }
    }

    Ok(proved)
}

/// Synthesize and inductively prove relational axioms over `(S_c, P_rel)` on
/// the concrete model, using already-proved word-level invariants `word_invs`.
pub fn synthesize_interface_axioms(
    model: &Model,
    partition: &SplitPartition,
    word_invs: &[WordInvariant],
    existing: &[ProvedAxiom],
    make_sat: &(dyn Fn() -> Box<dyn Sat> + Sync),
) -> Result<Vec<ProvedAxiom>> {
    synthesize_interface_axioms_until(model, partition, word_invs, existing, make_sat, &|| false)
}

/// [`synthesize_interface_axioms`] with cooperative cancellation via `stop`.
pub fn synthesize_interface_axioms_until(
    model: &Model,
    partition: &SplitPartition,
    word_invs: &[WordInvariant],
    existing: &[ProvedAxiom],
    make_sat: &(dyn Fn() -> Box<dyn Sat> + Sync),
    stop: &dyn Fn() -> bool,
) -> Result<Vec<ProvedAxiom>> {
    let mut known: HashSet<ProvedAxiom> = existing.iter().cloned().collect();
    let mut proved: Vec<ProvedAxiom> = existing.to_vec();
    let mut newly_proved: Vec<ProvedAxiom> = Vec::new();

    // 1-bit control states + 1-bit interface predicates.
    let ctrl_1bit: Vec<u32> = partition
        .control_sids
        .iter()
        .copied()
        .filter(|&sid| partition.state_widths.get(&sid).copied() == Some(1))
        .collect();
    let pred_ids: Vec<u32> = partition
        .interface_preds
        .iter()
        .map(|p| p.line_id)
        .collect();
    let pred_set: HashSet<u32> = pred_ids.iter().copied().collect();

    let mut all_bits: Vec<u32> = Vec::new();
    all_bits.extend_from_slice(&ctrl_1bit);
    all_bits.extend_from_slice(&pred_ids);

    // 1. Check init-const and always-const on every interface predicate.
    for &pid in &pred_ids {
        if stop() {
            return Ok(newly_proved);
        }
        for value in [true, false] {
            if stop() {
                return Ok(newly_proved);
            }
            let always = ProvedAxiom::AlwaysConst {
                node_id: pid,
                value,
                reason: "concrete-inductive".into(),
            };
            if known.contains(&always) {
                continue;
            }
            let Ok(probe) = build_probe_model(model, word_invs, &proved, |text, nid, bit1| {
                let lit = if value {
                    i64::from(pid)
                } else {
                    -i64::from(pid)
                };
                let id = *nid;
                *nid += 1;
                let _ = writeln!(text, "{id} and {bit1} {lit} {lit}");
                Ok(id)
            }) else {
                continue;
            };
            if check_comb_implied(&probe, make_sat, stop) || check_inductive(&probe, make_sat, stop)
            {
                known.insert(always.clone());
                proved.push(always.clone());
                newly_proved.push(always);
                break;
            }
            let init_ax = ProvedAxiom::InitConst {
                node_id: pid,
                value,
                reason: "concrete-init".into(),
            };
            if !known.contains(&init_ax) && check_init_holds(&probe, make_sat, stop) {
                known.insert(init_ax.clone());
                proved.push(init_ax.clone());
                newly_proved.push(init_ax);
            }
        }
    }

    // 2. Check pairwise equivalences `a <-> b` and `a <-> !b` jointly first
    // (critical for coupled state-predicate flags like `empty <-> (wr_ptr == rd_ptr)`).
    let mut equiv_pairs: HashSet<(u32, u32)> = HashSet::new();
    for i in 0..all_bits.len() {
        for j in (i + 1)..all_bits.len() {
            if stop() {
                return Ok(newly_proved);
            }
            let (a, b) = (all_bits[i], all_bits[j]);
            if !pred_set.contains(&a) && !pred_set.contains(&b) {
                continue;
            }
            for inverted in [false, true] {
                if stop() {
                    return Ok(newly_proved);
                }
                let Ok(probe) = build_probe_model(model, word_invs, &proved, |text, nid, bit1| {
                    let rhs = if inverted {
                        -i64::from(b)
                    } else {
                        i64::from(b)
                    };
                    let id = *nid;
                    *nid += 1;
                    let _ = writeln!(text, "{id} iff {bit1} {a} {rhs}");
                    Ok(id)
                }) else {
                    continue;
                };
                let is_comb = check_comb_implied(&probe, make_sat, stop);
                let is_ind = is_comb || check_inductive(&probe, make_sat, stop);
                if is_ind {
                    let reason = if is_comb {
                        "implied-by-word-inv"
                    } else {
                        "concrete-inductive-iff"
                    };
                    let ax1 = ProvedAxiom::Implies {
                        lhs_id: a,
                        lhs_val: true,
                        rhs_id: b,
                        rhs_val: !inverted,
                        reason: reason.into(),
                    };
                    let ax2 = ProvedAxiom::Implies {
                        lhs_id: a,
                        lhs_val: false,
                        rhs_id: b,
                        rhs_val: inverted,
                        reason: reason.into(),
                    };
                    for ax in [ax1, ax2] {
                        if known.insert(ax.clone()) {
                            proved.push(ax.clone());
                            newly_proved.push(ax);
                        }
                    }
                    equiv_pairs.insert((a, b));
                    break;
                }
            }
        }
    }

    // 3. Check one-sided implications `(a == va) => (b == vb)` for pairs not already equivalent.
    for i in 0..all_bits.len() {
        for j in (i + 1)..all_bits.len() {
            if stop() {
                return Ok(newly_proved);
            }
            let (a, b) = (all_bits[i], all_bits[j]);
            if (!pred_set.contains(&a) && !pred_set.contains(&b)) || equiv_pairs.contains(&(a, b)) {
                continue;
            }
            for (va, vb) in [(true, true), (true, false), (false, true), (false, false)] {
                if stop() {
                    return Ok(newly_proved);
                }
                let cand = ProvedAxiom::Implies {
                    lhs_id: a,
                    lhs_val: va,
                    rhs_id: b,
                    rhs_val: vb,
                    reason: "concrete-inductive-imp".into(),
                };
                if known.contains(&cand) {
                    continue;
                }
                let Ok(probe) = build_probe_model(model, word_invs, &proved, |text, nid, bit1| {
                    let la = if va { i64::from(a) } else { -i64::from(a) };
                    let lb = if vb { i64::from(b) } else { -i64::from(b) };
                    let id = *nid;
                    *nid += 1;
                    let _ = writeln!(text, "{id} implies {bit1} {la} {lb}");
                    Ok(id)
                }) else {
                    continue;
                };
                let is_comb = check_comb_implied(&probe, make_sat, stop);
                if is_comb || check_inductive(&probe, make_sat, stop) {
                    let ax = ProvedAxiom::Implies {
                        lhs_id: a,
                        lhs_val: va,
                        rhs_id: b,
                        rhs_val: vb,
                        reason: if is_comb {
                            "implied-by-word-inv".into()
                        } else {
                            "concrete-inductive-imp".into()
                        },
                    };
                    if known.insert(ax.clone()) {
                        proved.push(ax.clone());
                        newly_proved.push(ax);
                    }
                }
            }
        }
    }

    Ok(newly_proved)
}
