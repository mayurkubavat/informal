//! Low-level netlist value builders, clock-wave coincidence tables, and
//! 3-state cross-clock handoff primitives for [`McBuilder`].
//!
//! All synthesized state registers are namespaced under `self.prefix` and
//! asynchronously reset to zero when `disable iff` is active so aborted
//! attempts cannot leak across clock boundaries.

use super::{McBuilder, MAX_BOUNDED_DELAY};
use svlang::netlist::{
    AsyncReset, Check, CheckKind, ClockSpec, Edge, NetOp, State, StateId, ValueId, ValueKind,
    ValueNode,
};
use svlang::{CVal, ExprId, SvaClock, SvaEdge};

impl<'a> McBuilder<'a> {
    pub(super) fn next_name(&mut self, tag: &str) -> String {
        let n = self.seq_id;
        self.seq_id += 1;
        format!("{}_{tag}_{n}", self.prefix)
    }

    pub(super) fn resolve_clock(&self, c: &SvaClock) -> Result<ClockSpec, String> {
        let sig = self
            .leaves
            .get(c.signal.0 as usize)
            .copied()
            .flatten()
            .ok_or_else(|| "multi-clock signal expression was not lowered".to_string())?;
        let edge = match c.edge {
            SvaEdge::Negedge => Edge::Negedge,
            _ => Edge::Posedge,
        };
        Ok(ClockSpec { signal: sig, edge })
    }

    pub(super) fn leaf_bool(&mut self, eid: ExprId) -> Result<ValueId, String> {
        let v = self
            .leaves
            .get(eid.0 as usize)
            .copied()
            .flatten()
            .ok_or_else(|| "expression in multi-clock property was not lowered".to_string())?;
        Ok(self.as_bool(v))
    }

    fn push_val(&mut self, kind: ValueKind, width: u32, name: Option<String>) -> ValueId {
        let id = ValueId(self.nl.values.len() as u32);
        self.nl.values.push(ValueNode {
            id,
            kind,
            width,
            signed: false,
            four_state: false,
            name,
            loc: self.loc,
        });
        id
    }

    pub(super) fn konst(&mut self, width: u32, val: u64) -> ValueId {
        self.push_val(
            ValueKind::Const(CVal::new(width, false, val as i128)),
            width,
            None,
        )
    }

    pub(super) fn as_bool(&mut self, v: ValueId) -> ValueId {
        if self.nl.value(v).width == 1 {
            v
        } else {
            self.push_val(
                ValueKind::Op {
                    op: NetOp::RedOr,
                    args: vec![v],
                },
                1,
                None,
            )
        }
    }

    pub(super) fn not1(&mut self, a: ValueId) -> ValueId {
        self.push_val(
            ValueKind::Op {
                op: NetOp::LogNot,
                args: vec![a],
            },
            1,
            None,
        )
    }

    pub(super) fn and1(&mut self, a: ValueId, b: ValueId) -> ValueId {
        self.push_val(
            ValueKind::Op {
                op: NetOp::LogAnd,
                args: vec![a, b],
            },
            1,
            None,
        )
    }

    pub(super) fn or1(&mut self, a: ValueId, b: ValueId) -> ValueId {
        self.push_val(
            ValueKind::Op {
                op: NetOp::LogOr,
                args: vec![a, b],
            },
            1,
            None,
        )
    }

    fn eq(&mut self, a: ValueId, b: ValueId) -> ValueId {
        self.push_val(
            ValueKind::Op {
                op: NetOp::Eq,
                args: vec![a, b],
            },
            1,
            None,
        )
    }

    fn neq(&mut self, a: ValueId, b: ValueId) -> ValueId {
        self.push_val(
            ValueKind::Op {
                op: NetOp::Neq,
                args: vec![a, b],
            },
            1,
            None,
        )
    }

    fn ult(&mut self, a: ValueId, b: ValueId) -> ValueId {
        self.push_val(
            ValueKind::Op {
                op: NetOp::ULt,
                args: vec![a, b],
            },
            1,
            None,
        )
    }

    fn add(&mut self, a: ValueId, b: ValueId, w: u32) -> ValueId {
        self.push_val(
            ValueKind::Op {
                op: NetOp::Add,
                args: vec![a, b],
            },
            w,
            None,
        )
    }

    fn sub(&mut self, a: ValueId, b: ValueId, w: u32) -> ValueId {
        self.push_val(
            ValueKind::Op {
                op: NetOp::Sub,
                args: vec![a, b],
            },
            w,
            None,
        )
    }

    fn mux(&mut self, c: ValueId, t: ValueId, e: ValueId, w: u32) -> ValueId {
        self.push_val(
            ValueKind::Op {
                op: NetOp::Mux,
                args: vec![c, t, e],
            },
            w,
            None,
        )
    }

    fn alloc_state(
        &mut self,
        tag: &str,
        width: u32,
        clock: ClockSpec,
        init: u64,
        async_reset: Option<AsyncReset>,
    ) -> (StateId, ValueId) {
        let sid = StateId(self.nl.states.len() as u32);
        let name = self.next_name(tag);
        let out = self.push_val(ValueKind::StateOut(sid), width, Some(name.clone()));
        self.nl.states.push(State {
            id: sid,
            name,
            width,
            signed: false,
            four_state: false,
            clock: Some(clock),
            async_reset,
            latch_enable: None,
            init: Some(CVal::new(width, false, init as i128)),
            next: out,
            out,
            loc: self.loc,
        });
        (sid, out)
    }

    fn set_next(&mut self, sid: StateId, next: ValueId) {
        self.nl.states[sid.0 as usize].next = next;
    }

    fn async_rst_zero(&mut self, disable_iff: Option<ValueId>, width: u32) -> Option<AsyncReset> {
        let sig = disable_iff?;
        let z = self.konst(width, 0);
        Some(AsyncReset {
            signal: sig,
            active_high: true,
            value: z,
        })
    }

    pub(super) fn reg1(
        &mut self,
        tag: &str,
        clock: ClockSpec,
        next: ValueId,
        disable_iff: Option<ValueId>,
    ) -> ValueId {
        let arst = self.async_rst_zero(disable_iff, 1);
        let (sid, out) = self.alloc_state(tag, 1, clock, 0, arst);
        self.set_next(sid, next);
        out
    }

    fn skip_ticks_for(&self, clock: ClockSpec) -> u32 {
        if let ValueKind::Input(idx) = self.nl.value(clock.signal).kind {
            if let Some(inp) = self.nl.inputs.get(idx) {
                let posedge = clock.edge == Edge::Posedge;
                if let Some(entry) = self
                    .opts
                    .skip_by_clock
                    .iter()
                    .find(|s| s.input == inp.name && s.posedge == posedge)
                {
                    return entry.ticks;
                }
            }
        }
        self.opts.skip_cycles
    }

    pub(super) fn skip_gate(&mut self, clock: ClockSpec) -> ValueId {
        let ticks = self.skip_ticks_for(clock);
        if ticks == 0 {
            return self.konst(1, 1);
        }
        let width = (32 - ticks.leading_zeros()).max(1);
        let (sid, cur) = self.alloc_state("skip", width, clock, 0, None);
        let limit = self.konst(width, u64::from(ticks));
        let early = self.ult(cur, limit);
        let one = self.konst(width, 1);
        let inc = self.add(cur, one, width);
        let next = self.mux(early, inc, cur, width);
        self.set_next(sid, next);
        self.not1(early)
    }

    /// Returns `(half_period, phase)` of `clock` matching `sv-btor2` wave semantics.
    fn clock_wave(&self, clock: ClockSpec) -> Option<(u32, u32)> {
        let ValueKind::Input(idx) = self.nl.value(clock.signal).kind else {
            return None;
        };
        let inp = self.nl.inputs.get(idx)?;
        if let Some((_, hp, ph)) = self.clocks.iter().find(|(n, _, _)| n == &inp.name) {
            if *hp > 0 {
                return Some((*hp, *ph));
            }
        }
        // Single-clock both-edges mode (`options.both_edges = true`): default wave is (1, 0).
        if self.clocks.is_empty() {
            return Some((1, 0));
        }
        None
    }

    /// Computes exact `(simul_on_c1, simul_on_c2)` periodicity tables over one LCM cycle.
    fn coincidence_tables(
        &self,
        c1: ClockSpec,
        c2: ClockSpec,
    ) -> Result<(Vec<bool>, Vec<bool>), String> {
        let Some((h1, ph1)) = self.clock_wave(c1) else {
            return Err("overlapped multi-clock `|->` requires declared clock waves".into());
        };
        let Some((h2, ph2)) = self.clock_wave(c2) else {
            return Err("overlapped multi-clock `|->` requires declared clock waves".into());
        };
        let p1 = 2 * u64::from(h1);
        let p2 = 2 * u64::from(h2);
        let g = gcd(p1, p2);
        let cycle = p1 / g * p2;
        if cycle > 4096 {
            return Err("multi-clock LCM cycle exceeds 4096 steps".into());
        }
        let fires = |t: u64, h: u32, ph: u32, edge: Edge| -> bool {
            let half = u64::from(h);
            let period = 2 * half;
            let shift = (period - (u64::from(ph) % period)) % period;
            let at = (t + shift) % period;
            match edge {
                Edge::Posedge => at == half - 1,
                Edge::Negedge => at == period - 1,
            }
        };
        let mut s1 = Vec::new();
        let mut s2 = Vec::new();
        for t in 0..cycle {
            let f1 = fires(t, h1, ph1, c1.edge);
            let f2 = fires(t, h2, ph2, c2.edge);
            if f1 {
                s1.push(f2);
            }
            if f2 {
                s2.push(f1);
            }
        }
        Ok((s1, s2))
    }

    fn build_periodic_bool(&mut self, clock: ClockSpec, pat: &[bool], tag: &str) -> ValueId {
        if pat.iter().all(|&b| !b) {
            return self.konst(1, 0);
        }
        if pat.iter().all(|&b| b) {
            return self.konst(1, 1);
        }
        let n = pat.len() as u64;
        let width = (64 - (n - 1).leading_zeros()).max(1);
        let (sid, cnt) = self.alloc_state(tag, width, clock, 0, None);
        let last = self.konst(width, n - 1);
        let at_last = self.eq(cnt, last);
        let zero = self.konst(width, 0);
        let one = self.konst(width, 1);
        let inc = self.add(cnt, one, width);
        let next = self.mux(at_last, zero, inc, width);
        self.set_next(sid, next);

        let mut acc: Option<ValueId> = None;
        for (idx, &hit) in pat.iter().enumerate() {
            if !hit {
                continue;
            }
            let k = self.konst(width, idx as u64);
            let eq = self.eq(cnt, k);
            acc = Some(match acc {
                None => eq,
                Some(prev) => self.or1(prev, eq),
            });
        }
        acc.unwrap_or_else(|| self.konst(1, 0))
    }

    /// Exact 3-state (`{0, 1, 2}`) cross-clock handoff delivering `trig_src` on `src_clk`
    /// to the strictly next tick (`t2 > t1`) of `dst_clk`, even under simultaneous edges or
    /// multiple consecutive source triggers between destination ticks.
    pub(super) fn handoff_strict(
        &mut self,
        src_clk: ClockSpec,
        dst_clk: ClockSpec,
        trig_src: ValueId,
        disable_iff: Option<ValueId>,
    ) -> ValueId {
        if src_clk == dst_clk {
            let eff = match disable_iff {
                Some(rst) => {
                    let nr = self.not1(rst);
                    self.and1(trig_src, nr)
                }
                None => trig_src,
            };
            return self.reg1("same_d1", dst_clk, eff, disable_iff);
        }
        let arst_src = self.async_rst_zero(disable_iff, 2);
        let arst_dst = self.async_rst_zero(disable_iff, 2);
        let (src_sid, src_seen) = self.alloc_state("src", 2, src_clk, 0, arst_src);
        let (dst_sid, dst_ack) = self.alloc_state("dst", 2, dst_clk, 0, arst_dst);

        let pending = self.neq(src_seen, dst_ack);
        self.set_next(dst_sid, src_seen);

        // pick_other(s, d) in {0, 1, 2}: distinct from both s and d.
        let c0 = self.konst(2, 0);
        let c1 = self.konst(2, 1);
        let c2 = self.konst(2, 2);
        let c3 = self.konst(2, 3);
        let d_is_0 = self.eq(dst_ack, c0);
        let d_is_1 = self.eq(dst_ack, c1);
        let inc_d_12 = self.mux(d_is_1, c2, c0, 2);
        let inc_d = self.mux(d_is_0, c1, inc_d_12, 2);
        let sum_sd = self.add(src_seen, dst_ack, 2);
        let third = self.sub(c3, sum_sd, 2);
        let s_eq_d = self.eq(src_seen, dst_ack);
        let other = self.mux(s_eq_d, inc_d, third, 2);

        let eff_trig = match disable_iff {
            Some(rst) => {
                let nr = self.not1(rst);
                self.and1(trig_src, nr)
            }
            None => trig_src,
        };
        let src_next = self.mux(eff_trig, other, src_seen, 2);
        self.set_next(src_sid, src_next);

        pending
    }

    /// Exact overlapped (`|->`) cross-clock handoff delivering `trig_src` on `src_clk`
    /// to the nearest tick `t2 >= t1` of `dst_clk` (at `t1` itself when edges coincide,
    /// otherwise at the strictly next `dst_clk` tick).
    pub(super) fn handoff_aligned(
        &mut self,
        src_clk: ClockSpec,
        dst_clk: ClockSpec,
        trig_src: ValueId,
        disable_iff: Option<ValueId>,
    ) -> Result<ValueId, String> {
        let eff_trig = match disable_iff {
            Some(rst) => {
                let nr = self.not1(rst);
                self.and1(trig_src, nr)
            }
            None => trig_src,
        };
        if src_clk == dst_clk {
            return Ok(eff_trig);
        }
        let (s1, s2) = self.coincidence_tables(src_clk, dst_clk)?;
        let simul_src = self.build_periodic_bool(src_clk, &s1, "sim_src");
        let simul_dst = self.build_periodic_bool(dst_clk, &s2, "sim_dst");
        let not_sim_src = self.not1(simul_src);
        let non_sim_trig = self.and1(eff_trig, not_sim_src);
        let pending = self.handoff_strict(src_clk, dst_clk, non_sim_trig, disable_iff);
        let sim_now = self.and1(eff_trig, simul_dst);
        Ok(self.or1(pending, sim_now))
    }

    /// Delays a 1-bit pulse on `clock` by `min..=max` ticks (same clock domain).
    pub(super) fn delay_same_clock(
        &mut self,
        clock: ClockSpec,
        pulse: ValueId,
        min: u32,
        max: u32,
        disable_iff: Option<ValueId>,
    ) -> Result<ValueId, String> {
        if max < min || max > MAX_BOUNDED_DELAY {
            return Err("bounded delay out of range in multi-clock sequence".into());
        }
        let mut cur = pulse;
        let mut acc: Option<ValueId> = None;
        for step in 0..=max {
            if step > 0 {
                cur = self.reg1("dly", clock, cur, disable_iff);
            }
            if step >= min {
                acc = Some(match acc {
                    None => cur,
                    Some(prev) => self.or1(prev, cur),
                });
            }
        }
        Ok(acc.unwrap_or_else(|| self.konst(1, 0)))
    }

    pub(super) fn emit_check(
        &mut self,
        kind: CheckKind,
        label: String,
        clock: ClockSpec,
        enable: ValueId,
        expr: ValueId,
    ) -> usize {
        let idx = self.nl.checks.len();
        self.nl.checks.push(Check {
            kind,
            label: Some(label),
            immediate: false,
            enable,
            expr,
            clock: Some(clock),
            loc: self.loc,
        });
        idx
    }
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a.max(1)
}
