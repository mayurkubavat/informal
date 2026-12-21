//! Forward sequence lowering and implication/consequent check synthesis for
//! multi-clock SVA properties in [`McBuilder`].
//!
//! Antecedent sequences and cover properties are lowered forward into a match
//! pulse on their ending clock domain; assert/assume consequents are lowered
//! into 1-bit violation signals on the consequent's clock domain so overlapping
//! attempts are checked without false positives or vacuity leaks.

use super::{McBuilder, MAX_BOUNDED_DELAY};
use svlang::netlist::{CheckKind, ClockSpec, ValueId};
use svlang::{CycleBound, PropExpr, RepeatKind, SeqExpr};

/// Resolved top-level context for lowering a single multi-clock property.
pub(super) struct PropContext<'a> {
    pub(super) kind: CheckKind,
    pub(super) name: &'a str,
    pub(super) top_clk: ClockSpec,
    pub(super) init_en: ValueId,
    pub(super) disable_iff: Option<ValueId>,
}

impl<'a> McBuilder<'a> {
    /// Lowers a bounded (single- or multi-clock) sequence in forward direction, returning
    /// `(end_clock, match_signal)` where `match_signal` is 1 on `end_clock` whenever a
    /// match ends on that tick.
    pub(super) fn lower_seq_forward(
        &mut self,
        seq: &SeqExpr,
        cur_clk: ClockSpec,
        en_in: ValueId,
        disable_iff: Option<ValueId>,
        is_start: bool,
    ) -> Result<(ClockSpec, ValueId), String> {
        match seq {
            SeqExpr::Bool(eid) => {
                let b = self.leaf_bool(*eid)?;
                let mut m = self.and1(en_in, b);
                if let Some(rst) = disable_iff {
                    let nr = self.not1(rst);
                    m = self.and1(m, nr);
                }
                Ok((cur_clk, m))
            }
            SeqExpr::Clocked { clock, seq: inner } => {
                let new_clk = self.resolve_clock(clock)?;
                if new_clk == cur_clk {
                    self.lower_seq_forward(inner, cur_clk, en_in, disable_iff, is_start)
                } else if is_start {
                    let sk = self.skip_gate(new_clk);
                    let next_en = match disable_iff {
                        Some(rst) => {
                            let nr = self.not1(rst);
                            self.and1(sk, nr)
                        }
                        None => sk,
                    };
                    self.lower_seq_forward(inner, new_clk, next_en, disable_iff, true)
                } else {
                    let aligned = self.handoff_aligned(cur_clk, new_clk, en_in, disable_iff)?;
                    self.lower_seq_forward(inner, new_clk, aligned, disable_iff, false)
                }
            }
            SeqExpr::Fusion(a, b) => {
                let (ca, ma) = self.lower_seq_forward(a, cur_clk, en_in, disable_iff, is_start)?;
                self.lower_seq_forward(b, ca, ma, disable_iff, false)
            }
            SeqExpr::Delay { range, lhs, rhs } => {
                let CycleBound::Const(max_d) = range.max else {
                    return Err("unbounded delay inside multi-clock sequence".into());
                };
                if max_d < range.min || max_d > MAX_BOUNDED_DELAY {
                    return Err("delay out of bounds in multi-clock sequence".into());
                }
                let (c1, m1) = match lhs {
                    Some(l) => self.lower_seq_forward(l, cur_clk, en_in, disable_iff, is_start)?,
                    None => (cur_clk, en_in),
                };
                if let SeqExpr::Clocked {
                    clock,
                    seq: inner_rhs,
                } = rhs.as_ref()
                {
                    let c2 = self.resolve_clock(clock)?;
                    if c2 != c1 {
                        if range.min == 0 {
                            return Err(
                                "multi-clock concatenation requires delay >= 1 (IEEE 1800-2023 §16.13.1)"
                                    .into(),
                            );
                        }
                        let crossed = self.handoff_strict(c1, c2, m1, disable_iff);
                        let delayed = self.delay_same_clock(
                            c2,
                            crossed,
                            range.min - 1,
                            max_d - 1,
                            disable_iff,
                        )?;
                        return self.lower_seq_forward(inner_rhs, c2, delayed, disable_iff, false);
                    }
                    let delayed = self.delay_same_clock(c1, m1, range.min, max_d, disable_iff)?;
                    return self.lower_seq_forward(inner_rhs, c1, delayed, disable_iff, false);
                }
                let delayed = self.delay_same_clock(c1, m1, range.min, max_d, disable_iff)?;
                self.lower_seq_forward(rhs, c1, delayed, disable_iff, false)
            }
            SeqExpr::Or(a, b) => {
                let (ca, ma) = self.lower_seq_forward(a, cur_clk, en_in, disable_iff, is_start)?;
                let (cb, mb) = self.lower_seq_forward(b, cur_clk, en_in, disable_iff, is_start)?;
                if ca != cb {
                    return Err("multi-clock `or` branches ending on different clocks".into());
                }
                let both = self.or1(ma, mb);
                Ok((ca, both))
            }
            SeqExpr::Repeat {
                kind: RepeatKind::Consecutive,
                range,
                seq: inner,
            } => {
                let CycleBound::Const(max_r) = range.max else {
                    return Err("unbounded repetition inside multi-clock sequence".into());
                };
                if range.min == 0 || max_r < range.min || max_r > 16 {
                    return Err("repetition range unsupported in multi-clock sequence".into());
                }
                let mut cur_c = cur_clk;
                let mut cur_m = en_in;
                let mut out_c: Option<ClockSpec> = None;
                let mut acc: Option<ValueId> = None;
                for rep in 1..=max_r {
                    let step_in = if rep == 1 {
                        cur_m
                    } else {
                        self.reg1("rep_d1", cur_c, cur_m, disable_iff)
                    };
                    let (nc, nm) = self.lower_seq_forward(
                        inner,
                        cur_c,
                        step_in,
                        disable_iff,
                        rep == 1 && is_start,
                    )?;
                    cur_c = nc;
                    cur_m = nm;
                    if rep >= range.min {
                        if let Some(prev_c) = out_c {
                            if prev_c != cur_c {
                                return Err("repetition branches end on different clocks".into());
                            }
                        }
                        out_c = Some(cur_c);
                        acc = Some(match acc {
                            None => cur_m,
                            Some(prev) => self.or1(prev, cur_m),
                        });
                    }
                }
                Ok((
                    out_c.unwrap_or(cur_clk),
                    acc.unwrap_or_else(|| self.konst(1, 0)),
                ))
            }
            SeqExpr::FirstMatch(inner) => {
                self.lower_seq_forward(inner, cur_clk, en_in, disable_iff, is_start)
            }
            _ => Err("unsupported sequence operator inside multi-clock property".into()),
        }
    }

    pub(super) fn compile_implication(
        &mut self,
        ctx: &PropContext<'_>,
        lhs: &SeqExpr,
        rhs: &PropExpr,
        overlapped: bool,
    ) -> Result<usize, String> {
        let (ant_clk, ant_match) =
            self.lower_seq_forward(lhs, ctx.top_clk, ctx.init_en, ctx.disable_iff, true)?;

        // Unwrap target clock on consequent.
        let (cons_clk, inner_rhs) = match rhs {
            PropExpr::Clocked { clock, prop } => (self.resolve_clock(clock)?, prop.as_ref()),
            PropExpr::Seq(SeqExpr::Clocked { clock, .. })
            | PropExpr::Weak(SeqExpr::Clocked { clock, .. })
            | PropExpr::Strong(SeqExpr::Clocked { clock, .. }) => (self.resolve_clock(clock)?, rhs),
            _ => (ant_clk, rhs),
        };
        let unwrapped_seq_rhs: Option<&SeqExpr> = match inner_rhs {
            PropExpr::Seq(SeqExpr::Clocked { seq, .. })
            | PropExpr::Weak(SeqExpr::Clocked { seq, .. })
            | PropExpr::Strong(SeqExpr::Clocked { seq, .. }) => Some(seq.as_ref()),
            _ => None,
        };

        let cons_en = if overlapped {
            self.handoff_aligned(ant_clk, cons_clk, ant_match, ctx.disable_iff)?
        } else {
            self.handoff_strict(ant_clk, cons_clk, ant_match, ctx.disable_iff)
        };

        let not_rst = match ctx.disable_iff {
            Some(rst) => self.not1(rst),
            None => self.konst(1, 1),
        };

        if ctx.kind == CheckKind::Cover {
            let (end_clk, hit) = if let Some(s) = unwrapped_seq_rhs {
                self.lower_seq_forward(s, cons_clk, cons_en, ctx.disable_iff, false)?
            } else {
                match inner_rhs {
                    PropExpr::Seq(s) | PropExpr::Weak(s) | PropExpr::Strong(s) => {
                        self.lower_seq_forward(s, cons_clk, cons_en, ctx.disable_iff, false)?
                    }
                    _ => return Err("unsupported consequent in multi-clock cover".into()),
                }
            };
            return Ok(self.emit_check(
                CheckKind::Cover,
                ctx.name.to_string(),
                end_clk,
                not_rst,
                hit,
            ));
        }

        // Assert / Assume: build violation condition on `cons_clk` (or nested clocks).
        let fail = if let Some(s) = unwrapped_seq_rhs {
            self.lower_consequent_seq_fail(s, cons_clk, cons_en, ctx.disable_iff)?
        } else {
            self.lower_consequent_prop_fail(inner_rhs, cons_clk, cons_en, ctx.disable_iff)?
        };
        let ok = self.not1(fail);
        let check_idx = self.emit_check(ctx.kind, ctx.name.to_string(), cons_clk, not_rst, ok);

        if ctx.kind == CheckKind::Assert && self.opts.precondition_covers {
            self.emit_check(
                CheckKind::Cover,
                format!("{}:precondition", ctx.name),
                ant_clk,
                not_rst,
                ant_match,
            );
        }
        if ctx.kind == CheckKind::Assert && self.opts.witness_covers {
            let wit_seq = unwrapped_seq_rhs.or(match inner_rhs {
                PropExpr::Seq(s) | PropExpr::Weak(s) | PropExpr::Strong(s) => Some(s),
                _ => None,
            });
            if let Some(ws) = wit_seq {
                if let Ok((wclk, whit)) =
                    self.lower_seq_forward(ws, cons_clk, cons_en, ctx.disable_iff, false)
                {
                    self.emit_check(
                        CheckKind::Cover,
                        format!("{}:witness", ctx.name),
                        wclk,
                        not_rst,
                        whit,
                    );
                }
            }
        }
        Ok(check_idx)
    }

    /// Returns a 1-bit violation signal on `clk` (true iff an active attempt fails).
    fn lower_consequent_prop_fail(
        &mut self,
        prop: &PropExpr,
        clk: ClockSpec,
        en: ValueId,
        disable_iff: Option<ValueId>,
    ) -> Result<ValueId, String> {
        match prop {
            PropExpr::Seq(s) | PropExpr::Weak(s) | PropExpr::Strong(s) => {
                self.lower_consequent_seq_fail(s, clk, en, disable_iff)
            }
            PropExpr::Not(inner) => match inner.as_ref() {
                PropExpr::Seq(SeqExpr::Bool(eid))
                | PropExpr::Weak(SeqExpr::Bool(eid))
                | PropExpr::Strong(SeqExpr::Bool(eid)) => {
                    let b = self.leaf_bool(*eid)?;
                    Ok(self.and1(en, b))
                }
                _ => Err("complex `not` consequent inside multi-clock property".into()),
            },
            PropExpr::And(a, b) => {
                let fa = self.lower_consequent_prop_fail(a, clk, en, disable_iff)?;
                let fb = self.lower_consequent_prop_fail(b, clk, en, disable_iff)?;
                Ok(self.or1(fa, fb))
            }
            PropExpr::Or(a, b) => {
                let fa = self.lower_consequent_prop_fail(a, clk, en, disable_iff)?;
                let fb = self.lower_consequent_prop_fail(b, clk, en, disable_iff)?;
                Ok(self.and1(fa, fb))
            }
            PropExpr::Nexttime {
                cycles,
                prop: inner,
                ..
            } => {
                let d = self.delay_same_clock(clk, en, *cycles, *cycles, disable_iff)?;
                self.lower_consequent_prop_fail(inner, clk, d, disable_iff)
            }
            PropExpr::Clocked { clock, prop: inner } => {
                let nc = self.resolve_clock(clock)?;
                if nc != clk {
                    return Err("nested clock switch inside multi-clock consequent".into());
                }
                self.lower_consequent_prop_fail(inner, clk, en, disable_iff)
            }
            _ => Err("unsupported consequent operator in multi-clock property".into()),
        }
    }

    /// Returns a 1-bit violation signal on `clk` for a bounded consequent sequence.
    fn lower_consequent_seq_fail(
        &mut self,
        seq: &SeqExpr,
        clk: ClockSpec,
        en: ValueId,
        disable_iff: Option<ValueId>,
    ) -> Result<ValueId, String> {
        match seq {
            SeqExpr::Bool(eid) => {
                let b = self.leaf_bool(*eid)?;
                let nb = self.not1(b);
                Ok(self.and1(en, nb))
            }
            SeqExpr::Clocked { clock, seq: inner } => {
                let nc = self.resolve_clock(clock)?;
                if nc != clk {
                    return Err("nested clock switch inside multi-clock consequent sequence".into());
                }
                self.lower_consequent_seq_fail(inner, clk, en, disable_iff)
            }
            SeqExpr::Fusion(a, b) => {
                let fa = self.lower_consequent_seq_fail(a, clk, en, disable_iff)?;
                let fb = self.lower_consequent_seq_fail(b, clk, en, disable_iff)?;
                Ok(self.or1(fa, fb))
            }
            SeqExpr::Delay { range, lhs, rhs } => {
                let CycleBound::Const(max_d) = range.max else {
                    return Err("unbounded delay in multi-clock consequent".into());
                };
                if max_d < range.min || max_d > MAX_BOUNDED_DELAY {
                    return Err("delay out of range in multi-clock consequent".into());
                }
                let lhs_fail = match lhs {
                    Some(l) => Some(self.lower_consequent_seq_fail(l, clk, en, disable_iff)?),
                    None => None,
                };
                let rhs_fail = if range.min == max_d {
                    let d = self.delay_same_clock(clk, en, range.min, range.min, disable_iff)?;
                    self.lower_consequent_seq_fail(rhs, clk, d, disable_iff)?
                } else if let SeqExpr::Bool(eid) = rhs.as_ref() {
                    // Exact overlapping-attempt bounded window `##[min:max] b`:
                    let b = self.leaf_bool(*eid)?;
                    let nb = self.not1(b);
                    let mut cur = en;
                    for step in 0..max_d {
                        let still = if step >= range.min {
                            self.and1(cur, nb)
                        } else {
                            cur
                        };
                        cur = self.reg1("win", clk, still, disable_iff);
                    }
                    self.and1(cur, nb)
                } else {
                    return Err("range delay over compound consequent sequence".into());
                };
                Ok(match lhs_fail {
                    Some(lf) => self.or1(lf, rhs_fail),
                    None => rhs_fail,
                })
            }
            _ => Err("unsupported consequent sequence operator in multi-clock property".into()),
        }
    }

    pub(super) fn compile_bare_seq(
        &mut self,
        ctx: &PropContext<'_>,
        seq: &SeqExpr,
    ) -> Result<usize, String> {
        let not_rst = match ctx.disable_iff {
            Some(rst) => self.not1(rst),
            None => self.konst(1, 1),
        };
        if ctx.kind == CheckKind::Cover {
            let (end_clk, hit) =
                self.lower_seq_forward(seq, ctx.top_clk, ctx.init_en, ctx.disable_iff, true)?;
            return Ok(self.emit_check(
                CheckKind::Cover,
                ctx.name.to_string(),
                end_clk,
                not_rst,
                hit,
            ));
        }

        // Bare multi-clock sequence assertion/assumption: e.g. `@(clk_a) s1 ##1 @(clk_b) s2`.
        let inner = match seq {
            SeqExpr::Clocked { seq: s, .. } => s.as_ref(),
            other => other,
        };
        let SeqExpr::Delay {
            range,
            lhs: Some(lhs),
            rhs,
        } = inner
        else {
            return Err("unsupported bare multi-clock sequence assertion".into());
        };
        let CycleBound::Const(max_d) = range.max else {
            return Err("unbounded delay in bare multi-clock sequence assertion".into());
        };
        if range.min == 0 || max_d != range.min {
            return Err("bare multi-clock sequence assertion requires fixed delay >= 1".into());
        }
        let SeqExpr::Clocked {
            clock: rhs_clk_sva,
            seq: rhs_seq,
        } = rhs.as_ref()
        else {
            return Err("expected clocked RHS in bare multi-clock sequence assertion".into());
        };
        let rhs_clk = self.resolve_clock(rhs_clk_sva)?;

        // Check LHS on top_clk.
        let lhs_fail =
            self.lower_consequent_seq_fail(lhs, ctx.top_clk, ctx.init_en, ctx.disable_iff)?;
        let lhs_ok = self.not1(lhs_fail);
        let first_idx =
            self.emit_check(ctx.kind, ctx.name.to_string(), ctx.top_clk, not_rst, lhs_ok);

        // Cross to rhs_clk (`##1` handoff + any remaining fixed delay `range.min - 1`) and check RHS.
        let (lhs_clk, lhs_done) =
            self.lower_seq_forward(lhs, ctx.top_clk, ctx.init_en, ctx.disable_iff, true)?;
        let crossed = self.handoff_strict(lhs_clk, rhs_clk, lhs_done, ctx.disable_iff);
        let rhs_en = self.delay_same_clock(
            rhs_clk,
            crossed,
            range.min - 1,
            range.min - 1,
            ctx.disable_iff,
        )?;
        let rhs_fail = self.lower_consequent_seq_fail(rhs_seq, rhs_clk, rhs_en, ctx.disable_iff)?;
        let rhs_ok = self.not1(rhs_fail);
        self.emit_check(ctx.kind, ctx.name.to_string(), rhs_clk, not_rst, rhs_ok);
        Ok(first_idx)
    }
}
