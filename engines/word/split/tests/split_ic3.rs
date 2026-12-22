use informal_engine::Verdict;
use informal_split::{solve_split_ic3, SplitConfig};

/// 16-bit coupled pointer/credit FIFO:
/// - Datapath S_d: `wr_ptr` (16b), `rd_ptr` (16b), `cnt` (16b)
/// - Control  S_c: `empty_flag` (1b, init 1)
/// - Interface predicates P_rel: `p_ptr_eq = (wr_ptr == rd_ptr)`,
///   `p_cnt_zero = (cnt == 0)`, `p_cnt_one = (cnt == 1)`.
/// - Property: `empty_flag` must always agree with `(wr_ptr == rd_ptr)`.
///
/// When `inject_bug` is true, `do_pop` forgets to decrement `cnt`, creating a
/// real concrete counterexample at depth 2.
fn fifo_btor2(width: u32, inject_bug: bool) -> String {
    let cnt_next_expr = if inject_bug {
        // Bug: increment on push, never decrement on pop!
        "28 add 1 6 21"
    } else {
        // Correct: cnt + do_push - do_pop
        "28 sub 1 27 22"
    };

    format!(
        "\
1 sort bitvec {width}
2 sort bitvec 1
3 zero 1
4 one 1
5 state 1 wr_ptr
6 state 1 cnt
7 state 1 rd_ptr
8 state 2 empty_flag
9 init 1 5 3
10 init 1 6 3
11 init 1 7 3
12 one 2
13 init 2 8 12
14 input 2 push
15 input 2 pop
16 not 2 8
17 and 2 15 16 do_pop
18 ones 1
19 neq 2 6 18 p_not_full
20 and 2 14 19 do_push
21 ite 1 20 4 3
22 ite 1 17 4 3
23 add 1 5 21
24 add 1 7 22
25 next 1 5 23
26 next 1 7 24
27 add 1 6 21
{cnt_next_expr}
29 next 1 6 28
30 eq 2 5 7 p_ptr_eq
31 eq 2 6 3 p_cnt_zero
32 eq 2 6 4 p_cnt_one
33 and 2 17 32 becoming_empty
34 or 2 8 33 stay_or_empty
35 not 2 20
36 and 2 35 34 empty_next
37 next 2 8 36
38 xor 2 8 30 mismatch
39 bad 38
"
    )
}

#[test]
fn coupled_wide_fifo_proves_safe_via_relational_refinement() {
    let text = fifo_btor2(16, false);
    let model = informal_ir::parse(&text).expect("valid btor2");

    let res = solve_split_ic3(&model, &SplitConfig::default(), informal_sat::best)
        .expect("split-ic3 run");

    assert_eq!(res.verdict, Verdict::Safe);
    assert!(res.report.certified, "abstract proof must be certified");
    assert_eq!(res.report.control_states, 1);
    assert_eq!(res.report.datapath_states, 3);
    assert!(res.report.abstract_latches_initial < res.report.concrete_latches);
    assert!(
        res.report.refinement_rounds >= 1,
        "round 0 should hit a spurious datapath CEX and refine"
    );
    assert!(
        res.report.concretized_states.is_empty(),
        "must close purely via relational predicates without concretizing datapath states: {:?}",
        res.report
    );
    assert!(
        res.report
            .word_invariants
            .iter()
            .any(|w| w.contains("wr_ptr - rd_ptr == cnt")),
        "expected word-level invariant `wr_ptr - rd_ptr == cnt`, got {:?}",
        res.report.word_invariants
    );
}

#[test]
fn buggy_fifo_concretizes_verified_cex() {
    let text = fifo_btor2(16, true);
    let model = informal_ir::parse(&text).expect("valid btor2");

    let res = solve_split_ic3(&model, &SplitConfig::default(), informal_sat::best)
        .expect("split-ic3 run");

    assert!(
        matches!(res.verdict, Verdict::Unsafe { depth: Some(_) }),
        "expected concrete Unsafe verdict, got {:?}",
        res.verdict
    );
    assert!(res.report.certified, "CEX must be replay-verified");
    assert!(res.concrete_trace.is_some());
}

#[test]
fn array_datapath_control_safe_and_axiom_dedup_and_cancel() {
    use informal_engine::RunContext;
    use informal_split::{partition_model, solve_split_ic3_ctx, PartitionConfig, ProvedAxiom};
    use std::collections::HashSet;
    use std::time::Duration;

    // 1. ProvedAxiom Eq/Hash must ignore `reason` so identical axioms deduplicate.
    let mut set = HashSet::new();
    set.insert(ProvedAxiom::AlwaysConst {
        node_id: 10,
        value: true,
        reason: "implied-by-word-inv".into(),
    });
    assert!(set.contains(&ProvedAxiom::AlwaysConst {
        node_id: 10,
        value: true,
        reason: "concrete-inductive".into(),
    }));

    // 2. Array state width resolves `model.width(element)` (64), NOT sort ID (3),
    //    AND array models whose control property is safe prove Safe without failing
    //    eagerly on `from_btor2`!
    let arr_safe = "\
1 sort bitvec 1
2 sort bitvec 8
3 sort bitvec 64
4 sort array 2 3
5 zero 1
6 state 4 mem
7 state 1 flag
8 init 1 7 5
9 next 1 7 7
10 bad 7
";
    let model = informal_ir::parse(arr_safe).expect("valid array btor2");
    let part = partition_model(&model, &PartitionConfig::default());
    assert_eq!(part.state_widths.get(&6).copied(), Some(64));
    let res = solve_split_ic3(&model, &SplitConfig::default(), informal_sat::best)
        .expect("array control-safe model must not fail eagerly");
    assert_eq!(res.verdict, Verdict::Safe);
    assert!(res.report.certified);

    // 3. Parent RunContext cancellation stops `solve_split_ic3_ctx` immediately.
    let ctx = RunContext::new(Duration::from_secs(10));
    ctx.cancel.cancel();
    let res_cancel = solve_split_ic3_ctx(&model, &SplitConfig::default(), informal_sat::best, &ctx)
        .expect("cancelled split-ic3");
    assert!(matches!(res_cancel.verdict, Verdict::Unknown { .. }));
}

#[test]
fn split_engine_certifies_false_and_malformed_init_does_not_panic() {
    use informal_engine::Engine;
    use informal_split::build_control_abstraction;
    use std::collections::BTreeSet;

    // 1. SplitEngine does not emit an informal_engine::Certificate over the concrete model.
    assert!(!informal_split::SplitEngine.capabilities().certifies);

    // 2. Malformed `Op::Init` with missing args must return Err instead of panicking on `args[0]`.
    let malformed = "\
1 sort bitvec 1
2 state 1 s
3 init 1
";
    if let Ok(model) = informal_ir::parse(malformed) {
        let res = build_control_abstraction(&model, &BTreeSet::new(), &[]);
        assert!(
            res.is_err(),
            "malformed empty-args init must return Err, not panic"
        );
    }
}
