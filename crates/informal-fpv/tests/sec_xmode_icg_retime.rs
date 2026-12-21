//! Integration tests for Sequential Equivalence Checking (SEC): RTL X-as-don't-care
//! (`care_set`) vs strict 4-state (`dual_rail`), latch-based ICG clock-gating
//! equivalence, and per-output pipeline retiming latency mapping.

mod common;

use common::{core_engines, verify_certifaiger_dir};
use informal_fpv::sec::SecStatus;
use informal_fpv::{Flavor, Session, Shell};
use std::path::PathBuf;

fn temp_dir(tag: &str) -> PathBuf {
    common::temp_dir("informal-sec-xmode", tag)
}

#[test]
fn sec_x_careset_vs_strict_dualrail_bounded_ic3_miter_and_certifaiger() {
    let Some(eng) = core_engines() else { return };
    let dir = temp_dir("sec_x_dualrail");

    // Case A: `spec` outputs `4'hx` when `sel == 1`, `imp_refined` refines that don't-care to `4'hA`.
    // -> PASSES `care_set` (RTL X-as-don't-care), FAILS `dual_rail` (strict 4-state dual-rail)!
    let spec_comb = dir.join("spec_comb.sv");
    std::fs::write(
        &spec_comb,
        r#"
module x_alu (
  input  logic       sel,
  input  logic [3:0] a,
  output logic [3:0] y
);
  assign y = sel ? 4'hx : a;
endmodule
"#,
    )
    .unwrap();

    let imp_refined = dir.join("imp_refined.sv");
    std::fs::write(
        &imp_refined,
        r#"
module x_alu (
  input  logic       sel,
  input  logic [3:0] a,
  output logic [3:0] y
);
  assign y = sel ? 4'hA : a;
endmodule
"#,
    )
    .unwrap();

    // Case B: `imp_same_x` preserves `'x` in the exact same branch and refactors known cone `~(~a)`.
    // -> PASSES BOTH `care_set` AND `dual_rail`!
    let imp_same_x = dir.join("imp_same_x.sv");
    std::fs::write(
        &imp_same_x,
        r#"
module x_alu (
  input  logic       sel,
  input  logic [3:0] a,
  output logic [3:0] y
);
  assign y = sel ? 4'hx : (~(~a));
endmodule
"#,
    )
    .unwrap();

    // Case C: `imp_inject_x` injects `'x` when `sel == 0` where `spec` is KNOWN!
    // -> FAILS BOTH `care_set` AND `dual_rail`!
    let imp_inject_x = dir.join("imp_inject_x.sv");
    std::fs::write(
        &imp_inject_x,
        r#"
module x_alu (
  input  logic       sel,
  input  logic [3:0] a,
  output logic [3:0] y
);
  assign y = sel ? 4'hA : 4'hx;
endmodule
"#,
    )
    .unwrap();

    // 1. Case A under `care_set`: PROVEN + Certifaiger witness!
    let cdir_cs = dir.join("certs_care_set");
    let mut s_cs = Session::new(eng.clone(), dir.join("work_cs"));
    s_cs.certificates = Some(cdir_cs.clone());
    let sh_cs = Shell::new(s_cs, Flavor::Jg);
    sh_cs
        .eval(&format!(
            "set_engines informal-ic3; set_prove_time_limit 20s\n\
             check_sec -setup -x_mode care_set -spec {{{}}} -imp {{{}}} -prove",
            spec_comb.display(),
            imp_refined.display()
        ))
        .unwrap();
    assert_eq!(
        sh_cs.session.borrow().sec.checks[0].status,
        SecStatus::Proven
    );
    assert!(verify_certifaiger_dir(&cdir_cs) >= 1);

    // 2. Case A under `dual_rail`: CEX + side-by-side VCD replay + `why_cex` slice!
    let sh_dr_a = Shell::new(Session::new(eng.clone(), dir.join("work_dr_a")), Flavor::Jg);
    sh_dr_a
        .eval(&format!(
            "set_engines informal-bmc; set_prove_time_limit 20s\n\
             check_sec -setup -x_mode dual_rail -spec {{{}}} -imp {{{}}} -prove",
            spec_comb.display(),
            imp_refined.display()
        ))
        .unwrap();
    {
        let sess = sh_dr_a.session.borrow();
        assert!(
            matches!(sess.sec.checks[0].status, SecStatus::Cex { .. }),
            "refining 'x to 4'hA must fail strict dual_rail: {:?}",
            sess.sec.checks[0]
        );
        let vcd = std::fs::read_to_string(sess.sec.checks[0].trace.as_ref().unwrap()).unwrap();
        assert!(vcd.contains("$scope module shared $end"));
        assert!(vcd.contains("$scope module spec $end"));
        assert!(vcd.contains("$scope module imp $end"));
    }
    let slice_json = sh_dr_a.eval("why_cex -json sec_out_y").unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&slice_json).unwrap();
    assert_eq!(parsed["status"], "cex");

    // 3. Case B: PASSES BOTH `care_set` AND `dual_rail` (and emits Certifaiger witnesses)!
    let cdir_b_cs = dir.join("certs_b_care_set");
    let mut s_b_cs = Session::new(eng.clone(), dir.join("work_b_cs"));
    s_b_cs.certificates = Some(cdir_b_cs.clone());
    let sh_b_cs = Shell::new(s_b_cs, Flavor::Jg);
    sh_b_cs
        .eval(&format!(
            "set_engines informal-ic3; set_prove_time_limit 20s\n\
             check_sec -setup -x_mode care_set -spec {{{}}} -imp {{{}}} -prove",
            spec_comb.display(),
            imp_same_x.display()
        ))
        .unwrap();
    assert_eq!(
        sh_b_cs.session.borrow().sec.checks[0].status,
        SecStatus::Proven
    );
    assert!(verify_certifaiger_dir(&cdir_b_cs) >= 1);

    let cdir_b_dr = dir.join("certs_b_dual_rail");
    let mut s_b_dr = Session::new(eng.clone(), dir.join("work_b_dr"));
    s_b_dr.certificates = Some(cdir_b_dr.clone());
    let sh_b_dr = Shell::new(s_b_dr, Flavor::Jg);
    sh_b_dr
        .eval(&format!(
            "set_engines informal-ic3; set_prove_time_limit 20s\n\
             check_sec -setup -x_mode dual_rail -spec {{{}}} -imp {{{}}} -prove",
            spec_comb.display(),
            imp_same_x.display()
        ))
        .unwrap();
    assert_eq!(
        sh_b_dr.session.borrow().sec.checks[0].status,
        SecStatus::Proven
    );
    assert!(verify_certifaiger_dir(&cdir_b_dr) >= 1);

    // 4. Case C: injecting X where spec is known FAILS BOTH `care_set` and `dual_rail`!
    let sh_c = Shell::new(Session::new(eng.clone(), dir.join("work_c")), Flavor::Jg);
    for mode in ["care_set", "dual_rail"] {
        sh_c.eval(&format!(
            "check_sec -setup -x_mode {mode} -spec {{{}}} -imp {{{}}} -prove",
            spec_comb.display(),
            imp_inject_x.display()
        ))
        .unwrap();
        assert!(
            matches!(
                sh_c.session.borrow().sec.checks[0].status,
                SecStatus::Cex { .. }
            ),
            "imp injecting X on known spec output must fail {mode}"
        );
    }

    // 5. Sequential uninitialized data flop behind reset-cleared valid bit:
    //    Clean imp passes BOTH `care_set` and `dual_rail` via IC3/PDR + Certifaiger;
    //    buggy imp omitting valid gating leaks uninitialized X and fails BOTH!
    let seq_spec = dir.join("seq_spec.sv");
    std::fs::write(
        &seq_spec,
        r#"
module seq_valid_data (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       we,
  input  logic [7:0] din,
  output logic [7:0] dout
);
  logic       valid_q;
  logic [7:0] data_q; // intentionally uninitialized at power-on!
  always_ff @(posedge clk) begin
    if (!rst_n)
      valid_q <= 1'b0;
    else if (we) begin
      valid_q <= 1'b1;
      data_q  <= din;
    end
  end
  assign dout = valid_q ? data_q : 8'h00;
endmodule
"#,
    )
    .unwrap();
    let seq_imp_ok = dir.join("seq_imp_ok.sv");
    std::fs::write(
        &seq_imp_ok,
        r#"
module seq_valid_data (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       we,
  input  logic [7:0] din,
  output logic [7:0] dout
);
  logic       valid_q;
  logic [7:0] data_q;
  always_ff @(posedge clk) begin
    if (!rst_n)
      valid_q <= 1'b0;
    else if (we) begin
      valid_q <= 1'b1;
      data_q  <= ~(~din);
    end
  end
  assign dout = valid_q ? data_q : 8'h00;
endmodule
"#,
    )
    .unwrap();
    let seq_imp_leak = dir.join("seq_imp_leak.sv");
    std::fs::write(
        &seq_imp_leak,
        r#"
module seq_valid_data (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       we,
  input  logic [7:0] din,
  output logic [7:0] dout
);
  logic       valid_q;
  logic [7:0] data_q;
  always_ff @(posedge clk) begin
    if (!rst_n)
      valid_q <= 1'b0;
    else if (we) begin
      valid_q <= 1'b1;
      data_q  <= din;
    end
  end
  // Bug: omits valid_q gate, leaking uninitialized X on cycle 1 after reset!
  assign dout = data_q;
endmodule
"#,
    )
    .unwrap();

    for mode in ["care_set", "dual_rail"] {
        let cdir_seq = dir.join(format!("certs_seq_{mode}"));
        let mut s_seq = Session::new(eng.clone(), dir.join(format!("work_seq_{mode}")));
        s_seq.certificates = Some(cdir_seq.clone());
        let sh_seq = Shell::new(s_seq, Flavor::Jg);
        sh_seq
            .eval(&format!(
                "set_engines informal-ic3; set_prove_time_limit 30s\n\
                 check_sec -setup -x_mode {mode} -spec {{{}}} -imp {{{}}} -clock clk -reset {{!rst_n}} -prove",
                seq_spec.display(),
                seq_imp_ok.display()
            ))
            .unwrap();
        assert_eq!(
            sh_seq.session.borrow().sec.checks[0].status,
            SecStatus::Proven
        );
        assert!(verify_certifaiger_dir(&cdir_seq) >= 1);
    }

    let sh_leak = Shell::new(Session::new(eng, dir.join("work_seq_leak")), Flavor::Jg);
    sh_leak
        .eval(&format!(
            "set_engines informal-bmc\n\
             check_sec -setup -x_mode care_set -spec {{{}}} -imp {{{}}} -clock clk -reset {{!rst_n}} -prove",
            seq_spec.display(),
            seq_imp_leak.display()
        ))
        .unwrap();
    assert!(matches!(
        sh_leak.session.borrow().sec.checks[0].status,
        SecStatus::Cex { .. }
    ));
}

// ============================================================================
// Domain 7: SEC Clock-Gating (ICG) Equivalence & Pipeline Retiming Latency Map
// ============================================================================

#[test]
fn sec_clock_gating_icg_equivalence_bounded_ic3_miter_and_certifaiger() {
    let Some(eng) = core_engines() else { return };
    let dir = temp_dir("sec_icg");

    // Ungated golden RTL: registered enable `en_q` on `posedge clk` gating datapath `acc_q`.
    let spec_ungated = dir.join("ungated.sv");
    std::fs::write(
        &spec_ungated,
        r#"
module reg_bank (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       en,
  input  logic [7:0] din,
  output logic [7:0] dout
);
  logic       en_q;
  logic [7:0] acc_q;
  always_ff @(posedge clk) begin
    if (!rst_n) begin
      en_q  <= 1'b0;
      acc_q <= 8'd0;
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

    // True latch-based ICG clock-gated implementation (`always_latch` + `gclk = clk & en_l`):
    // `en_q` runs on root `posedge clk`, while `acc_q` runs on ICG-gated `posedge gclk`
    // with reset bypass (`en_eff = en_q || !rst_n`).
    let imp_icg_ok = dir.join("icg_ok.sv");
    std::fs::write(
        &imp_icg_ok,
        r#"
module reg_bank (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       en,
  input  logic [7:0] din,
  output logic [7:0] dout
);
  logic       en_q;
  logic       en_l;
  logic       gclk;
  logic [7:0] acc_q;

  always_ff @(posedge clk) begin
    if (!rst_n) en_q <= 1'b0;
    else        en_q <= en;
  end

  wire en_eff = en_q || !rst_n;
  always_latch if (!clk) en_l <= en_eff;
  assign gclk = clk & en_l;

  always_ff @(posedge gclk) begin
    if (!rst_n)
      acc_q <= 8'd0;
    else
      acc_q <= acc_q + din;
  end
  assign dout = acc_q;
endmodule
"#,
    )
    .unwrap();

    // Buggy ICG implementation: inverted enable polarity on the ICG cell!
    let imp_icg_bug = dir.join("icg_bug.sv");
    std::fs::write(
        &imp_icg_bug,
        r#"
module reg_bank (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       en,
  input  logic [7:0] din,
  output logic [7:0] dout
);
  logic       en_q;
  logic       en_l;
  logic       gclk;
  logic [7:0] acc_q;

  always_ff @(posedge clk) begin
    if (!rst_n) en_q <= 1'b0;
    else        en_q <= en;
  end

  // Bug: inverted enable polarity on ICG cell!
  wire en_eff = (!en_q) || !rst_n;
  always_latch if (!clk) en_l <= en_eff;
  assign gclk = clk & en_l;

  always_ff @(posedge gclk) begin
    if (!rst_n)
      acc_q <= 8'd0;
    else
      acc_q <= acc_q + din;
  end
  assign dout = acc_q;
endmodule
"#,
    )
    .unwrap();

    // 1. Unbounded IC3/PDR + SEC half-cycle alignment miter + Certifaiger witness!
    let cdir = dir.join("certs_icg");
    let mut s = Session::new(eng.clone(), dir.join("work_icg_ok"));
    s.certificates = Some(cdir.clone());
    let sh = Shell::new(s, Flavor::Jg);
    sh.eval(&format!(
        "set_engines informal-ic3; set_prove_time_limit 30s\n\
         check_sec -setup -spec {{{}}} -imp {{{}}} -clock clk -reset {{!rst_n}} -prove",
        spec_ungated.display(),
        imp_icg_ok.display()
    ))
    .unwrap();
    assert_eq!(sh.session.borrow().sec.checks[0].status, SecStatus::Proven);
    assert!(
        verify_certifaiger_dir(&cdir) >= 1,
        "ungated vs ICG clock-gated SEC proof must pass Certifaiger"
    );

    // 2. Buggy ICG caught via bounded CEX + side-by-side VCD replay!
    let sh_bug = Shell::new(Session::new(eng, dir.join("work_icg_bug")), Flavor::Jg);
    sh_bug
        .eval(&format!(
            "set_engines informal-bmc; set_prove_time_limit 20s\n\
             check_sec -setup -spec {{{}}} -imp {{{}}} -clock clk -reset {{!rst_n}} -prove",
            spec_ungated.display(),
            imp_icg_bug.display()
        ))
        .unwrap();
    {
        let sess = sh_bug.session.borrow();
        assert!(matches!(sess.sec.checks[0].status, SecStatus::Cex { .. }));
        let vcd = std::fs::read_to_string(sess.sec.checks[0].trace.as_ref().unwrap()).unwrap();
        assert!(vcd.contains("$scope module shared $end"));
        assert!(vcd.contains("$scope module spec $end"));
        assert!(vcd.contains("$scope module imp $end"));
    }
}

#[test]
fn sec_pipeline_retiming_latency_mapping_bounded_ic3_miter_and_certifaiger() {
    let Some(eng) = core_engines() else { return };
    let dir = temp_dir("sec_retime");

    // Golden 1-stage design with two outputs: `fast_out` (0 extra latency) and `pipe_out`
    // (will be retimed with +1 cycle pipeline stage in `imp`).
    let spec_sv = dir.join("pipe_spec.sv");
    std::fs::write(
        &spec_sv,
        r#"
module pipe_dut (
  input  logic       clk,
  input  logic       rst_n,
  input  logic [7:0] a,
  input  logic [7:0] b,
  output logic [7:0] fast_out,
  output logic [7:0] pipe_out
);
  logic [7:0] sum_q;
  always_ff @(posedge clk) begin
    if (!rst_n) sum_q <= 8'd0;
    else        sum_q <= (a + b) ^ 8'h5A;
  end
  assign fast_out = a ^ b;
  assign pipe_out = sum_q;
endmodule
"#,
    )
    .unwrap();

    // Retimed implementation: splits `(a + b) ^ 8'h5A` across two pipeline registers
    // (`stage1_q <= a + b`, `stage2_q <= stage1_q ^ 8'h5A`), shifting `pipe_out` by +1 cycle
    // while keeping `fast_out` at 0 extra latency!
    let imp_retimed = dir.join("pipe_retimed.sv");
    std::fs::write(
        &imp_retimed,
        r#"
module pipe_dut (
  input  logic       clk,
  input  logic       rst_n,
  input  logic [7:0] a,
  input  logic [7:0] b,
  output logic [7:0] fast_out,
  output logic [7:0] pipe_out
);
  logic [7:0] stage1_q;
  logic [7:0] stage2_q;
  always_ff @(posedge clk) begin
    if (!rst_n) begin
      // Retimed reset value: 8'h5A ^ 8'h5A == 8'h00, preserving reset equivalence!
      stage1_q <= 8'h5A;
      stage2_q <= 8'd0;
    end else begin
      stage1_q <= a + b;
      stage2_q <= stage1_q ^ 8'h5A;
    end
  end
  assign fast_out = a ^ b;
  assign pipe_out = stage2_q;
endmodule
"#,
    )
    .unwrap();

    // 1. Per-output latency mapping (`fast_out: 0`, `pipe_out: 1`) proved via IC3/PDR + Certifaiger!
    let cdir = dir.join("certs_retime");
    let mut s = Session::new(eng.clone(), dir.join("work_retime_ok"));
    s.certificates = Some(cdir.clone());
    let sh = Shell::new(s, Flavor::Jg);
    sh.eval(&format!(
        "set_engines informal-ic3; set_prove_time_limit 30s\n\
         check_sec -setup -spec {{{}}} -imp {{{}}} -clock clk -reset {{!rst_n}}\n\
         check_sec -map -output_latency fast_out 0 -output_latency pipe_out 1 -prove",
        spec_sv.display(),
        imp_retimed.display()
    ))
    .unwrap();
    {
        let sess = sh.session.borrow();
        assert_eq!(sess.sec.checks.len(), 2);
        assert!(
            sess.sec
                .checks
                .iter()
                .all(|c| c.status == SecStatus::Proven),
            "{:?}",
            sess.sec.checks
        );
        let pipe_chk = sess
            .sec
            .checks
            .iter()
            .find(|c| c.imp_sig == "pipe_out")
            .unwrap();
        assert_eq!(pipe_chk.latency, 1);
    }
    assert!(verify_certifaiger_dir(&cdir) >= 2);

    // 2. Wrong latency mapping (`-latency 0` on retimed `pipe_out`) caught as bounded CEX + VCD!
    let sh_bad = Shell::new(Session::new(eng, dir.join("work_retime_bad")), Flavor::Jg);
    sh_bad
        .eval(&format!(
            "set_prove_time_limit 20s\n\
             check_sec -setup -latency 0 -spec {{{}}} -imp {{{}}} -clock clk -reset {{!rst_n}} -prove",
            spec_sv.display(),
            imp_retimed.display()
        ))
        .unwrap();
    {
        let sess = sh_bad.session.borrow();
        let fast_chk = sess
            .sec
            .checks
            .iter()
            .find(|c| c.imp_sig == "fast_out")
            .unwrap();
        let pipe_chk = sess
            .sec
            .checks
            .iter()
            .find(|c| c.imp_sig == "pipe_out")
            .unwrap();
        assert_eq!(fast_chk.status, SecStatus::Proven);
        assert!(matches!(pipe_chk.status, SecStatus::Cex { .. }));
        assert!(pipe_chk.trace.is_some());
    }
}
