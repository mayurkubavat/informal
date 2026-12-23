//! Wave 3 adversarial regression tests for `informal-bmc` (`INF-H3`, `NR-7`, `NR-10`).

use informal_bmc::{prepare_ctx, Bmc, Ic3Engine, KInduction};
use informal_engine::{CheckRequest, Engine, ModelFormat, RunContext, Verdict};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

fn write_tmp_btor(tag: &str, text: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "informal_wave3_bmc_{tag}_{}_{n}.btor2",
        std::process::id()
    ));
    std::fs::write(&path, text).unwrap();
    path
}

#[test]
fn inf_h3_stepped_bmc_finds_cex_before_later_unsat_constraint() {
    // 4-bit counter: cnt(0)=0, cnt'=cnt+1, constraint (cnt < 2), bad (cnt == 1).
    // Frame 0: cnt=0 (constraint OK, bad=0)
    // Frame 1: cnt=1 (constraint OK, bad=1 -> valid depth-1 CEX!)
    // Frame 2: cnt=2 (constraint UNSAT!)
    // Stepped BMC (step=10 and step=65) must NOT let frame 2's UNSAT constraint
    // mask the genuine depth-1 CEX.
    let btor = "\
1 sort bitvec 4
2 sort bitvec 1
3 zero 1
4 one 1
5 constd 1 2
6 state 1 cnt
7 init 1 6 3
8 add 1 6 4
9 next 1 6 8
10 ult 2 6 5
11 constraint 10
12 eq 2 6 4
13 bad 12
";
    let path = write_tmp_btor("inf_h3_depth1", btor);
    let req = CheckRequest::new(path.clone(), ModelFormat::Btor2, Duration::from_secs(10));

    for step in [10, 65] {
        let bmc = Bmc {
            max_depth: Some(10),
            step,
        };
        let res = bmc.check(&req, &RunContext::new(req.timeout)).unwrap();
        assert_eq!(
            res.verdict,
            Verdict::Unsafe { depth: Some(1) },
            "step={step} must find depth-1 CEX despite UNSAT constraint at frame 2"
        );
        assert!(res.certificate.is_some(), "step={step} must certify trace");
        assert!(res.witness.is_some(), "step={step} must emit witness");
    }
    let _ = std::fs::remove_file(&path);
}

#[test]
fn inf_h3_stepped_bmc_multi_batch_and_dead_end_constraints() {
    // Multi-batch CEX: step=2, constraint (cnt < 4), bad (cnt == 3) -> found in batch 2 at depth 3.
    let multi = "\
1 sort bitvec 4
2 sort bitvec 1
3 zero 1
4 one 1
5 constd 1 4
6 constd 1 3
7 state 1 cnt
8 init 1 7 3
9 add 1 7 4
10 next 1 7 9
11 ult 2 7 5
12 constraint 11
13 eq 2 7 6
14 bad 13
";
    let p_multi = write_tmp_btor("inf_h3_multi", multi);
    let req = CheckRequest::new(p_multi.clone(), ModelFormat::Btor2, Duration::from_secs(10));
    let res = Bmc {
        max_depth: Some(10),
        step: 2,
    }
    .check(&req, &RunContext::new(req.timeout))
    .unwrap();
    assert_eq!(res.verdict, Verdict::Unsafe { depth: Some(3) });
    assert!(res.certificate.is_some());
    let _ = std::fs::remove_file(&p_multi);

    // Dead-end constraints with unbounded BMC: constraint (cnt < 2), bad (cnt == 5).
    // Must terminate quickly with Unknown instead of spinning until timeout.
    let dead = "\
1 sort bitvec 4
2 sort bitvec 1
3 zero 1
4 one 1
5 constd 1 2
6 constd 1 5
7 state 1 cnt
8 init 1 7 3
9 add 1 7 4
10 next 1 7 9
11 ult 2 7 5
12 constraint 11
13 eq 2 7 6
14 bad 13
";
    let p_dead = write_tmp_btor("inf_h3_dead", dead);
    let req_dead = CheckRequest::new(p_dead.clone(), ModelFormat::Btor2, Duration::from_secs(10));
    let res_dead = Bmc {
        max_depth: None,
        step: 10,
    }
    .check(&req_dead, &RunContext::new(req_dead.timeout))
    .unwrap();
    assert!(
        matches!(res_dead.verdict, Verdict::Unknown { .. }),
        "dead-end constrained model must yield Unknown, got {:?}",
        res_dead.verdict
    );
    assert!(
        res_dead.wall_ms < 2_000,
        "dead-end constrained BMC should stop promptly, took {} ms",
        res_dead.wall_ms
    );
    let _ = std::fs::remove_file(&p_dead);
}

#[test]
fn nr7_prep_lowers_init_expr_for_ic3_kind_and_bmc() {
    // 1. Safe model with symbolic `Init::Expr`: `y` starts equal to uninit `x`,
    //    both hold their value, and `bad = (x != y)`.
    let safe_btor = "\
1 sort bitvec 4
2 sort bitvec 1
3 state 1 x
4 state 1 y
5 init 1 4 3
6 next 1 3 3
7 next 1 4 4
8 neq 2 3 4
9 bad 8
";
    let p_safe = write_tmp_btor("nr7_safe", safe_btor);
    let req_safe = CheckRequest::new(p_safe.clone(), ModelFormat::Btor2, Duration::from_secs(10));
    let ctx = RunContext::new(req_safe.timeout);
    let prep = prepare_ctx(&req_safe, &ctx).expect("prepare_ctx must lower Init::Expr");
    assert!(prep.lowered_expr_inits);
    assert!(
        !prep
            .latches
            .iter()
            .any(|l| matches!(l.init, informal_aig::Init::Expr(_))),
        "prepared AIG must contain no Init::Expr latches"
    );

    let r_ic3 = Ic3Engine { mini: true }.check(&req_safe, &ctx).unwrap();
    assert_eq!(
        r_ic3.verdict,
        Verdict::Safe,
        "Ic3Engine must prove symbolic Init::Expr model Safe: {r_ic3:?}"
    );
    assert!(
        r_ic3.certificate.is_some(),
        "projected x == y invariant should certify directly against original model"
    );

    let r_kind = KInduction { max_depth: None }
        .check(&req_safe, &ctx)
        .unwrap();
    assert_eq!(r_kind.verdict, Verdict::Safe);
    let _ = std::fs::remove_file(&p_safe);

    // 2. Unsafe model with symbolic `Init::Expr`: `y(0) = x(0)` (safe at depth 0),
    //    `x' = x`, `y' = ~y` (unsafe at depth 1).
    let unsafe_btor = "\
1 sort bitvec 4
2 sort bitvec 1
3 state 1 x
4 state 1 y
5 init 1 4 3
6 next 1 3 3
7 not 1 4
8 next 1 4 7
9 neq 2 3 4
10 bad 9
";
    let p_unsafe = write_tmp_btor("nr7_unsafe", unsafe_btor);
    let req_unsafe = CheckRequest::new(
        p_unsafe.clone(),
        ModelFormat::Btor2,
        Duration::from_secs(10),
    );
    let r_bmc = Bmc {
        max_depth: Some(5),
        step: 1,
    }
    .check(&req_unsafe, &RunContext::new(req_unsafe.timeout))
    .unwrap();
    assert_eq!(r_bmc.verdict, Verdict::Unsafe { depth: Some(1) });
    assert!(r_bmc.certificate.is_some());

    let r_ic3_u = Ic3Engine { mini: true }
        .check(&req_unsafe, &RunContext::new(req_unsafe.timeout))
        .unwrap();
    assert_eq!(r_ic3_u.verdict, Verdict::Unsafe { depth: Some(1) });
    assert!(r_ic3_u.certificate.is_some());
    let _ = std::fs::remove_file(&p_unsafe);
}

#[test]
fn nr10_bmc_named_witness_emits_free_next_state_inputs() {
    // State `free_q` starts at 0 and has NO `next` line, so it can become 1 at cycle 1.
    let btor = "\
1 sort bitvec 1
2 zero 1
3 state 1 free_q
4 init 1 3 2
5 bad 3
";
    let path = write_tmp_btor("nr10_free_next", btor);
    let req = CheckRequest::new(path.clone(), ModelFormat::Btor2, Duration::from_secs(10));
    let res = Bmc {
        max_depth: Some(4),
        step: 1,
    }
    .check(&req, &RunContext::new(req.timeout))
    .unwrap();
    assert_eq!(res.verdict, Verdict::Unsafe { depth: Some(1) });
    let wit = res.witness.expect("expected informalw 1 named witness");
    assert!(
        wit.contains("free_q$next_free=1"),
        "expected synthetic free-next input in named witness, got:\n{wit}"
    );
    let _ = std::fs::remove_file(&path);
}
