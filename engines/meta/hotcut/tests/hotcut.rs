use informal_aig::{var, Aig, Init};
use informal_engine::{RunContext, Verdict};
use informal_hotcut::{cluster_diverse_cex, prove_with_hotcut, rank_hot_cut};
use std::time::Duration;

/// Build a 2-client one-hot arbiter with extra noise latches:
/// - `g0`, `g1` start at 0; `g0' = req0 && !g1`, `g1' = req1 && !req0 && !g0`.
/// - `noise0..noise3` toggle freely from inputs.
/// - `bad = g0 && g1` (never reachable; mutex `!(g0 && g1)` is inductive).
fn arbiter_aig() -> (Aig, Vec<Vec<u32>>) {
    let mut g = Aig::new();
    let req0 = g.input();
    let req1 = g.input();
    let n_in = g.input();
    g.names.insert(var(req0), "req0".into());
    g.names.insert(var(req1), "req1".into());
    g.names.insert(var(n_in), "noise_in".into());

    let g0 = g.latch(Init::Zero);
    let g1 = g.latch(Init::Zero);
    let noise0 = g.latch(Init::Zero);
    let noise1 = g.latch(Init::Zero);
    g.names.insert(var(g0), "arb.grant_0".into());
    g.names.insert(var(g1), "arb.grant_1".into());
    g.names.insert(var(noise0), "dbg.noise_0".into());
    g.names.insert(var(noise1), "dbg.noise_1".into());

    let g0_next = g.and(req0, g1 ^ 1);
    let not_req0 = req0 ^ 1;
    let r1_only = g.and(req1, not_req0);
    let g1_next = g.and(r1_only, g0 ^ 1);

    g.set_next(g0, g0_next);
    g.set_next(g1, g1_next);
    g.set_next(noise0, n_in);
    g.set_next(noise1, noise0);

    let bad = g.and(g0, g1);
    g.bads.push(bad);

    // Simulated recurring CTI cubes heavily featuring `g0` and `g1`.
    let cti_cubes = vec![
        vec![g0, g1],
        vec![g0, g1, noise0],
        vec![g0, g1 ^ 1],
        vec![g0 ^ 1, g1],
    ];
    (g, cti_cubes)
}

/// Under-constrained handshake block with noise inputs:
/// - Inputs: `valid`, `ready`, `noise_a`, `noise_b`
/// - State: `err` (init 0), sets to 1 when `valid && !ready` (protocol violation
///   when environment drops ready while valid is high without a stability assume).
/// - `bad = err` (reachable at depth 1 across many distinct noise assignments).
fn underconstrained_handshake_aig() -> Aig {
    let mut g = Aig::new();
    let valid = g.input();
    let ready = g.input();
    let noise_a = g.input();
    let noise_b = g.input();
    g.names.insert(var(valid), "bus.valid".into());
    g.names.insert(var(ready), "bus.ready".into());
    g.names.insert(var(noise_a), "bus.data_0".into());
    g.names.insert(var(noise_b), "bus.data_1".into());

    let err = g.latch(Init::Zero);
    let side = g.latch(Init::Zero);
    g.names.insert(var(err), "err_flag".into());
    g.names.insert(var(side), "side_reg".into());

    let violation = g.and(valid, ready ^ 1);
    let err_next = g.or(err, violation);
    let side_next = g.and(noise_a, noise_b);
    g.set_next(err, err_next);
    g.set_next(side, side_next);
    g.bads.push(err);
    g
}

#[test]
fn hotcut_ranks_latches_synthesizes_certified_helpers_and_proves_safe() {
    let (g, cti_cubes) = arbiter_aig();
    let hot = rank_hot_cut(&g, &cti_cubes, 2);
    assert_eq!(hot.len(), 2);
    assert_eq!(hot[0].signal_name, "arb.grant_0");
    assert_eq!(hot[1].signal_name, "arb.grant_1");

    let ctx = RunContext::new(Duration::from_secs(15));
    let res = prove_with_hotcut(&g, &cti_cubes, 2, informal_sat::best, &ctx);

    assert_eq!(res.verdict, Verdict::Safe);
    assert!(res.certified, "HotCut proof must be certified");
    assert!(
        res.helpers
            .iter()
            .any(|h| h.description == "!(arb.grant_0 && arb.grant_1)" && h.certified),
        "expected certified mutex helper lemma, got {:?}",
        res.helpers
    );
}

#[test]
fn diverse_cex_clustering_recovers_missing_handshake_assume_without_auto_apply() {
    let g = underconstrained_handshake_aig();
    let (report, traces) =
        cluster_diverse_cex(&g, 5, 16, informal_sat::best).expect("diverse CEX clustering");

    assert_eq!(report.cex_depth, Some(1));
    assert!(
        report.sampled_cex >= 8,
        "should collect many distinct noise CEX traces, got {}",
        report.sampled_cex
    );
    assert_eq!(report.sampled_cex, traces.len());
    assert!(
        !report.auto_applied,
        "environment assumes must never be auto-applied"
    );

    // Every CEX has `bus.valid == 1 && bus.ready == 0` in frame 0, while noise
    // inputs vary freely across both polarities.
    let top3: Vec<&str> = report
        .proposals
        .iter()
        .take(3)
        .map(|p| p.expression.as_str())
        .collect();
    assert!(
        top3.contains(&"!(bus.valid && !bus.ready)"),
        "expected `!(bus.valid && !bus.ready)` in top-3 proposals, got {:?}",
        report.proposals
    );
    // Verify noise inputs were NOT falsely blamed as single-input violations!
    assert!(
        !top3
            .iter()
            .any(|e| e.contains("data_0") || e.contains("data_1")),
        "noise inputs must not dominate proposals: {top3:?}"
    );
}

#[test]
fn diverse_cex_clustering_handles_toggling_handshake_and_free_init_latches() {
    // 2-cycle bug where `valid` MUST be 0 at cycle 0 and 1 at cycle 1,
    // and `ready` MUST be 1 at cycle 0 and 0 at cycle 1 (both signals toggle in every CEX!).
    // Also includes an `Init::Free` latch so free-init blocking is exercised.
    let mut g = Aig::new();
    let valid = g.input();
    let ready = g.input();
    g.names.insert(var(valid), "bus.valid".into());
    g.names.insert(var(ready), "bus.ready".into());

    let armed = g.latch(Init::Zero);
    let err = g.latch(Init::Zero);
    let free_tag = g.latch(Init::Free);
    let arm_cond = g.and(valid ^ 1, ready);
    let armed_n = g.or(armed, arm_cond);
    let viol = g.and(valid, ready ^ 1);
    let trigger = g.and(armed, viol);
    let err_n = g.or(err, trigger);
    g.set_next(armed, armed_n);
    g.set_next(err, err_n);
    g.set_next(free_tag, free_tag);
    g.bads.push(err);

    let (report, traces) =
        cluster_diverse_cex(&g, 4, 8, informal_sat::best).expect("toggling CEX clustering");
    assert_eq!(report.cex_depth, Some(2));
    assert!(
        traces.len() >= 2,
        "free-init latch should yield multiple distinct traces even with fixed handshake inputs, got {}",
        traces.len()
    );
    let exprs: Vec<&str> = report
        .proposals
        .iter()
        .map(|p| p.expression.as_str())
        .collect();
    assert!(
        exprs.contains(&"!(bus.valid && !bus.ready)"),
        "toggling handshake pair must be proposed, got {exprs:?}"
    );
}

#[test]
fn hotcut_downgrades_uncertified_verdict_and_wires_sat_termination() {
    use informal_hotcut::cluster_diverse_cex_ctx;
    use informal_sat::{Answer, Mini, Sat};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    // 1. When TCB certification fails (simulated by making the certification SAT
    //    instance return Unknown after IC3 finishes), `prove_with_hotcut` MUST
    //    downgrade `verdict` to `Verdict::Unknown` rather than leaking `Safe`.
    static CALL_COUNT: AtomicUsize = AtomicUsize::new(0);
    static TERM_WIRED: AtomicBool = AtomicBool::new(false);

    struct FailCertSat {
        inner: Mini,
        fail_solve: bool,
    }
    impl Sat for FailCertSat {
        fn add_clause(&mut self, lits: &[i32]) {
            self.inner.add_clause(lits);
        }
        fn solve(&mut self, assumptions: &[i32]) -> Answer {
            if self.fail_solve {
                Answer::Unknown
            } else {
                self.inner.solve(assumptions)
            }
        }
        fn value(&self, lit: i32) -> bool {
            self.inner.value(lit)
        }
        fn set_terminate(&mut self, f: Box<dyn Fn() -> bool + Send + 'static>) {
            TERM_WIRED.store(true, Ordering::SeqCst);
            self.inner.set_terminate(f);
        }
        fn name(&self) -> &'static str {
            "fail-cert-sat"
        }
    }

    // Simple safe AIG: latch starts 0, stays 0, bad = latch.
    // IC3 uses 2 solvers (1 for IC3 frames + 1 for initiation/consecution inside IC3),
    // then `certify::check` creates fresh solvers for init/consecution/safety.
    let mut g = Aig::new();
    let q = g.latch(Init::Zero);
    g.set_next(q, q);
    g.bads.push(q);

    // Fail solvers created after IC3 finishes so `certify::check` fails.
    CALL_COUNT.store(0, Ordering::SeqCst);
    TERM_WIRED.store(false, Ordering::SeqCst);
    let ctx = RunContext::new(Duration::from_secs(5));
    let res = prove_with_hotcut(
        &g,
        &[],
        0,
        || {
            let n = CALL_COUNT.fetch_add(1, Ordering::SeqCst);
            // First 2 solvers serve IC3; subsequent solvers serve `certify::check`.
            Box::new(FailCertSat {
                inner: Mini::default(),
                fail_solve: n >= 2,
            })
        },
        &ctx,
    );
    assert!(
        TERM_WIRED.load(Ordering::SeqCst),
        "HotCut must wire ctx termination callback into SAT solvers"
    );
    assert!(
        !res.certified,
        "certification must fail under FailCertSat: {res:?}"
    );
    assert!(
        matches!(res.verdict, Verdict::Unknown { .. }),
        "uncertified HotCut verdict must be downgraded to Unknown, got {:?}",
        res.verdict
    );

    // 2. `cluster_diverse_cex_ctx` respects pre-cancelled RunContext immediately.
    let mut g_bad = Aig::new();
    let x = g_bad.input();
    g_bad.bads.push(x);
    let cancelled = RunContext::new(Duration::from_secs(5));
    cancelled.cancel.cancel();
    let (rep, traces) =
        cluster_diverse_cex_ctx(&g_bad, 3, 4, informal_sat::best, &cancelled).expect("cancelled");
    assert_eq!(rep.cex_depth, None);
    assert!(traces.is_empty());
}
