use super::*;
use informal_aig::neg;

#[test]
fn ic3_inn_lift_recalls_cross_cone_internal_signal_and_syncs_value() {
    let mut g = Aig::new();
    let i = g.input();
    let a = g.latch(Init::Zero);
    let b = g.latch(Init::Zero);
    let c = g.latch(Init::Zero);
    let ai = g.and(a, i);
    let c_next = g.and(ai, b);
    let v = g.and(a, b);
    let v_next = g.and(a, b);
    g.set_next(a, a);
    g.set_next(b, b);
    g.set_next(c, c_next);
    g.bads.push(c);

    let extra_frozen = vec![var(v), var(v_next)];
    let tpl = std::sync::Arc::new(cnf::build_with_frozen(&g, &extra_frozen, &|| false));
    let make = Box::new(|| -> Box<dyn Sat> { Box::new(informal_sat::Mini::with_seed(4)) });
    let mut ic3 = Ic3::with_internal_signals_until(
        &g,
        tpl,
        vec![(var(v), v_next, Some(false))],
        make,
        Config::default(),
        &|| false,
    )
    .unwrap();

    let state = vec![a, b, neg(c), neg(v)];
    let lifted = ic3.lift(state, &[t(i)], &[t(c_next)]);
    assert_eq!(ic3.stats_lift_fallbacks, 0);
    assert_eq!(lifted, vec![v]);
}

#[test]
fn empty_bads_returns_safe_immediately() {
    let mut g = Aig::new();
    let a = g.latch(Init::Zero);
    g.set_next(a, a);
    let make = Box::new(|| -> Box<dyn Sat> { Box::new(informal_sat::Mini::with_seed(4)) });
    let mut ic3 = Ic3::new(&g, make).unwrap();
    let ctx = RunContext::new(std::time::Duration::from_secs(5));
    assert!(matches!(ic3.check(&ctx), Verdict::Safe));
    assert_eq!(ic3.invariant(), Some(Vec::new()));
}

#[test]
fn ic3_inn_intersects_init_handles_correlated_free_latches() {
    // `a` and `b` have `Init::Free`, so `v = a & b` has `init_of = None`.
    // The cube `[!a, v]` is UNSAT on `F_0` because `v => a`.
    let mut g = Aig::new();
    let a = g.latch(Init::Free);
    let b = g.latch(Init::Free);
    let v = g.and(a, b);
    g.set_next(a, a);
    g.set_next(b, b);
    g.bads.push(v);

    let extra_frozen = vec![var(v)];
    let tpl = std::sync::Arc::new(cnf::build_with_frozen(&g, &extra_frozen, &|| false));
    let make = Box::new(|| -> Box<dyn Sat> { Box::new(informal_sat::Mini::with_seed(4)) });
    let mut ic3 = Ic3::with_internal_signals_until(
        &g,
        tpl,
        vec![(var(v), v, None)],
        make,
        Config::default(),
        &|| false,
    )
    .unwrap();

    assert!(!ic3.intersects_init(&[neg(a), v]));
    assert!(ic3.intersects_init(&[a, v]));
}

#[test]
fn h3_coupled_promotion_does_not_demote_inf_lemma_to_frame() {
    // 3-latch mutually inductive cycle `a' = b`, `b' = c`, `c' = a` (all init 0)
    // paired with shared latch `x` (`Init::One`, `x' = x`) so `[a, x]`, `[b, x]`,
    // `[c, x]` share variable `x` in H3's local cone. Separate unpushable cubes
    // (`u1` in frame 1, `u2` in frame 2) trigger `stall_push` so `[c, x]` stays
    // in frame 1 and `[b, x]` stays in frame 2. At `i = 3`, pushing `[a, x]`
    // runs H3 micro-Houdini and promotes `{[a, x], [b, x], [c, x]}` straight to
    // `inf` (`usize::MAX`). `propagate()` must NOT demote `level_of[[a, x]]`
    // back to `4` or re-add `[a, x]` to `frames[4]`.
    let mut g = Aig::new();
    let inp = g.input();
    let a = g.latch(Init::Zero);
    let b = g.latch(Init::Zero);
    let c = g.latch(Init::Zero);
    let x = g.latch(Init::One);
    let u1 = g.latch(Init::Zero);
    let u2 = g.latch(Init::Zero);
    let mut dummies = Vec::new();
    for _ in 0..7 {
        let d = g.latch(Init::Free);
        g.set_next(d, d);
        dummies.push(d);
    }
    g.set_next(a, b);
    g.set_next(b, c);
    g.set_next(c, a);
    g.set_next(x, x);
    g.set_next(u1, inp);
    g.set_next(u2, inp);
    let bad = g.and(a, x);
    g.bads.push(bad);

    let mut cube_a = vec![a, x];
    cube_a.sort_unstable();
    let mut cube_b = vec![b, x];
    cube_b.sort_unstable();
    let mut cube_c = vec![c, x];
    cube_c.sort_unstable();

    let cfg = Config {
        coupled_push: true,
        stall_push: true,
        ..Config::default()
    };
    let make = Box::new(|| -> Box<dyn Sat> { Box::new(informal_sat::Mini::with_seed(4)) });
    let mut ic3 = Ic3::with_config(&g, make, cfg).unwrap();
    ic3.push_frame(); // F_1
    ic3.push_frame(); // F_2
    ic3.push_frame(); // F_3
    ic3.push_frame(); // F_4
    for mask in 0u32..120 {
        if mask == 50 {
            ic3.add_lemma_quiet(cube_c.clone(), 1);
            ic3.add_lemma_quiet(cube_b.clone(), 2);
        }
        let mut c1 = vec![u1];
        let mut c2 = vec![u2];
        for (bit, &d) in dummies.iter().enumerate() {
            let l = if (mask >> bit) & 1 == 1 { d } else { neg(d) };
            c1.push(l);
            c2.push(l);
        }
        c1.sort_unstable();
        c2.sort_unstable();
        ic3.add_lemma_quiet(c1, 1);
        ic3.add_lemma_quiet(c2, 2);
    }
    ic3.add_lemma_quiet(cube_a.clone(), 3);

    let ctx = RunContext::new(std::time::Duration::from_secs(5));
    let _ = ic3.propagate(&ctx);
    assert_eq!(ic3.level_of.get(&cube_a), Some(&usize::MAX));
    assert!(!ic3.frames[4].contains(&cube_a));
    assert!(ic3.inf.contains(&cube_a));
}
