use informal_ir::parse;
use informal_taint::{build_full_two_copy, build_selective_two_copy, TaintSpec};
use std::collections::BTreeSet;

fn demo_model() -> informal_ir::Model {
    // 32-bit untainted counter (state 10) + 4-bit uninit X-source (state 20)
    // feeding 4-bit tainted pipe (state 21) and gated output (node 25).
    let btor = "\
1 sort bitvec 1
2 sort bitvec 4
3 sort bitvec 32
4 zero 3
5 one 3
6 zero 2
7 input 1 en
10 state 3 untainted_cnt_q
11 init 3 10 4
12 add 3 10 5
13 next 3 10 12
20 state 2 x_secret_q
21 state 2 pipe_q
22 init 2 21 6
23 ite 2 7 20 6
24 next 2 21 23
";
    parse(btor).expect("valid btor2")
}

#[test]
fn selective_two_copy_matches_full_two_copy_and_cuts_state_bits() {
    let model = demo_model();
    let spec = TaintSpec::from_uninitialized_states(&model);
    assert_eq!(spec.x_source_states, BTreeSet::from([20]));

    // 1. Observe untainted 32-bit counter (state 10): statically proven safe!
    let safe_slice = build_selective_two_copy(&model, &spec, &[10]).expect("slice");
    assert_eq!(safe_slice.statically_safe_observes, vec![10]);
    assert!(safe_slice.checked_observes.is_empty());
    assert_eq!(safe_slice.report.shared_states, 1);
    assert_eq!(safe_slice.report.tainted_states, 2);
    // 32 of 40 state bits shared -> 80% saved!
    assert!(safe_slice.report.shared_bit_fraction >= 0.79);

    // 2. Observe tainted pipe (state 21): both selective and full 2-copy find depth-1 CEX.
    let leak_slice = build_selective_two_copy(&model, &spec, &[21]).expect("slice");
    let leak_full = build_full_two_copy(&model, &spec, &[21]).expect("full");
    assert_eq!(leak_slice.checked_observes, vec![21]);

    let aig_slice = informal_aig::btor::from_btor2(&leak_slice.model).expect("aig slice");
    let aig_full = informal_aig::btor::from_btor2(&leak_full.model).expect("aig full");
    assert!(
        aig_slice.latches.len() < aig_full.latches.len(),
        "selective miter ({}) must have fewer latches than full 2-copy ({})",
        aig_slice.latches.len(),
        aig_full.latches.len()
    );

    let sat = || Box::new(informal_sat::Mini::default()) as Box<dyn informal_sat::Sat>;
    let trace_slice = informal_bmc::certify::find_unsafe(&aig_slice, 5, &sat, &|| false);
    let trace_full = informal_bmc::certify::find_unsafe(&aig_full, 5, &sat, &|| false);
    assert!(trace_slice.is_ok(), "selective miter must detect leak");
    assert!(trace_full.is_ok(), "full miter must detect leak");
    assert_eq!(
        trace_slice.unwrap().inputs.len(),
        trace_full.unwrap().inputs.len(),
        "selective and full 2-copy must agree on exact shortest leak depth"
    );
}

#[test]
fn array_element_width_is_resolved_not_sort_id() {
    // Sort 1 = bitvec 1, sort 2 = bitvec 8, sort 3 = bitvec 64, sort 4 = array 2 3.
    // The array state's element width is 64 bits (NOT sort ID 3!).
    let btor = "\
1 sort bitvec 1
2 sort bitvec 8
3 sort bitvec 64
4 sort array 2 3
5 state 4 mem
6 state 2 idx
";
    let model = parse(btor).expect("valid btor2");
    let cone = informal_taint::analyze_taint_cone(&model, &TaintSpec::default());
    // 64 (array element width) + 8 (idx) = 72 bits total, not 3 + 8 = 11.
    assert_eq!(cone.report.total_state_bits, 72);
}

#[test]
fn symmetric_secret_init_and_uninit_non_root_equivalence() {
    // `uninit_shared` (state 10) has NO init and is NOT a taint root -> Copy A and Copy B
    // must start equal (`r_A(0) == r_B(0)`), so observing state 10 is safe in BOTH
    // selective and full two-copy miters.
    // `secret_reg` (state 20) HAS an `Op::Init` to 0 AND is listed in `secret_ids` ->
    // its `Op::Init` must be dropped in BOTH Copy A and Copy B symmetrically so
    // `secret_reg` can diverge freely at cycle 0.
    let btor = "\
1 sort bitvec 1
2 sort bitvec 4
3 zero 2
10 state 2 uninit_shared
11 next 2 10 10
20 state 2 secret_reg
21 init 2 20 3
22 next 2 20 20
";
    let model = parse(btor).expect("valid btor2");
    let spec = TaintSpec {
        x_source_states: BTreeSet::new(),
        secret_ids: BTreeSet::from([20]),
    };
    let sat = || Box::new(informal_sat::Mini::default()) as Box<dyn informal_sat::Sat>;

    // 1. Observing uninit non-root state 10: safe in BOTH selective and full two-copy!
    let sel_safe = build_selective_two_copy(&model, &spec, &[10]).expect("sel");
    let full_safe = build_full_two_copy(&model, &spec, &[10]).expect("full");
    assert_eq!(sel_safe.statically_safe_observes, vec![10]);
    let aig_full_safe = informal_aig::btor::from_btor2(&full_safe.model).expect("aig full safe");
    assert!(
        informal_bmc::certify::find_unsafe(&aig_full_safe, 2, &sat, &|| false).is_err(),
        "full two-copy must equate uninitialized non-root states at cycle 0"
    );

    // 2. Observing secret state 20: Copy A must NOT remain pinned to 0 while Copy B is free.
    let sel_sec = build_selective_two_copy(&model, &spec, &[20]).expect("sel sec");
    assert!(
        !sel_sec.btor2.contains("init 2 20 3"),
        "root state init must be dropped symmetrically in Copy A:\n{}",
        sel_sec.btor2
    );
    let aig_sec = informal_aig::btor::from_btor2(&sel_sec.model).expect("aig sec");
    assert!(
        informal_bmc::certify::find_unsafe(&aig_sec, 0, &sat, &|| false).is_ok(),
        "secret root state must be able to diverge at cycle 0"
    );
}

#[test]
fn combinational_secret_root_is_rejected_instead_of_collapsing_copies() {
    use informal_taint::TaintError;

    // Node 6 is a combinational XOR over public inputs 3 and 4.
    // Treating node 6 as a `secret_id` would duplicate `xor 3 4` identically in Copy B,
    // collapsing Copy A == Copy B and silently proving a leak SAFE!
    let btor = "\
1 sort bitvec 4
2 input 1 pub_a
3 input 1 pub_b
4 xor 1 2 3 comb_node
";
    let model = parse(btor).expect("valid btor2");
    let bad_secret = TaintSpec {
        x_source_states: BTreeSet::new(),
        secret_ids: BTreeSet::from([4]),
    };
    assert!(
        matches!(
            build_selective_two_copy(&model, &bad_secret, &[4]),
            Err(TaintError::InvalidRoot { id: 4, .. })
        ),
        "combinational secret_id must return InvalidRoot"
    );
    assert!(
        matches!(
            build_full_two_copy(&model, &bad_secret, &[4]),
            Err(TaintError::InvalidRoot { id: 4, .. })
        ),
        "full two-copy must also reject combinational secret_id"
    );

    // Passing a primary input in `x_source_states` must also be rejected.
    let bad_xsrc = TaintSpec {
        x_source_states: BTreeSet::from([2]),
        secret_ids: BTreeSet::new(),
    };
    assert!(matches!(
        build_selective_two_copy(&model, &bad_xsrc, &[4]),
        Err(TaintError::InvalidRoot { id: 2, .. })
    ));
}
