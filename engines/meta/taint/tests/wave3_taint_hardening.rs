//! Wave 3 adversarial regression tests for `informal-taint` (`NR-7`).

use informal_aig::{neg, Init};
use informal_bmc::certify;
use informal_bmc::ic3::Ic3;
use informal_ir::parse;
use informal_taint::{build_full_two_copy, build_selective_two_copy, TaintSpec};
use std::collections::BTreeSet;

fn mini_sat() -> Box<dyn informal_sat::Sat> {
    Box::new(informal_sat::Mini::default())
}

#[test]
fn nr7_non_root_uninit_state_uses_first_step_tie_and_initializes_ic3() {
    // `secret_reg` (20) is a secret root; `uninit_pipe` (10) is a non-root
    // uninitialized state whose `next` expression mentions `secret_reg` gated
    // by constant 0 (so `uninit_pipe` enters the static taint cone, gets
    // duplicated into Copy B, yet NEVER leaks `secret_reg`).
    let btor = "\
1 sort bitvec 1
2 sort bitvec 4
3 zero 1
4 zero 2
10 state 2 uninit_pipe
20 state 2 secret_reg
21 init 2 20 4
22 next 2 20 20
23 ite 2 3 20 10
24 next 2 10 23
";
    let model = parse(btor).expect("valid btor2");
    let spec = TaintSpec {
        x_source_states: BTreeSet::new(),
        secret_ids: BTreeSet::from([20]),
    };

    for (label, miter) in [
        (
            "selective",
            build_selective_two_copy(&model, &spec, &[10]).expect("selective miter"),
        ),
        (
            "full",
            build_full_two_copy(&model, &spec, &[10]).expect("full miter"),
        ),
    ] {
        assert!(
            miter.btor2.contains("taint_first_step"),
            "{label}: expected lazy taint_first_step latch in miter:\n{}",
            miter.btor2
        );
        let aig = informal_aig::btor::from_btor2(&miter.model).expect("bit-blast miter");
        assert!(
            !aig.latches.iter().any(|l| matches!(l.init, Init::Expr(_))),
            "{label}: miter must not produce Init::Expr latches"
        );
        // Previously `Ic3::new` returned `None` because `taint/src/slice.rs`
        // emitted `Op::Init` (`Init::Expr`) to tie non-root uninit states.
        assert!(
            Ic3::new(&aig, Box::new(mini_sat)).is_some(),
            "{label}: IC3 must accept miter without Init::Expr abort"
        );
        // Build the 1-step inductive invariant `uninit_pipe[i] == uninit_pipe__copy_b[i]`
        // and verify all-time safety via independent Tseitin certification.
        let mut inv = Vec::new();
        for bit in 0..4 {
            let na = format!("uninit_pipe[{bit}]");
            let nb = format!("uninit_pipe__copy_b[{bit}]");
            let la = aig
                .latches
                .iter()
                .find(|l| aig.names.get(&(l.lit >> 1)).map(String::as_str) == Some(na.as_str()))
                .expect("copy A latch")
                .lit;
            let lb = aig
                .latches
                .iter()
                .find(|l| aig.names.get(&(l.lit >> 1)).map(String::as_str) == Some(nb.as_str()))
                .expect("copy B latch")
                .lit;
            inv.push(vec![neg(la), lb]);
            inv.push(vec![la, neg(lb)]);
        }
        certify::check(&aig, &inv, &mini_sat)
            .unwrap_or_else(|e| panic!("{label}: inductive invariant must verify Safe: {e}"));
    }
}

#[test]
fn nr7_non_root_uninit_state_still_catches_depth1_leak_without_spurious_depth0() {
    // Same setup, except `en` (input 5) can enable loading `secret_reg` into `uninit_pipe`.
    // At cycle 0, `taint_first_step` ties `uninit_pipe_A == uninit_pipe_B`, so depth 0 is SAFE;
    // at cycle 1, `en = 1` propagates `secret_A != secret_B`, so depth 1 is UNSAFE.
    let btor = "\
1 sort bitvec 1
2 sort bitvec 4
3 zero 2
5 input 1 en
10 state 2 uninit_pipe
20 state 2 secret_reg
21 init 2 20 3
22 next 2 20 20
23 ite 2 5 20 10
24 next 2 10 23
";
    let model = parse(btor).expect("valid btor2");
    let spec = TaintSpec {
        x_source_states: BTreeSet::new(),
        secret_ids: BTreeSet::from([20]),
    };

    let miter = build_selective_two_copy(&model, &spec, &[10]).expect("selective miter");
    let aig = informal_aig::btor::from_btor2(&miter.model).expect("bit-blast miter");
    assert!(!aig.latches.iter().any(|l| matches!(l.init, Init::Expr(_))));
    assert!(Ic3::new(&aig, Box::new(mini_sat)).is_some());

    assert!(
        certify::find_unsafe(&aig, 0, &mini_sat, &|| false).is_err(),
        "cycle-0 taint_first_step tie must prevent spurious depth-0 CEX"
    );
    assert!(
        certify::find_unsafe(&aig, 1, &mini_sat, &|| false).is_ok(),
        "genuine depth-1 secret leak must still be caught"
    );
}
