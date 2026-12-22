use informal_aig::{Aig, Lit, FALSE};
use informal_polysec::{
    check_aig_word_miter, check_btor2_miter, AlgebraicDomain, PolySecConfig, PolySecVerdict,
};

#[test]
fn fused_mac_64bit_proves_equivalent_instantly() {
    // 64-bit SEC miter:
    //   spec = (a + b) * c + d
    //   impl = (a * c) + (b * c) + d
    //   bad  = neq(spec, impl)
    let btor = "\
1 sort bitvec 64
2 sort bitvec 1
3 input 1 a
4 input 1 b
5 input 1 c
6 input 1 d
7 add 1 3 4
8 mul 1 7 5
9 add 1 8 6 spec
10 mul 1 3 5
11 mul 1 4 5
12 add 1 10 11
13 add 1 12 6 impl
14 neq 2 9 13
15 bad 14
";
    let model = informal_ir::parse(btor).expect("parse 64-bit MAC miter");
    let res = check_btor2_miter(&model, &PolySecConfig::default()).expect("polysec");

    assert_eq!(res.verdict, PolySecVerdict::Equivalent);
    assert_eq!(res.domain, Some(AlgebraicDomain::ZMod2W { width: 64 }));
    let cert = res.certificate.expect("certificate must be emitted");
    assert!(cert.final_remainder_zero);
    assert!(cert.verified);
}

#[test]
fn shift_add_multiplier_64bit_proves_equivalent() {
    // 64-bit constant-multiplier strength reduction:
    //   spec = a * 11
    //   impl = (a << 3) + (a << 1) + a
    let btor = "\
1 sort bitvec 64
2 sort bitvec 1
3 input 1 a
4 constd 1 11
5 constd 1 3
6 constd 1 1
7 mul 1 3 4 spec
8 sll 1 3 5
9 sll 1 3 6
10 add 1 8 9
11 add 1 10 3 impl
12 neq 2 7 11
13 bad 12
";
    let model = informal_ir::parse(btor).expect("parse shift-add miter");
    let res = check_btor2_miter(&model, &PolySecConfig::default()).expect("polysec");
    assert_eq!(res.verdict, PolySecVerdict::Equivalent);
    assert!(res.certificate.is_some_and(|c| c.verified));
}

#[test]
fn buggy_64bit_multiplier_yields_verified_cex() {
    // Buggy impl drops the `+ 1` offset vs spec:
    //   spec = (a + b) * (a - b)
    //   impl = (a * a) - (b * b) + b  (bug: extra `+ b`!)
    let btor = "\
1 sort bitvec 64
2 sort bitvec 1
3 input 1 a
4 input 1 b
5 add 1 3 4
6 sub 1 3 4
7 mul 1 5 6 spec
8 mul 1 3 3
9 mul 1 4 4
10 sub 1 8 9
11 add 1 10 4 impl
12 neq 2 7 11
13 bad 12
";
    let model = informal_ir::parse(btor).expect("parse buggy mult miter");
    let res = check_btor2_miter(&model, &PolySecConfig::default()).expect("polysec");
    match res.verdict {
        PolySecVerdict::NotEquivalent(cex) => {
            assert!(cex.verified, "CEX must replay as spec != impl");
            assert_ne!(cex.spec_value, cex.impl_value);
        }
        other => panic!("expected NotEquivalent with verified CEX, got {other:?}"),
    }
}

#[test]
fn gf2_crc_xor_cone_proves_equiv_and_catches_mutant() {
    // Equivalent 32-bit GF(2) coding cone:
    //   spec = (d0 ^ d1) ^ (d2 ^ 0xEDB88320)
    //   impl = ((d0 ^ d2) ^ 0xEDB88320) ^ d1
    let equiv = "\
1 sort bitvec 32
2 sort bitvec 1
3 input 1 d0
4 input 1 d1
5 input 1 d2
6 consth 1 EDB88320
7 xor 1 3 4
8 xor 1 5 6
9 xor 1 7 8 spec
10 xor 1 3 5
11 xor 1 10 6
12 xor 1 11 4 impl
13 neq 2 9 12
14 bad 13
";
    let m_eq = informal_ir::parse(equiv).expect("parse gf2 equiv");
    let res_eq = check_btor2_miter(&m_eq, &PolySecConfig::default()).expect("gf2 check");
    assert_eq!(res_eq.verdict, PolySecVerdict::Equivalent);
    assert_eq!(res_eq.domain, Some(AlgebraicDomain::Gf2 { width: 32 }));

    // Mutated polynomial constant (1-bit flip in CRC poly): must return verified CEX.
    let buggy = equiv.replace("11 xor 1 10 6", "11 xor 1 10 10");
    let m_bug = informal_ir::parse(&buggy).expect("parse gf2 bug");
    let res_bug = check_btor2_miter(&m_bug, &PolySecConfig::default()).expect("gf2 bug check");
    match res_bug.verdict {
        PolySecVerdict::NotEquivalent(cex) => {
            assert!(cex.verified);
            assert_ne!(cex.spec_value, cex.impl_value);
        }
        other => panic!("expected NotEquivalent on GF(2) mutant, got {other:?}"),
    }
}

fn aig_xor(g: &mut Aig, a: Lit, b: Lit) -> Lit {
    let a_and_nb = g.and(a, b ^ 1);
    let na_and_b = g.and(a ^ 1, b);
    g.or(a_and_nb, na_and_b)
}

fn ripple_adder(g: &mut Aig, a: &[Lit], b: &[Lit]) -> Vec<Lit> {
    let mut sum = Vec::with_capacity(a.len());
    let mut carry = FALSE;
    for (&ai, &bi) in a.iter().zip(b.iter()) {
        let p = aig_xor(g, ai, bi);
        let s = aig_xor(g, p, carry);
        let ab = g.and(ai, bi);
        let pc = g.and(p, carry);
        carry = g.or(ab, pc);
        sum.push(s);
    }
    sum
}

/// Alternative carry-generate/propagate adder with swapped operand order & carry form.
fn alt_adder(g: &mut Aig, a: &[Lit], b: &[Lit]) -> Vec<Lit> {
    let mut sum = Vec::with_capacity(a.len());
    let mut carry = FALSE;
    for (&ai, &bi) in a.iter().zip(b.iter()) {
        let bc_xor = aig_xor(g, bi, carry);
        let s = aig_xor(g, ai, bc_xor);
        let ab = g.and(ai, bi);
        let ac = g.and(ai, carry);
        let bc = g.and(bi, carry);
        let t = g.or(ab, ac);
        carry = g.or(t, bc);
        sum.push(s);
    }
    sum
}

#[test]
fn aig_bit_level_adder_miter_proves_equiv_and_catches_bit_bug() {
    let mut g = Aig::new();
    let a: Vec<Lit> = (0..6).map(|_| g.input()).collect();
    let b: Vec<Lit> = (0..6).map(|_| g.input()).collect();
    let spec = ripple_adder(&mut g, &a, &b);
    let imp = alt_adder(&mut g, &a, &b);

    let res =
        check_aig_word_miter(&g, &spec, &imp, &PolySecConfig::default()).expect("aig polysec");
    assert_eq!(res.verdict, PolySecVerdict::Equivalent);
    assert!(res.certificate.is_some_and(|c| c.verified));

    // Flip bit 3 of `imp`: must catch and replay-verify a concrete bit-level CEX.
    let mut buggy_imp = imp;
    buggy_imp[3] ^= 1;
    let res_bug =
        check_aig_word_miter(&g, &spec, &buggy_imp, &PolySecConfig::default()).expect("aig bug");
    match res_bug.verdict {
        PolySecVerdict::NotEquivalent(cex) => {
            assert!(cex.verified);
            assert_ne!(cex.spec_value, cex.impl_value);
        }
        other => panic!("expected NotEquivalent on bit-level mutant, got {other:?}"),
    }
}

#[test]
fn signed_miter_operands_multi_bad_constraints_and_negated_sll() {
    // 1. Signed miter operand: `bad = neq(-a, ~a)` must prove Equivalent, while
    //    `bad = neq(-a, a)` must yield NotEquivalent (not ignore the `-` sign!).
    let signed_eq = "\
1 sort bitvec 8
2 sort bitvec 1
3 input 1 a
4 not 1 3
5 neq 2 -3 4
6 bad 5
";
    let m_eq = informal_ir::parse(signed_eq).unwrap();
    let res = check_btor2_miter(&m_eq, &PolySecConfig::default()).unwrap();
    assert_eq!(res.verdict, PolySecVerdict::Equivalent);

    let signed_neq = "\
1 sort bitvec 8
2 sort bitvec 1
3 input 1 a
4 neq 2 -3 3
5 bad 4
";
    let m_neq = informal_ir::parse(signed_neq).unwrap();
    let res = check_btor2_miter(&m_neq, &PolySecConfig::default()).unwrap();
    assert!(
        matches!(res.verdict, PolySecVerdict::NotEquivalent(cex) if cex.verified),
        "negated miter operand `-3` vs `3` must be NotEquivalent"
    );

    // 2. Multiple `Op::Bad` lines: 1st bad is equivalent, 2nd bad is violated -> MUST NOT return Equivalent!
    let multi_bad = "\
1 sort bitvec 8
2 sort bitvec 1
3 input 1 a
4 input 1 b
5 add 1 3 4
6 add 1 4 3
7 neq 2 5 6
8 bad 7
9 neq 2 3 4
10 bad 9
";
    let m_multi = informal_ir::parse(multi_bad).unwrap();
    let res = check_btor2_miter(&m_multi, &PolySecConfig::default()).unwrap();
    assert!(
        matches!(res.verdict, PolySecVerdict::NotEquivalent(cex) if cex.verified),
        "2nd bad line violation must never be skipped"
    );

    // 3. Model with `Op::Constraint` must cleanly return FallbackNeeded (not spurious NotEquivalent).
    let constrained = "\
1 sort bitvec 8
2 sort bitvec 1
3 input 1 a
4 input 1 b
5 eq 2 3 4
6 constraint 5
7 neq 2 3 4
8 bad 7
";
    let m_con = informal_ir::parse(constrained).unwrap();
    let res = check_btor2_miter(&m_con, &PolySecConfig::default()).unwrap();
    assert!(
        matches!(res.verdict, PolySecVerdict::FallbackNeeded { .. }),
        "constrained model must yield FallbackNeeded, got {:?}",
        res.verdict
    );

    // 4. Negated shift constant in `Op::Sll`: `a << (~0xFE)` == `a << 1` == `a + a` (mod 2^8).
    let neg_sll = "\
1 sort bitvec 8
2 sort bitvec 1
3 input 1 a
4 consth 1 FE
5 sll 1 3 -4
6 add 1 3 3
7 neq 2 5 6
8 bad 7
";
    let m_sll = informal_ir::parse(neg_sll).unwrap();
    let res = check_btor2_miter(&m_sll, &PolySecConfig::default()).unwrap();
    assert_eq!(res.verdict, PolySecVerdict::Equivalent);
    assert!(res.certificate.is_some_and(|c| c.verified));
}

#[test]
fn wide_intermediate_and_aig_latch_cex_and_cancel() {
    // 1. Intermediate node wider than 128 bits must yield FallbackNeeded without panicking.
    let wide = "\
1 sort bitvec 256
2 sort bitvec 8
3 sort bitvec 1
4 input 1 big
5 slice 2 4 7 0
6 neq 3 5 5
7 bad 6
";
    let m_wide = informal_ir::parse(wide).unwrap();
    let res = check_btor2_miter(&m_wide, &PolySecConfig::default()).unwrap();
    assert!(matches!(res.verdict, PolySecVerdict::FallbackNeeded { .. }));

    // 2. Sequential AIG miter includes `Node::Latch` assignments in `PolyCex.inputs`.
    let mut g = Aig::new();
    let q = g.latch(informal_aig::Init::Zero);
    g.names.insert(informal_aig::var(q), "state_q".into());
    g.set_next(q, q);
    let res = check_aig_word_miter(&g, &[q], &[q ^ 1], &PolySecConfig::default()).unwrap();
    match res.verdict {
        PolySecVerdict::NotEquivalent(cex) => {
            assert!(cex.verified);
            assert!(cex.named_inputs.contains_key("state_q"));
            assert!(!cex.inputs.is_empty());
        }
        other => panic!("expected NotEquivalent with latch assignment, got {other:?}"),
    }

    // 3. Cancellation is honored by `PolySecEngine::check`.
    use informal_engine::{CheckRequest, Engine, ModelFormat, RunContext, Verdict};
    let ctx = RunContext::new(std::time::Duration::from_secs(5));
    ctx.cancel.cancel();
    let req = CheckRequest::new(
        std::path::PathBuf::from("unused.btor2"),
        ModelFormat::Btor2,
        std::time::Duration::from_secs(5),
    );
    let er = informal_polysec::PolySecEngine.check(&req, &ctx).unwrap();
    assert!(matches!(er.verdict, Verdict::Unknown { .. }));
}

#[test]
fn exponent_overflow_x_pow_2_32_plus_1_must_not_prove_equivalent() {
    // 8-bit miter: spec = x^(2^32 + 1) via 32 repeated squarings + one mul by x;
    // impl = x. For x = 2: 2^(2^32 + 1) = 0 (mod 256) != 2!
    // Unchecked u32 addition wrapped 2^32 -> 0, making x^(2^32 + 1) collapse to x^1 == x.
    let mut btor = String::from(
        "\
1 sort bitvec 8
2 sort bitvec 1
3 input 1 x
",
    );
    let mut prev = 3u32;
    for step in 0..32u32 {
        let id = 4 + step;
        btor.push_str(&format!("{id} mul 1 {prev} {prev}\n"));
        prev = id;
    }
    let spec_id = prev + 1;
    let neq_id = spec_id + 1;
    let bad_id = neq_id + 1;
    btor.push_str(&format!("{spec_id} mul 1 {prev} 3 spec\n"));
    btor.push_str(&format!("{neq_id} neq 2 {spec_id} 3\n"));
    btor.push_str(&format!("{bad_id} bad {neq_id}\n"));

    let model = informal_ir::parse(&btor).expect("parse 8-bit repeated-squaring miter");
    let res = check_btor2_miter(&model, &PolySecConfig::default()).expect("polysec");
    assert_ne!(
        res.verdict,
        PolySecVerdict::Equivalent,
        "x^(2^32 + 1) is NOT equivalent to x mod 256 (x = 2 gives 0 != 2)!"
    );
    assert!(
        matches!(res.verdict, PolySecVerdict::FallbackNeeded { .. }),
        "exponent cap/overflow must yield FallbackNeeded cleanly, got {:?}",
        res.verdict
    );
}

#[test]
fn poly_eval_handles_huge_exponent_in_log_time_and_degree_uses_u64() {
    use informal_polysec::{Monomial, Poly};
    use std::collections::HashMap;

    // Monomial::degree must not overflow u32 when summing multiple large exponents.
    let m_big = Monomial {
        factors: vec![(1, u32::MAX), (2, u32::MAX)],
    };
    assert_eq!(m_big.degree(), 2 * u64::from(u32::MAX));

    // Poly::eval with e = u32::MAX must complete via O(log e) binary exponentiation.
    let mut p = Poly::zero(8);
    p.add_term(
        Monomial {
            factors: vec![(1, u32::MAX)],
        },
        1,
    );
    let mut env = HashMap::new();
    env.insert(1, 3u128);
    // Mod 256, phi(256) = 128, and 2^32 - 1 === 127 (mod 128).
    // 3^127 * 3 === 3^128 === 1 (mod 256) => 3^127 === 3^-1 === 171 (mod 256).
    let t0 = std::time::Instant::now();
    assert_eq!(p.eval(&env), 171);
    assert!(
        t0.elapsed() < std::time::Duration::from_secs(1),
        "Poly::eval took {:?}; expected O(log e) binary exponentiation",
        t0.elapsed()
    );
}

#[test]
fn aig_sec_rejects_constraints_and_verifies_certificate_and_engine_certifies_false() {
    use informal_engine::Engine;
    use informal_polysec::aig_sec::verify_aig_certificate;
    use std::collections::HashSet;

    // 1. PolySecEngine does not emit an informal_engine::Certificate yet.
    assert!(!informal_polysec::PolySecEngine.capabilities().certifies);

    // 2. AIG with constraints must return FallbackNeeded (never Equivalent or spurious CEX).
    let mut g = Aig::new();
    let a = g.input();
    let b = g.input();
    let c = g.and(a, b);
    g.constraints.push(a);
    let res = check_aig_word_miter(&g, &[c], &[b], &PolySecConfig::default()).unwrap();
    assert!(
        matches!(res.verdict, PolySecVerdict::FallbackNeeded { .. }),
        "constrained AIG must yield FallbackNeeded, got {:?}",
        res.verdict
    );

    // 3. `verify_aig_certificate` accepts valid replay steps and rejects empty/tampered steps.
    let mut g2 = Aig::new();
    let x = g2.input();
    let y = g2.input();
    let xy = g2.and(x, y);
    let yx = g2.raw_and(y, x);
    let res2 = check_aig_word_miter(&g2, &[xy], &[yx], &PolySecConfig::default()).unwrap();
    assert_eq!(res2.verdict, PolySecVerdict::Equivalent);
    let cert = res2.certificate.expect("verified cert");
    assert!(cert.verified);
    let bool_vars: HashSet<u32> = (1..g2.nodes.len() as u32).collect();
    assert!(verify_aig_certificate(
        &g2,
        &[xy],
        &[yx],
        1,
        &bool_vars,
        10_000,
        &cert.steps
    ));
    assert!(
        !verify_aig_certificate(&g2, &[xy], &[yx], 1, &bool_vars, 10_000, &[]),
        "truncated empty rewrite trace must fail certificate replay"
    );
}
