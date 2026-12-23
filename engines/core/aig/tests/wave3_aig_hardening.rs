//! Wave 3 adversarial regression tests for `informal-aig` (`NR-10`, `NR-12`, `MC-15`, `INF-M3`).

use informal_aig::{aiger, btor, lit_val, var, Aig, Init, FALSE, TRUE};

#[test]
fn nr10_nextless_states_register_deterministic_synthetic_input_names() {
    let btor_text = "\
1 sort bitvec 1
2 sort bitvec 4
3 sort bitvec 2
4 state 1 flag
5 state 3
6 state 2 bus
7 input 1 clk
8 bad 4
";
    let model = informal_ir::parse(btor_text).expect("valid btor2");
    let g = btor::from_btor2(&model).expect("bit-blast");

    // 1 real input (`clk`) + 1 (`flag`) + 2 (`s5`) + 4 (`bus`) = 8 total inputs.
    assert_eq!(g.inputs.len(), 8);
    let names: Vec<Option<&str>> = g
        .inputs
        .iter()
        .map(|&l| g.names.get(&var(l)).map(String::as_str))
        .collect();
    assert_eq!(
        names,
        vec![
            Some("clk"),
            Some("flag$next_free"),
            Some("s5[0]$next_free"),
            Some("s5[1]$next_free"),
            Some("bus[0]$next_free"),
            Some("bus[1]$next_free"),
            Some("bus[2]$next_free"),
            Some("bus[3]$next_free"),
        ]
    );
}

#[test]
fn nr12_write_ascii_and_binary_automatically_lower_init_expr() {
    let mut g = Aig::new();
    let a = g.input();
    let l = g.latch(Init::Expr(a));
    g.set_next(l, l);
    let bad = g.xor(l, a);
    g.bads.push(bad);

    // Calling write_ascii / write_binary directly (without manual lower_expr_inits)
    // must lower `Init::Expr` instead of silently weakening it to `Init::Free`.
    let aag = aiger::write_ascii(&g);
    let bin = aiger::write_binary(&g);

    for (label, parsed) in [
        ("ascii", aiger::read(aag.as_bytes()).expect("read ascii")),
        ("binary", aiger::read(&bin).expect("read binary")),
    ] {
        assert_eq!(parsed.latches.len(), 2, "{label}: expected init_done latch");
        assert_eq!(
            parsed.constraints.len(),
            1,
            "{label}: expected cycle-0 equality constraint"
        );
        assert!(
            !parsed
                .latches
                .iter()
                .any(|x| matches!(x.init, Init::Expr(_))),
            "{label}: Init::Expr must be lowered"
        );
        // At cycle 0 (`init_done` = 0, which is latch 1), violating `l == a`
        // must falsify the emitted constraint.
        let l0 = parsed.latches[0].lit;
        let init_done = parsed.latches[1].lit;
        let inp = parsed.inputs[0];
        let vals_mismatch = parsed.eval(|lit| lit == inp || (lit != l0 && lit != init_done));
        assert!(
            !lit_val(&vals_mismatch, parsed.constraints[0]),
            "{label}: mismatched l != a at init_done=0 must violate constraint"
        );
        let vals_match = parsed.eval(|lit| lit == inp || lit == l0);
        assert!(
            lit_val(&vals_match, parsed.constraints[0]),
            "{label}: matching l == a at init_done=0 must satisfy constraint"
        );
        // After cycle 0 (`init_done` = 1), the constraint is vacuous even if `l != a`.
        let vals_later = parsed.eval(|lit| lit == inp || lit == init_done);
        assert!(
            lit_val(&vals_later, parsed.constraints[0]),
            "{label}: constraint must relax at init_done=1"
        );
    }
}

#[test]
fn mc15_aiger_preserves_property_symbols_and_does_not_truncate_on_c0() {
    // Notice `c0 env_ok` appears BEFORE `i0 req` and `l0 q`: old `starts_with('c')`
    // prematurely terminated the symbol table at `c0`!
    // Also includes a real bare `c` comment block with a decoy symbol after it.
    let aag = concat!(
        "aag 3 1 1 0 1 1 1 1 1\n",
        "2\n",
        "4 6 0\n",
        "6\n",
        "2\n",
        "1\n",
        "4\n",
        "2\n",
        "6 2 5\n",
        "c0 env_ok\n",
        "i0 req\n",
        "l0 q\n",
        "b0 p_bad\n",
        "j0 p_live\n",
        "f0 fair_ok\n",
        "c\n",
        "i0 ignored_comment_symbol\n",
    );

    let raw = aiger::read_raw(aag.as_bytes()).expect("read_raw");
    assert_eq!(raw.names.get(&1).map(String::as_str), Some("req"));
    assert_eq!(raw.names.get(&2).map(String::as_str), Some("q"));
    assert_eq!(raw.bad_names, vec![Some("p_bad".to_string())]);
    assert_eq!(raw.constraint_names, vec![Some("env_ok".to_string())]);
    assert_eq!(raw.justice_names, vec![Some("p_live".to_string())]);
    assert_eq!(raw.fairness_names, vec![Some("fair_ok".to_string())]);

    // Round-trip through both ASCII and binary AIGER writers.
    let rt_ascii = aiger::read_raw(aiger::write_ascii(&raw).as_bytes()).expect("rt ascii");
    let rt_bin = aiger::read_raw(&aiger::write_binary(&raw)).expect("rt bin");
    for (label, rt) in [("ascii", rt_ascii), ("binary", rt_bin)] {
        assert_eq!(rt.bad_names, raw.bad_names, "{label}: bad_names");
        assert_eq!(
            rt.constraint_names, raw.constraint_names,
            "{label}: constraint_names"
        );
        assert_eq!(
            rt.justice_names, raw.justice_names,
            "{label}: justice_names"
        );
        assert_eq!(
            rt.fairness_names, raw.fairness_names,
            "{label}: fairness_names"
        );
    }
}

#[test]
fn inf_m3_btor2_rejects_sort_width_mismatches_instead_of_truncating() {
    let malformed_cases = [
        (
            "slice_width_mismatch",
            "1 sort bitvec 8\n2 sort bitvec 2\n3 input 1 x\n4 slice 2 3 3 0\n",
        ),
        (
            "concat_width_mismatch",
            "1 sort bitvec 4\n2 sort bitvec 6\n3 input 1 a\n4 input 1 b\n5 concat 2 3 4\n",
        ),
        (
            "init_width_mismatch",
            "1 sort bitvec 8\n2 sort bitvec 4\n3 state 1 s\n4 zero 2\n5 init 1 3 4\n",
        ),
        (
            "next_width_mismatch",
            "1 sort bitvec 8\n2 sort bitvec 4\n3 state 1 s\n4 input 2 i\n5 next 1 3 4\n",
        ),
        (
            "and_operand_width_mismatch",
            "1 sort bitvec 8\n2 sort bitvec 4\n3 input 1 a\n4 input 2 b\n5 and 1 3 4\n",
        ),
        (
            "add_sort_width_mismatch",
            "1 sort bitvec 4\n2 sort bitvec 8\n3 input 1 a\n4 input 1 b\n5 add 2 3 4\n",
        ),
        (
            "eq_operand_width_mismatch",
            "1 sort bitvec 1\n2 sort bitvec 8\n3 sort bitvec 4\n4 input 2 a\n5 input 3 b\n6 eq 1 4 5\n",
        ),
        (
            "ult_result_not_1bit",
            "1 sort bitvec 4\n2 input 1 a\n3 input 1 b\n4 ult 1 2 3\n",
        ),
        (
            "uaddo_operand_width_mismatch",
            "1 sort bitvec 1\n2 sort bitvec 8\n3 sort bitvec 4\n4 input 2 a\n5 input 3 b\n6 uaddo 1 4 5\n",
        ),
        (
            "ite_branch_width_mismatch",
            "1 sort bitvec 1\n2 sort bitvec 8\n3 sort bitvec 4\n4 input 1 c\n5 input 2 a\n6 input 3 b\n7 ite 2 4 5 6\n",
        ),
        (
            "ite_non_bool_cond",
            "1 sort bitvec 4\n2 sort bitvec 8\n3 input 1 c\n4 input 2 a\n5 input 2 b\n6 ite 2 3 4 5\n",
        ),
        (
            "sll_operand_width_mismatch",
            "1 sort bitvec 8\n2 sort bitvec 3\n3 input 1 a\n4 input 2 sh\n5 sll 1 3 4\n",
        ),
    ];

    for (name, btor_text) in malformed_cases {
        let model = informal_ir::parse(btor_text).unwrap_or_else(|e| panic!("{name}: parse: {e}"));
        let res = btor::from_btor2(&model);
        assert!(
            res.is_err(),
            "{name}: malformed Btor2 width mismatch must return Err, got Ok"
        );
    }

    // Sanity: valid slice/concat/init/next/add still succeed.
    let valid = "\
1 sort bitvec 1
2 sort bitvec 4
3 sort bitvec 8
4 input 2 hi
5 input 2 lo
6 concat 3 4 5
7 slice 2 6 3 0
8 state 2 q
9 init 2 8 7
10 add 2 8 5
11 next 2 8 10
12 eq 1 8 4
13 bad 12
";
    let g = btor::from_btor2(&informal_ir::parse(valid).unwrap()).expect("valid btor2");
    assert_eq!(g.bads.len(), 1);
    let _ = (FALSE, TRUE);
}
