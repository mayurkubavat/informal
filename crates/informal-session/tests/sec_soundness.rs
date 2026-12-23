//! Adversarial soundness regression tests for `check_sec` (`SEC`, `LEC`,
//! `CareSet`/`DualRail` 4-state miters, `PolySEC` gating, and `-mutants` half-cycle).

use informal_session::nextgen::try_polysec_equiv_until;
use informal_session::sec::{
    prove_sec, run_mutant_batch_with_options, setup_sec, MutantBatchEntry, MutantBatchOptions,
    MutantBatchSpec, SecSetup, SecStatus, SecXMode,
};
use informal_session::Session;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

fn temp_dir(tag: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "informal-sec-soundness-{tag}-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn new_session(dir: &std::path::Path) -> Session {
    let mut s = Session::new(informal_bmc::engines(), dir.join("work"));
    s.time_limit = Duration::from_secs(20);
    s
}

#[test]
fn bug2_uninit_assume_does_not_vacuously_prove_careset_or_dualrail() {
    let dir = temp_dir("vacuous-x-assume");
    let spec_sv = dir.join("spec.sv");
    let imp_sv = dir.join("imp.sv");
    std::fs::write(
        &spec_sv,
        r#"
module top (
  input  logic clk,
  input  logic d,
  output logic y
);
  logic r; // intentionally uninitialized!
  always_ff @(posedge clk) r <= d;
  assign y = 1'b1;
endmodule
"#,
    )
    .unwrap();
    std::fs::write(
        &imp_sv,
        r#"
module top (
  input  logic clk,
  input  logic d,
  output logic y
);
  logic r;
  always_ff @(posedge clk) r <= d;
  assign y = 1'b0;
endmodule
"#,
    )
    .unwrap();

    for mode in [SecXMode::CareSet, SecXMode::DualRail] {
        let mut s = new_session(&dir.join(mode.as_str()));
        let setup = SecSetup {
            spec_files: vec![spec_sv.clone()],
            imp_files: vec![imp_sv.clone()],
            clock: Some("clk".into()),
            x_mode: mode,
            assumptions: vec!["r == 1'b1".into()],
            ..Default::default()
        };
        setup_sec(&mut s, setup).expect("setup_sec");
        prove_sec(&mut s, None, Some(Duration::from_secs(20))).expect("prove_sec");
        assert_eq!(s.sec.checks.len(), 1);
        assert!(
            matches!(s.sec.checks[0].status, SecStatus::Cex { .. }),
            "y=1'b1 vs y=1'b0 with assume (r == 1'b1) over uninit r MUST NOT be vacuously Proven under {mode:?}, got {:?}",
            s.sec.checks[0]
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bug3_dualrail_eq_with_x_and_div_mod_by_zero_are_not_proven() {
    let dir = temp_dir("dualrail-eq-div0");

    // 1. IEEE 1800-2023 §11.4.5: `(2'b00 == 2'b0x)` evaluates to `1'bx`, NOT `1'b0`
    // (whereas `2'b00 == 2'b1x` has a known bit-1 mismatch and evaluates to known `1'b0`).
    let spec_eq = dir.join("spec_eq.sv");
    let imp_eq = dir.join("imp_eq.sv");
    std::fs::write(
        &spec_eq,
        r#"
module eq_x (
  input  logic [1:0] a,
  output logic       y
);
  logic [1:0] rhs;
  assign rhs = 2'b0x;
  assign y = (2'b00 == rhs) | (a[0] & 1'b0);
endmodule
"#,
    )
    .unwrap();
    std::fs::write(
        &imp_eq,
        r#"
module eq_x (
  input  logic [1:0] a,
  output logic       y
);
  assign y = 1'b0 | (a[0] & 1'b0);
endmodule
"#,
    )
    .unwrap();
    {
        let mut s = new_session(&dir.join("eq"));
        let setup = SecSetup {
            spec_files: vec![spec_eq],
            imp_files: vec![imp_eq],
            x_mode: SecXMode::DualRail,
            ..Default::default()
        };
        setup_sec(&mut s, setup).expect("setup eq");
        prove_sec(&mut s, None, Some(Duration::from_secs(20))).expect("prove eq");
        assert!(
            matches!(s.sec.checks[0].status, SecStatus::Cex { .. }),
            "(2'b00 == 2'b0x) vs 1'b0 must fail strict dual_rail, got {:?}",
            s.sec.checks[0]
        );
    }

    // 2. IEEE 1800-2023 §11.4.3: `a / 8'd0` and `a % 8'd0` evaluate to `8'hxx`, NOT `8'hff` / `a`.
    let spec_div = dir.join("spec_div.sv");
    let imp_div = dir.join("imp_div.sv");
    std::fs::write(
        &spec_div,
        r#"
module div_zero (
  input  logic [7:0] a,
  output logic [7:0] q,
  output logic [7:0] r
);
  assign q = a / 8'd0;
  assign r = a % 8'd0;
endmodule
"#,
    )
    .unwrap();
    std::fs::write(
        &imp_div,
        r#"
module div_zero (
  input  logic [7:0] a,
  output logic [7:0] q,
  output logic [7:0] r
);
  assign q = 8'hff;
  assign r = a;
endmodule
"#,
    )
    .unwrap();
    {
        let mut s = new_session(&dir.join("div"));
        let setup = SecSetup {
            spec_files: vec![spec_div],
            imp_files: vec![imp_div],
            x_mode: SecXMode::DualRail,
            ..Default::default()
        };
        setup_sec(&mut s, setup).expect("setup div");
        prove_sec(&mut s, None, Some(Duration::from_secs(20))).expect("prove div");
        assert_eq!(s.sec.checks.len(), 2);
        for chk in &s.sec.checks {
            assert!(
                matches!(chk.status, SecStatus::Cex { .. }),
                "div/mod by zero vs known constant must fail strict dual_rail: {chk:?}"
            );
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bug4_lec_and_mutants_catch_paired_keypoint_init_mismatch() {
    let dir = temp_dir("lec-init-mismatch");
    let spec_sv = dir.join("spec.sv");
    let imp_sv = dir.join("imp.sv");
    let imp_uninit_sv = dir.join("imp_uninit.sv");

    std::fs::write(
        &spec_sv,
        r#"
module toggler (
  input  logic clk,
  output logic y
);
  logic q = 1'b0;
  always_ff @(posedge clk) q <= ~q;
  assign y = q;
endmodule
"#,
    )
    .unwrap();
    std::fs::write(
        &imp_sv,
        r#"
module toggler (
  input  logic clk,
  output logic y
);
  logic q = 1'b1;
  always_ff @(posedge clk) q <= ~q;
  assign y = q;
endmodule
"#,
    )
    .unwrap();
    std::fs::write(
        &imp_uninit_sv,
        r#"
module toggler (
  input  logic clk,
  output logic y
);
  logic q;
  always_ff @(posedge clk) q <= ~q;
  assign y = q;
endmodule
"#,
    )
    .unwrap();

    // 1. `check_sec -lec` with `q = 1'b0` vs `q = 1'b1` MUST NOT prove all checks!
    {
        let mut s = new_session(&dir.join("lec_0_vs_1"));
        let setup = SecSetup {
            spec_files: vec![spec_sv.clone()],
            imp_files: vec![imp_sv.clone()],
            clock: Some("clk".into()),
            lec: true,
            ..Default::default()
        };
        setup_sec(&mut s, setup).expect("setup lec");
        prove_sec(&mut s, None, Some(Duration::from_secs(20))).expect("prove lec");
        let init_chk = s
            .sec
            .checks
            .iter()
            .find(|c| c.name == "lec_init_q")
            .expect("must emit lec_init_q target");
        assert!(
            matches!(init_chk.status, SecStatus::Cex { .. }),
            "lec_init_q must fail for q=0 vs q=1, got {init_chk:?}"
        );
    }

    // 2. `check_sec -lec` with one-sided init (`q = 1'b0` vs uninit `q`) MUST NOT prove!
    {
        let mut s = new_session(&dir.join("lec_one_sided"));
        let setup = SecSetup {
            spec_files: vec![spec_sv.clone()],
            imp_files: vec![imp_uninit_sv],
            clock: Some("clk".into()),
            lec: true,
            ..Default::default()
        };
        setup_sec(&mut s, setup).expect("setup lec one-sided");
        prove_sec(&mut s, None, Some(Duration::from_secs(20))).expect("prove lec one-sided");
        assert!(
            !s.sec.checks.iter().all(|c| c.status == SecStatus::Proven),
            "one-sided keypoint init must NOT prove all LEC checks: {:?}",
            s.sec.checks
        );
    }

    // 3. `check_sec -mutants` (both lec_only and full 2-tier) MUST NOT classify as eq_lec_strict!
    let batch_spec = MutantBatchSpec {
        top_module: "toggler".into(),
        spec_file: spec_sv.display().to_string(),
        clock: Some("clk".into()),
        reset_expr: None,
        assumes: Vec::new(),
        lec_first: true,
        trim_ratio: 0.2,
        time_limit_secs: Some(20),
        mutants: vec![MutantBatchEntry {
            id: 1,
            imp_file: imp_sv.display().to_string(),
            operator: Some("init_flip".into()),
        }],
    };
    {
        let mut s = new_session(&dir.join("mut_lec_only"));
        let rep = run_mutant_batch_with_options(
            &mut s,
            &batch_spec,
            &MutantBatchOptions {
                lec_only: true,
                ..Default::default()
            },
        )
        .expect("mutants lec_only");
        assert_eq!(rep.eq_lec_strict, 0);
        assert_eq!(rep.results[0].verdict, "undetermined");
    }
    {
        let mut s = new_session(&dir.join("mut_full"));
        let rep =
            run_mutant_batch_with_options(&mut s, &batch_spec, &MutantBatchOptions::default())
                .expect("mutants full");
        assert_eq!(rep.eq_lec_strict, 0);
        assert_eq!(rep.results[0].verdict, "non_equiv_cex");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bug8_polysec_fast_path_respects_engine_filter_certs_and_stop() {
    let dir = temp_dir("polysec-gating");
    let spec_sv = dir.join("spec.sv");
    let imp_sv = dir.join("imp.sv");
    std::fs::write(
        &spec_sv,
        r#"
module add_pair (
  input  logic [7:0] a,
  input  logic [7:0] b,
  output logic [7:0] y
);
  assign y = a + b;
endmodule
"#,
    )
    .unwrap();
    std::fs::write(
        &imp_sv,
        r#"
module add_pair (
  input  logic [7:0] a,
  input  logic [7:0] b,
  output logic [7:0] y
);
  assign y = b + a;
endmodule
"#,
    )
    .unwrap();

    // 1. Explicit engine filter excluding `polysec` must NOT use `polysec`.
    {
        let mut s = new_session(&dir.join("filter"));
        s.engine_filter = vec!["informal-ic3".into()];
        let setup = SecSetup {
            spec_files: vec![spec_sv.clone()],
            imp_files: vec![imp_sv.clone()],
            lec: true,
            ..Default::default()
        };
        setup_sec(&mut s, setup).expect("setup");
        prove_sec(&mut s, None, Some(Duration::from_secs(20))).expect("prove");
        assert_eq!(s.sec.checks[0].status, SecStatus::Proven);
        assert_eq!(s.sec.checks[0].engine.as_deref(), Some("informal-ic3"));
    }

    // 2. When `s.certificates` is enabled, `polysec` fast path must be bypassed so a cert is written.
    {
        let cert_dir = dir.join("certs");
        let mut s = new_session(&dir.join("certs_work"));
        s.certificates = Some(cert_dir.clone());
        let setup = SecSetup {
            spec_files: vec![spec_sv],
            imp_files: vec![imp_sv],
            lec: true,
            ..Default::default()
        };
        setup_sec(&mut s, setup).expect("setup");
        prove_sec(&mut s, None, Some(Duration::from_secs(20))).expect("prove");
        assert_eq!(s.sec.checks[0].status, SecStatus::Proven);
        assert_ne!(s.sec.checks[0].engine.as_deref(), Some("polysec"));
        let cert_files: Vec<_> = std::fs::read_dir(&cert_dir)
            .expect("cert dir created")
            .filter_map(Result::ok)
            .collect();
        assert!(
            !cert_files.is_empty(),
            "certificate files must be written when s.certificates is Some"
        );
    }

    // 3. `try_polysec_equiv_until` honors cancellation immediately.
    let btor = "\
1 sort bitvec 8
2 sort bitvec 1
3 input 1 a
4 input 1 b
5 add 1 3 4
6 add 1 4 3
7 neq 2 5 6
8 bad 7
";
    assert_eq!(try_polysec_equiv_until(btor, &|| true), None);
    assert_eq!(try_polysec_equiv_until(btor, &|| false), Some(true));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bug9_mutant_batch_propagates_half_cycle_for_icg_clock_gated_mutant() {
    let dir = temp_dir("mutants-half-cycle");
    let spec_sv = dir.join("ungated.sv");
    let imp_icg_sv = dir.join("icg_ok.sv");

    std::fs::write(
        &spec_sv,
        r#"
module reg_bank (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       en,
  input  logic [3:0] din,
  output logic [3:0] dout
);
  logic       en_q;
  logic [3:0] acc_q;
  always_ff @(posedge clk) begin
    if (!rst_n) begin
      en_q  <= 1'b0;
      acc_q <= 4'd0;
    end else begin
      en_q  <= en;
      if (en_q)
        acc_q <= acc_q + din;
    end
  end
  assign dout = acc_q;
endmodule
"#,
    )
    .unwrap();
    std::fs::write(
        &imp_icg_sv,
        r#"
module reg_bank (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       en,
  input  logic [3:0] din,
  output logic [3:0] dout
);
  logic       en_q;
  logic       en_l;
  logic       gclk;
  logic [3:0] acc_q;

  always_ff @(posedge clk) begin
    if (!rst_n) en_q <= 1'b0;
    else        en_q <= en;
  end

  wire en_eff = en_q || !rst_n;
  always_latch if (!clk) en_l <= en_eff;
  assign gclk = clk & en_l;

  always_ff @(posedge gclk) begin
    if (!rst_n)
      acc_q <= 4'd0;
    else
      acc_q <= acc_q + din;
  end
  assign dout = acc_q;
endmodule
"#,
    )
    .unwrap();

    let batch_spec = MutantBatchSpec {
        top_module: "reg_bank".into(),
        spec_file: spec_sv.display().to_string(),
        clock: Some("clk".into()),
        reset_expr: Some("!rst_n".into()),
        assumes: Vec::new(),
        lec_first: false,
        trim_ratio: 0.2,
        time_limit_secs: Some(30),
        mutants: vec![MutantBatchEntry {
            id: 7,
            imp_file: imp_icg_sv.display().to_string(),
            operator: Some("icg_clock_gate".into()),
        }],
    };
    let mut s = new_session(&dir.join("work"));
    s.engine_filter = vec!["informal-ic3".into()];
    let rep = run_mutant_batch_with_options(&mut s, &batch_spec, &MutantBatchOptions::default())
        .expect("mutants half-cycle ICG");
    assert_eq!(
        rep.results[0].verdict, "eq_sec_strict",
        "equivalent latch-ICG mutant must prove eq_sec_strict when half_cycle is propagated: {rep:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unsafe_winner_without_witness_recovers_trace_certificate_via_bmc_rerun() {
    use informal_engine::{
        Capabilities, Certificate, CheckRequest, Engine, EngineDomain, EngineKind, EngineResult,
        ModelFormat, RunContext, Verdict,
    };
    use std::sync::Arc;

    // Mimics `informal-wbmc`: returns Verdict::Unsafe with `witness: None, certificate: None`.
    struct WbmcLikeNoWitness;
    impl Engine for WbmcLikeNoWitness {
        fn name(&self) -> &str {
            "wbmc-no-witness"
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                formats: vec![ModelFormat::Btor2],
                finds_bugs: true,
                domain: EngineDomain::WordLevel,
                kind: EngineKind::Bmc,
                ..Default::default()
            }
        }
        fn check(&self, _req: &CheckRequest, _ctx: &RunContext) -> anyhow::Result<EngineResult> {
            Ok(EngineResult {
                engine: self.name().into(),
                verdict: Verdict::Unsafe { depth: Some(2) },
                wall_ms: 1,
                witness: None,
                certificate: None,
            })
        }
    }

    let dir = temp_dir("wbmc-cert-recover");
    let sv = dir.join("buggy.sv");
    std::fs::write(
        &sv,
        r#"
module buggy (
  input  logic clk,
  input  logic rst_n,
  input  logic trigger,
  output logic err
);
  always_ff @(posedge clk) begin
    if (!rst_n) err <= 1'b0;
    else        err <= trigger;
  end
  a_no_err: assert property (@(posedge clk) disable iff (!rst_n) !err);
endmodule
"#,
    )
    .unwrap();

    let mut s = Session::new(vec![Arc::new(WbmcLikeNoWitness)], dir.join("work"));
    s.time_limit = Duration::from_secs(20);
    s.design.files.push(sv);
    s.elaborate(Some("buggy".into())).expect("elaborate");
    s.clocks.push(informal_session::session::Clock {
        signal: "clk".into(),
        edge: "posedge",
        factor: 1,
        phase: 0,
    });
    s.reset = Some("!rst_n".into());
    s.prove(&[0]).expect("prove");

    let prop = &s.props[0];
    assert_eq!(prop.status.word(), "cex", "got {:?}", prop.status);
    assert!(prop.trace.is_some(), "VCD trace must be replayed");
    assert!(
        matches!(prop.certificate, Some(Certificate::Trace { .. })),
        "trace_bmc fallback must populate prop.certificate with verified Certificate::Trace, got {:?}",
        prop.certificate
    );

    let _ = std::fs::remove_dir_all(&dir);
}
