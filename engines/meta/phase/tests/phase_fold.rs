use informal_aig::{neg, Aig, Init, TRUE};
use informal_engine::{RunContext, Verdict};
use informal_phase::{
    detect_monotone_latches, find_completion_depth, solve_period_p, solve_phase_split,
    PhaseSplitConfig,
};
use informal_sat::{Mini, Sat};
use std::time::Duration;

/// Build a design with a 4-cycle shift-register boot sequence (`b0 -> b1 -> b2 -> init_done`)
/// where `init_done` is monotone absorbing (`0 -> 1` at cycle 4) and steady-state logic
/// toggles a one-hot pair `(s0, s1)` once `init_done == 1`.
fn build_boot_init_design() -> Aig {
    let mut g = Aig::new();
    let en = g.input();

    let b0 = g.latch(Init::Zero);
    let b1 = g.latch(Init::Zero);
    let b2 = g.latch(Init::Zero);
    let init_done = g.latch(Init::Zero);
    g.set_next(b0, TRUE);
    g.set_next(b1, b0);
    g.set_next(b2, b1);
    let done_n = g.or(init_done, b2);
    g.set_next(init_done, done_n);

    // Steady-state one-hot FSM `(s0, s1)` held at `(1, 0)` during boot, toggling after `init_done`.
    let s0 = g.latch(Init::One);
    let s1 = g.latch(Init::Zero);
    let active_en = g.and(init_done, en);
    let s0_n = g.ite(active_en, s1, s0);
    let s1_n = g.ite(active_en, s0, s1);
    g.set_next(s0, s0_n);
    g.set_next(s1, s1_n);

    g.bads = vec![g.and(s0, s1)];
    g
}

/// Build a period-3 rotating phase ring `(p0, p1, p2)` starting at `(1, 0, 0)`
/// (`p0 -> p1 -> p2 -> p0`), where bad fires if `p0 & p1` or `p1 & p2` or `p0 & p2`.
fn build_period3_ring() -> Aig {
    let mut g = Aig::new();
    let p0 = g.latch(Init::One);
    let p1 = g.latch(Init::Zero);
    let p2 = g.latch(Init::Zero);

    // Rotate every cycle: p0' = p2, p1' = p0, p2' = p1 (exact period 3!).
    g.set_next(p0, p2);
    g.set_next(p1, p0);
    g.set_next(p2, p1);

    let b01 = g.and(p0, p1);
    let b12 = g.and(p1, p2);
    let b02 = g.and(p0, p2);
    let b012 = g.or(b01, b12);
    let any_bad = g.or(b012, b02);
    g.bads = vec![any_bad];
    g
}

#[test]
fn phase_split_detects_monotone_boot_and_certifies_steady_state() {
    let g = build_boot_init_design();
    let sat = || Box::new(Mini::default()) as Box<dyn Sat>;
    let ctx = RunContext::new(Duration::from_secs(15));

    let monos = detect_monotone_latches(&g, &sat);
    assert!(
        monos.iter().any(|m| m.latch_idx == 3),
        "init_done (latch 3) must be detected as monotone absorbing: {monos:?}"
    );
    assert_eq!(find_completion_depth(&g, 3, 10, &sat), Some(4));

    let out = solve_phase_split(&g, &PhaseSplitConfig::default(), sat, &ctx);
    assert_eq!(out.verdict, Verdict::Safe);
    assert!(out.stats.phase0_depth.is_some());
    assert!(out.stats.steady_invariant_clauses >= 1);
}

#[test]
fn period3_folding_proves_and_verifies_unfolded_3step_invariant() {
    let g = build_period3_ring();
    let sat = || Box::new(Mini::default()) as Box<dyn Sat>;
    let ctx = RunContext::new(Duration::from_secs(15));

    let out = solve_period_p(&g, 3, sat, &ctx);
    assert_eq!(out.verdict, Verdict::Safe);
    assert_eq!(out.period, 3);
    assert!(out.invariant_clauses >= 1);
}

#[test]
fn period3_folding_catches_substep_bug_and_replays_exact_depth() {
    let mut g = build_period3_ring();
    // Make substep 2 (p2 == 1) bad -> reachable at unfolded depth 2!
    let p2 = g.latches[2].lit;
    let p0 = g.latches[0].lit;
    g.bads = vec![g.and(p2, neg(p0))];

    let sat = || Box::new(Mini::default()) as Box<dyn Sat>;
    let ctx = RunContext::new(Duration::from_secs(15));
    let out = solve_period_p(&g, 3, sat, &ctx);
    assert_eq!(out.verdict, Verdict::Unsafe { depth: Some(2) });
}

#[test]
fn period_fold_does_not_mask_dead_end_bug_with_future_constraints() {
    // Substep 0: `bad` is immediately reachable when `in0 == 1`, and constraint C(0) holds.
    // Substep 1: latch `dead` becomes 1 when `in0 == 1`, violating constraint `!dead` at t=1!
    // Future constraint C(1) must NOT mask the real bug at substep 0.
    let mut g = Aig::new();
    let trigger = g.input();
    let dead = g.latch(Init::Zero);
    g.set_next(dead, trigger);
    g.constraints.push(neg(dead));
    g.bads.push(trigger);

    let sat = || Box::new(Mini::default()) as Box<dyn Sat>;
    let ctx = RunContext::new(Duration::from_secs(15));

    // Both `verify_p_step_invariant` (with empty invariant) and `solve_period_p` must catch it.
    assert!(
        informal_phase::verify_p_step_invariant(&g, 2, &[], &sat).is_err(),
        "verify_p_step_invariant must not assert future constraints when checking substep 0"
    );
    let out = solve_period_p(&g, 2, sat, &ctx);
    assert_eq!(out.verdict, Verdict::Unsafe { depth: Some(0) });
}

#[test]
fn fold_p_steps_remaps_init_expr_literals() {
    // Latch `x` has `Init::Free`, latch `y` has `Init::Expr(x)` (so `y == x` at t=0),
    // and an input precedes latches so literal IDs in `folded` differ from `g`.
    let mut g = Aig::new();
    let _in0 = g.input();
    let x = g.latch(Init::Free);
    let y = g.latch(Init::Expr(x));
    g.set_next(x, x);
    g.set_next(y, y);
    let diff = g.xor(x, y);
    g.bads.push(diff);

    let folded = informal_phase::fold_p_steps(&g, 2);
    // In `folded`, `y`'s Init::Expr must refer to `folded`'s `x` latch, not `g`'s old literal!
    assert_eq!(folded.latches[1].init, Init::Expr(folded.latches[0].lit));

    let sat = || Box::new(Mini::default()) as Box<dyn Sat>;
    assert!(
        informal_bmc::certify::find_unsafe(&folded, 1, &sat, &|| false).is_err(),
        "remapped Init::Expr(x) must preserve x == y invariant in folded AIG"
    );
}

#[test]
fn phase_split_bails_unknown_if_phase0_sat_returns_unknown() {
    struct AlwaysUnknownSat;
    impl Sat for AlwaysUnknownSat {
        fn add_clause(&mut self, _: &[i32]) {}
        fn solve(&mut self, _: &[i32]) -> informal_sat::Answer {
            informal_sat::Answer::Unknown
        }
        fn value(&self, _: i32) -> bool {
            false
        }
        fn set_terminate(&mut self, _: Box<dyn Fn() -> bool + Send + 'static>) {}
        fn name(&self) -> &'static str {
            "always-unknown"
        }
    }
    let g = build_boot_init_design();
    let ctx = RunContext::new(Duration::from_secs(1));
    ctx.cancel.cancel();
    let out = solve_phase_split(
        &g,
        &PhaseSplitConfig::default(),
        || Box::new(AlwaysUnknownSat),
        &ctx,
    );
    assert!(matches!(out.verdict, Verdict::Unknown { .. }));
}

#[test]
fn phase_engine_certifies_false_and_wires_sat_termination() {
    use informal_engine::Engine;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    // PhaseEngine does not emit an informal_engine::Certificate over the original model.
    assert!(!informal_phase::PhaseEngine.capabilities().certifies);

    // Verify `solve_phase_split` wires `ctx` termination callback into SAT solvers.
    static SAW_TERM: AtomicBool = AtomicBool::new(false);
    struct RecordingSat {
        inner: informal_sat::Mini,
        saw: Arc<AtomicBool>,
    }
    impl Sat for RecordingSat {
        fn add_clause(&mut self, lits: &[i32]) {
            self.inner.add_clause(lits);
        }
        fn solve(&mut self, assumptions: &[i32]) -> informal_sat::Answer {
            self.inner.solve(assumptions)
        }
        fn value(&self, lit: i32) -> bool {
            self.inner.value(lit)
        }
        fn set_terminate(&mut self, f: Box<dyn Fn() -> bool + Send + 'static>) {
            self.saw.store(true, Ordering::SeqCst);
            SAW_TERM.store(true, Ordering::SeqCst);
            self.inner.set_terminate(f);
        }
        fn name(&self) -> &'static str {
            "recording-mini"
        }
    }
    SAW_TERM.store(false, Ordering::SeqCst);
    let g = build_boot_init_design();
    let ctx = RunContext::new(Duration::from_secs(5));
    let out = solve_phase_split(
        &g,
        &PhaseSplitConfig::default(),
        || {
            Box::new(RecordingSat {
                inner: informal_sat::Mini::default(),
                saw: Arc::new(AtomicBool::new(false)),
            })
        },
        &ctx,
    );
    assert!(
        SAW_TERM.load(Ordering::SeqCst),
        "PhaseFold must wire ctx termination callback into SAT solvers"
    );
    assert_eq!(out.verdict, Verdict::Safe);
}
