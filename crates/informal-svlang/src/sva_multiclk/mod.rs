//! Sound lowering of IEEE 1800-2023 §16.13 multi-clock SVA sequences and properties
//! onto `svlang`'s multi-clock `Netlist` / Btor2 timebase.
//!
//! Supported forms:
//! - Multi-clock overlapped implication:    `@(c1) s1 |-> @(c2) p2`
//! - Multi-clock non-overlapped implication: `@(c1) s1 |=> @(c2) p2`
//! - Multi-clock sequence concatenation:    `@(c1) s1 ##1 @(c2) s2` (and `##N` / `##[1:N]`)
//! - Multi-clock antecedents and consequents with bounded delays (`##N`, `##[M:N]`),
//!   fusion (`##0`), disjunction (`or`), consecutive repetition (`[*M:N]`), boolean
//!   negation/conjunction, `disable iff`, procedural enables, `skip_cycles` / `clock_skips`,
//!   and `precondition` / `witness` covers across `assert`, `assume`, `restrict`, and `cover`.
//!
//! Cross-clock handoff uses a 3-state (`{0, 1, 2}` in 2 bits) `(src_seen, dst_ack)` protocol:
//! - `src_seen` is clocked on `src_clk`, `dst_ack` is clocked on `dst_clk`, both init `0`
//!   with `async_reset` driven by `disable iff` when present.
//! - `pending = (src_seen != dst_ack)`.
//! - On `dst_clk`: `dst_ack <= src_seen`.
//! - On `src_clk`: when triggered, `src_seen <= pick_other(src_seen, dst_ack)` where
//!   `pick_other(s, d)` chooses an element of `{0, 1, 2}` distinct from BOTH `s` and `d`.
//!
//! This guarantees exact strict-next-tick (`t2 > t1`) delivery for arbitrary clock ratios,
//! phases, bursty back-to-back source triggers, and simultaneous edges without pulse loss.
//! For overlapped `|->`, exact wave coincidence (`simul_on_src`, `simul_on_dst`) routes
//! coinciding ticks directly to tick 0 on `dst_clk` and non-coinciding ticks through the
//! 3-state handoff, yielding a single check on `dst_clk`.

mod builder;
mod lower;

use svlang::netlist::{CheckKind, Netlist, PropertyOptions, PropertyOutcome, ValueId};
use svlang::{BoundProperty, CycleBound, Loc, PropExpr, PropKind, SeqExpr, SvaClock};

pub(super) const MAX_BOUNDED_DELAY: u32 = 64;

/// Inputs required to compile a single multi-clock property into a [`Netlist`].
pub(crate) struct MulticlockJob<'a> {
    /// Bound SVA property AST to lower.
    pub prop: &'a BoundProperty,
    /// Hierarchical check label for the emitted check(s).
    pub name: &'a str,
    /// Optional procedural enable gating property activation.
    pub proc_en: Option<ValueId>,
    /// Lowered leaf boolean/clock expressions indexed by `ExprId`.
    pub leaves: &'a [Option<ValueId>],
    /// Declared clock wave specifications `(input, half_period, phase)`.
    pub clocks: &'a [(String, u32, u32)],
    /// Shared property compilation options (skip cycles, vacuity/witness covers).
    pub opts: &'a PropertyOptions,
    /// Unique numeric identifier used to namespace synthesized state registers.
    pub uid: usize,
}

/// Compiles any RTL properties in `nl` that `nl.compile_properties` left unsupported
/// because they contain inner multi-clock `SeqExpr::Clocked` or `PropExpr::Clocked` nodes.
pub(crate) fn compile_multiclock_properties(
    nl: &mut Netlist,
    clocks: &[(String, u32, u32)],
    opts: &PropertyOptions,
    outcomes: &mut [PropertyOutcome],
) {
    let mut mutated = false;
    let count = nl.properties.len().min(outcomes.len());
    for i in 0..count {
        let needs_mc = matches!(
            &outcomes[i],
            PropertyOutcome::Unsupported(why) if why.contains("its own clock")
        );
        if !needs_mc {
            continue;
        }
        let prop = nl.properties[i].clone();
        let name = nl
            .property_names
            .get(i)
            .cloned()
            .unwrap_or_else(|| format!("{}._mc_prop_{i}", nl.top));
        let proc_en = nl.property_enables.get(i).copied().flatten();
        let leaves = nl.prop_expr_values.clone();
        let job = MulticlockJob {
            prop: &prop,
            name: &name,
            proc_en,
            leaves: &leaves,
            clocks,
            opts,
            uid: i,
        };
        match compile_one(nl, &job) {
            Ok(first_check) => {
                if nl.property_checks.len() < nl.properties.len() {
                    nl.property_checks.resize(nl.properties.len(), None);
                }
                nl.property_checks[i] = Some(first_check);
                outcomes[i] = PropertyOutcome::Compiled { check: first_check };
                mutated = true;
            }
            Err(_) => {
                // Keep original Unsupported outcome if this multi-clock shape is outside our subset.
            }
        }
    }
    if mutated {
        nl.toposort();
    }
}

/// Compiles a single external (command-added) multi-clock property into `nl`.
pub(crate) fn compile_external_multiclock(
    nl: &mut Netlist,
    job: &MulticlockJob<'_>,
) -> Result<usize, String> {
    let first_check = compile_one(nl, job)?;
    nl.toposort();
    Ok(first_check)
}

fn compile_one(nl: &mut Netlist, job: &MulticlockJob<'_>) -> Result<usize, String> {
    let prefix = format!("{}._sva_mc_{}", nl.top, job.uid);
    let mut b = McBuilder {
        nl,
        leaves: job.leaves,
        clocks: job.clocks,
        opts: job.opts,
        loc: job.prop.loc,
        prefix,
        seq_id: 0,
    };

    let disable_iff = match job.prop.disable_iff {
        Some(eid) => Some(b.leaf_bool(eid)?),
        None => None,
    };

    let mut cur_clk = match &job.prop.clock {
        Some(c) => Some(b.resolve_clock(c)?),
        None => None,
    };

    // Unwrap leading PropExpr::Clocked and top-level unbounded `always`.
    let mut expr = &job.prop.expr;
    loop {
        match expr {
            PropExpr::Clocked { clock, prop: inner } => {
                cur_clk = Some(b.resolve_clock(clock)?);
                expr = inner;
            }
            PropExpr::Always {
                range, prop: inner, ..
            } if range.min == 0 && range.max == CycleBound::Unbounded => {
                expr = inner;
            }
            _ => break,
        }
    }

    // If still unclocked and it is a Seq wrapping SeqExpr::Clocked, lift its leading clock.
    let leading_seq_clk = match expr {
        PropExpr::Seq(s) | PropExpr::Weak(s) | PropExpr::Strong(s) => leading_clock_of_seq(s),
        PropExpr::OverlappedImplication { lhs, .. }
        | PropExpr::NonOverlappedImplication { lhs, .. } => leading_clock_of_seq(lhs),
        _ => None,
    };
    if cur_clk.is_none() {
        if let Some(c) = leading_seq_clk {
            cur_clk = Some(b.resolve_clock(c)?);
        }
    }
    let top_clk = cur_clk.ok_or_else(|| "multi-clock property has no leading clock".to_string())?;

    let kind = match job.prop.kind {
        PropKind::Assert => CheckKind::Assert,
        PropKind::Assume | PropKind::Restrict => CheckKind::Assume,
        PropKind::Cover => CheckKind::Cover,
    };

    let skip_ok = b.skip_gate(top_clk);
    let mut init_en = skip_ok;
    if let Some(pe) = job.proc_en {
        let pe1 = b.as_bool(pe);
        init_en = b.and1(init_en, pe1);
    }
    if let Some(rst) = disable_iff {
        let nrst = b.not1(rst);
        init_en = b.and1(init_en, nrst);
    }

    let ctx = lower::PropContext {
        kind,
        name: job.name,
        top_clk,
        init_en,
        disable_iff,
    };

    match expr {
        PropExpr::OverlappedImplication { lhs, rhs } => b.compile_implication(&ctx, lhs, rhs, true),
        PropExpr::NonOverlappedImplication { lhs, rhs } => {
            b.compile_implication(&ctx, lhs, rhs, false)
        }
        PropExpr::Seq(s) | PropExpr::Weak(s) | PropExpr::Strong(s) => b.compile_bare_seq(&ctx, s),
        _ => Err("unsupported multi-clock property operator".into()),
    }
}

fn leading_clock_of_seq(seq: &SeqExpr) -> Option<&SvaClock> {
    match seq {
        SeqExpr::Clocked { clock, .. } => Some(clock),
        SeqExpr::Delay { lhs: Some(l), .. } | SeqExpr::Fusion(l, _) => leading_clock_of_seq(l),
        _ => None,
    }
}

pub(super) struct McBuilder<'a> {
    pub(super) nl: &'a mut Netlist,
    pub(super) leaves: &'a [Option<ValueId>],
    pub(super) clocks: &'a [(String, u32, u32)],
    pub(super) opts: &'a PropertyOptions,
    pub(super) loc: Loc,
    pub(super) prefix: String,
    pub(super) seq_id: usize,
}
