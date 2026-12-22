use super::*;
use informal_aig::{neg, FALSE, TRUE};

fn sat() -> Box<dyn Sat> {
    informal_sat::best()
}

/// Two latches that always toggle together from 0; bad = they differ.
fn twins() -> Aig {
    let mut g = Aig::new();
    let a = g.latch(Init::Zero);
    let b = g.latch(Init::Zero);
    g.set_next(a, neg(a));
    g.set_next(b, neg(b));
    let bad = g.xor(a, b);
    g.bads.push(bad);
    g
}

#[test]
fn accepts_an_inductive_invariant_and_rejects_wrong_ones() {
    let g = twins();
    let (a, b) = (g.latches[0].lit, g.latches[1].lit);
    // a == b.
    let good = vec![vec![neg(a), b], vec![a, neg(b)]];
    assert_eq!(check(&g, &good, &sat), Ok(()));
    // Not inductive: a is false holds initially but not after a step.
    assert_eq!(
        check(&g, &[vec![neg(a)], vec![neg(b)]], &sat),
        Err("consecution fails".into())
    );
    // Does not hold initially.
    assert_eq!(check(&g, &[vec![a]], &sat), Err("init fails".into()));
    // Inductive (true) but too weak to exclude the bad states.
    assert_eq!(check(&g, &[], &sat), Err("safety fails".into()));
}

#[test]
fn lifts_merged_and_constant_latches_back() {
    let g = twins();
    // Preprocessing merged b into a, and IC3 needed no lemma: the
    // invariant is the merge itself.
    let mut p = Aig::new();
    let pa = p.latch(Init::Zero);
    p.set_next(pa, neg(pa));
    let map = vec![Some(pa), Some(pa)];
    let inv = lift(&g, &map, &p, &[]).unwrap();
    assert_eq!(check(&g, &inv, &sat), Ok(()));
    // A wrong merge (b == !a) is caught on the loaded model.
    let wrong = vec![Some(pa), Some(neg(pa))];
    let inv = lift(&g, &wrong, &p, &[]).unwrap();
    assert_eq!(check(&g, &inv, &sat), Err("init fails".into()));
    // A latch claimed constant that is not.
    let inv = lift(&g, &vec![Some(FALSE), None], &p, &[]).unwrap();
    assert_eq!(check(&g, &inv, &sat), Err("consecution fails".into()));
    // Lemma cubes are blocked: cube {pa} means clause !a.
    let inv = lift(&g, &vec![Some(pa), None], &p, &[vec![pa]]).unwrap();
    assert_eq!(inv, vec![vec![neg(g.latches[0].lit)]]);
}

/// a' = 0, b' = a, both from `a0` / 0; bad = b. With a0 = 0 the
/// property is 2-inductive but not 1-inductive; with a0 = 1 it fails
/// at depth 1.
fn shift(a0: Init) -> Aig {
    let mut g = Aig::new();
    let a = g.latch(a0);
    let b = g.latch(Init::Zero);
    g.set_next(a, FALSE);
    g.set_next(b, a);
    g.bads.push(b);
    g
}

#[test]
fn checks_k_induction_depth_base_and_step() {
    let never = || false;
    let g = shift(Init::Zero);
    assert_eq!(check_kind(&g, &[], 2, &sat, &never), Ok(()));
    assert_eq!(
        check_kind(&g, &[], 1, &sat, &never),
        Err("step fails".into())
    );
    let bad = shift(Init::One);
    assert_eq!(
        check_kind(&bad, &[], 2, &sat, &never),
        Err("base fails".into())
    );
    // A strengthening that is not inductive is caught first.
    let a = g.latches[0].lit;
    assert_eq!(
        check_kind(&g, &[vec![a]], 2, &sat, &never),
        Err("init fails".into())
    );
}

/// A 3-bit counter from 0, bad at 7 (reached at depth 7). Paths of
/// three states that differ pairwise on the low bit alone do not
/// exist, so a check that took "differ" from a caller who named only
/// that bit would pass a 2-induction proof of a false property. The
/// check computes the state itself and rejects it.
#[test]
fn k_induction_distinctness_covers_the_whole_cone() {
    let never = || false;
    let mut g = Aig::new();
    let b: Vec<Lit> = (0..3).map(|_| g.latch(Init::Zero)).collect();
    let c1 = g.and(b[0], b[1]);
    let x1 = {
        let n = g.and(neg(b[0]), neg(b[1]));
        g.and(neg(c1), neg(n))
    };
    let x2 = {
        let n = g.and(neg(c1), neg(b[2]));
        let both = g.and(c1, b[2]);
        g.and(neg(both), neg(n))
    };
    g.set_next(b[0], neg(b[0]));
    g.set_next(b[1], x1);
    g.set_next(b[2], x2);
    let top = g.and(c1, b[2]);
    g.bads.push(top);
    assert_eq!(
        check_kind(&g, &[], 2, &sat, &never),
        Err("step fails".into())
    );
    assert_eq!(
        check_kind(&g, &[], 7, &sat, &never),
        Err("step fails".into())
    );
    assert_eq!(
        check_kind(&g, &[], 8, &sat, &never),
        Err("base fails".into())
    );
}

/// shift() with a free-running clock latch: a folded k-induction
/// proof is checked over pairs of loaded steps, its base covers both
/// half-steps, and the clock's phase must hold initially.
#[test]
fn checks_folded_k_induction() {
    let never = || false;
    let clocked = |a0: Init| {
        let mut g = shift(a0);
        let c = g.latch(Init::Zero);
        g.set_next(c, neg(c));
        g
    };
    let g = clocked(Init::Zero);
    let phase = vec![neg(g.latches[2].lit)];
    assert_eq!(
        check_kind_folded(&g, &[phase], 1, &sat, &never).map(|_| ()),
        Ok(())
    );
    // b is 1 at loaded step 1: inside the base of a depth-1 proof.
    let bad = clocked(Init::One);
    let phase_bad = vec![neg(bad.latches[2].lit)];
    assert_eq!(
        check_kind_folded(&bad, &[phase_bad], 1, &sat, &never),
        Err("base fails".into())
    );
    // The wrong phase is not initial.
    let wrong = vec![g.latches[2].lit];
    assert_eq!(
        check_kind_folded(&g, &[wrong], 1, &sat, &never),
        Err("init fails".into())
    );
}

#[test]
fn checks_unsafe_depth_on_the_loaded_model() {
    let never = || false;
    // shift(One): b becomes 1 at frame 1.
    let g = shift(Init::One);
    assert_eq!(check_unsafe(&g, 1, &sat, &never), Ok(()));
    assert!(check_unsafe(&g, 0, &sat, &never)
        .unwrap_err()
        .starts_with("unsafe fails"));
    // shift(Zero) is safe: no depth works.
    let s = shift(Init::Zero);
    assert!(check_unsafe(&s, 3, &sat, &never)
        .unwrap_err()
        .starts_with("unsafe fails"));
}

/// clk toggles from 0; a holds the clock's last value.
fn clocked(bad_on_high_phase: bool) -> Aig {
    let mut g = Aig::new();
    let clk = g.latch(Init::Zero);
    let a = g.latch(Init::Zero);
    g.set_next(clk, neg(clk));
    g.set_next(a, clk);
    let bad = if bad_on_high_phase {
        g.and(a, clk) // never: a is 0 whenever clk is 1
    } else {
        g.and(a, neg(clk)) // at step 2
    };
    g.bads.push(bad);
    g
}

#[test]
fn folded_invariants_are_checked_over_two_steps() {
    let g = clocked(true);
    let clk = g.latches[0].lit;
    // "The clock is low" holds on the even phase only: fine as a
    // 2-step invariant, not as a 1-step one.
    let inv = vec![vec![neg(clk)]];
    assert_eq!(check_folded(&g, &inv, &sat), Ok(()));
    assert_eq!(check(&g, &inv, &sat), Err("consecution fails".into()));
    // The same invariant does not make the other property safe.
    let bad = clocked(false);
    assert_eq!(check_folded(&bad, &inv, &sat), Err("safety fails".into()));
    // Without the phase, the second half-step is not covered.
    assert_eq!(check_folded(&g, &[], &sat), Err("safety fails".into()));
    // OK stands for "the last half-step met the constraints": with no
    // constraints it is true, so a clause of OK alone holds and a
    // clause of its negation alone does not.
    assert_eq!(check_folded(&g, &[vec![neg(clk)], vec![OK]], &sat), Ok(()));
    assert_eq!(
        check_folded(&g, &[vec![neg(clk)], vec![OK ^ 1]], &sat),
        Err("init fails".into())
    );
}

#[test]
fn replay_unsafe_init_expr_chained_and_unsat_rejected() {
    // (a) Chained Init::Expr (`init s1 = in0; init s2 = s1; bad = s2`).
    let mut chained = Aig::new();
    let in0 = chained.input();
    let s1 = chained.latch(Init::Expr(in0));
    let s2 = chained.latch(Init::Expr(s1));
    chained.set_next(s1, s1);
    chained.set_next(s2, s2);
    chained.bads.push(s2);

    // Consistent trace.init = [true, true] satisfies init s1 = in0, init s2 = s1
    // and reaches bad at depth 0.
    let t_hit = Trace {
        init: vec![true, true],
        inputs: vec![vec![true]],
    };
    assert_eq!(replay_unsafe_bad(&chained, 0, &t_hit), Ok(0));

    // Spoofed/stale trace.init = [false, false] with in0 = true violates init s1 = in0
    // and MUST be rejected rather than silently overwritten.
    let t_spoof_expr = Trace {
        init: vec![false, false],
        inputs: vec![vec![true]],
    };
    assert_eq!(
        replay_unsafe_bad(&chained, 0, &t_spoof_expr),
        Err("unsafe fails: trace violates init expression".into())
    );

    // Consistent trace.init = [false, false] with in0 = false does not reach bad.
    let t_miss = Trace {
        init: vec![false, false],
        inputs: vec![vec![false]],
    };
    assert_eq!(
        replay_unsafe_bad(&chained, 0, &t_miss),
        Err("unsafe fails: simulated trace does not reach a bad state".into())
    );

    // Spoofed trace.init = [true, true] with in0 = false violates init s1 = in0.
    let t_spoof_miss = Trace {
        init: vec![true, true],
        inputs: vec![vec![false]],
    };
    assert_eq!(
        replay_unsafe_bad(&chained, 0, &t_spoof_miss),
        Err("unsafe fails: trace violates init expression".into())
    );

    // (b) Unsatisfiable / cyclic Init::Expr (`init s = !s; bad = TRUE`)
    // must reject spurious traces regardless of trace.init.
    let mut unsat = Aig::new();
    let s = unsat.latch(Init::Free);
    unsat.latches[0].init = Init::Expr(neg(s));
    unsat.set_next(s, s);
    unsat.bads.push(TRUE);
    for init_val in [false, true] {
        let t = Trace {
            init: vec![init_val],
            inputs: vec![vec![]],
        };
        assert_eq!(
            replay_unsafe_bad(&unsat, 0, &t),
            Err("unsafe fails: trace violates init expression".into())
        );
    }

    // Also reject a 2-latch odd cycle (`init a = b; init b = !a`).
    let mut odd_cycle = Aig::new();
    let a = odd_cycle.latch(Init::Free);
    let b = odd_cycle.latch(Init::Free);
    odd_cycle.latches[0].init = Init::Expr(b);
    odd_cycle.latches[1].init = Init::Expr(neg(a));
    odd_cycle.set_next(a, a);
    odd_cycle.set_next(b, b);
    odd_cycle.bads.push(TRUE);
    for init_pair in [[false, false], [false, true], [true, false], [true, true]] {
        let t = Trace {
            init: init_pair.to_vec(),
            inputs: vec![vec![]],
        };
        assert_eq!(
            replay_unsafe_bad(&odd_cycle, 0, &t),
            Err("unsafe fails: trace violates init expression".into())
        );
    }
}

#[test]
fn replay_rejects_mismatched_input_width_and_check_rejects_oob_inv_lits() {
    let mut g = Aig::new();
    let x = g.input();
    let l = g.latch(Init::Zero);
    g.set_next(l, x);
    g.bads.push(l);

    // Truncated per-frame input vector must return Err instead of panicking.
    let bad_trace = Trace {
        init: vec![false],
        inputs: vec![vec![]],
    };
    assert!(replay_unsafe_bad(&g, 0, &bad_trace).is_err());

    // Out-of-bounds invariant literal must return Err instead of panicking.
    let oob_lit = 2 * (g.nodes.len() as u32 + 5);
    assert!(check(&g, &[vec![oob_lit]], &informal_sat::best).is_err());
    assert!(check_circuit(&g, &[], &[vec![oob_lit]], &informal_sat::best).is_err());
}

#[test]
fn lift_circuit_handles_deep_and_chain_without_stack_overflow() {
    let mut g = Aig::new();
    let a = g.latch(Init::Zero);
    let b = g.latch(Init::Zero);
    g.set_next(a, a);
    g.set_next(b, b);
    let mut cur = a;
    for i in 0..20_000 {
        let other = if i % 2 == 0 { b } else { neg(b) };
        cur = g.raw_and(cur, other);
    }
    g.bads.push(cur);

    let lmap = vec![Some(a), Some(b)];
    let (aux, inv) = lift_circuit(&g, &lmap, &g, &[vec![cur]], None).expect("iterative lift");
    assert!(!inv.is_empty());
    assert!(aux.len() <= 20_000);
}

#[test]
fn replay_rejects_spoofed_init_zero_init_one_and_init_expr() {
    // Latch 0: Init::Zero, Latch 1: Init::One, bad = Latch 1 (true at cycle 0).
    let mut g = Aig::new();
    let l0 = g.latch(Init::Zero);
    let l1 = g.latch(Init::One);
    g.set_next(l0, l0);
    g.set_next(l1, l1);
    g.bads.push(l1);

    // Valid trace passes.
    let good = Trace {
        init: vec![false, true],
        inputs: vec![vec![]],
    };
    assert_eq!(replay_unsafe_bad(&g, 0, &good), Ok(0));

    // Spoofed Init::Zero (`true` instead of `false`) MUST be rejected.
    let spoof_zero = Trace {
        init: vec![true, true],
        inputs: vec![vec![]],
    };
    assert!(
        replay_unsafe_bad(&g, 0, &spoof_zero).is_err(),
        "spoofed trace.init on Init::Zero must return Err"
    );

    // Spoofed Init::One (`false` instead of `true`) MUST be rejected.
    let spoof_one = Trace {
        init: vec![false, false],
        inputs: vec![vec![]],
    };
    assert!(
        replay_unsafe_bad(&g, 0, &spoof_one).is_err(),
        "spoofed trace.init on Init::One must return Err"
    );
}

#[test]
fn tcb_rejects_depth_overflow_and_non_state_inv_literals() {
    let mut g = Aig::new();
    let inp = g.input();
    let l = g.latch(Init::Zero);
    let gate = g.and(inp, l);
    g.set_next(l, l);
    g.bads.push(l);

    // Depth overflow (`k = usize::MAX / 2` -> `2 * k + 2` overflows) must return Err, not panic.
    assert!(
        check_kind_folded(&g, &[], usize::MAX / 2, &sat, &|| false).is_err(),
        "check_kind_folded must reject overflowing k cleanly"
    );
    assert!(
        check_kind(&g, &[], usize::MAX, &sat, &|| false).is_err(),
        "check_kind must reject k = usize::MAX cleanly"
    );

    // Node::Input and Node::And literals inside `inv` must be rejected by validate_inv_lits.
    assert!(
        check(&g, &[vec![inp]], &sat).is_err(),
        "Node::Input in inv must be rejected"
    );
    assert!(
        check(&g, &[vec![gate]], &sat).is_err(),
        "Node::And in inv must be rejected"
    );
    assert!(
        check_circuit(&g, &[], &[vec![inp]], &sat).is_err(),
        "Node::Input in check_circuit inv must be rejected"
    );
    assert!(
        check_folded(&g, &[vec![inp]], &sat).is_err(),
        "Node::Input in check_folded inv must be rejected"
    );
    assert!(
        check_kind(&g, &[vec![inp]], 1, &sat, &|| false).is_err(),
        "Node::Input in check_kind inv must be rejected"
    );
}
