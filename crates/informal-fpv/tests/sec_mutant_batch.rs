//! End-to-end integration tests for Track 2A: Batched Mutant SEC + Trimming + Witness Export
//! (`check_sec -mutants <batch.json>` and `informal_fpv::sec::run_mutant_batch`).
//!
//! Covers:
//! 1. 3-mutant two-tier batch (`M1` combinational-equivalent -> `eq_lec_strict` in `tier1_lec`,
//!    `M2` unreachable-state sequential-equivalent -> SAT in LEC, escalates -> `eq_sec_strict`
//!    in `tier2_sec`, `M3` genuinely non-equivalent -> `non_equiv_cex` with `cex_depth` and VCD
//!    witness), periodic trimming rounds, `-report_out` `svfault.sec_batch_report/1` JSON, and
//!    `-force` overwrite protection.
//! 2. Environment-assumed batch (`assumes: ["mode == 1'b0"]`): skips Tier-1 LEC, proves masked
//!    mutant as `eq_sec_env` with `assume_core`, and refutes reachable bug as `non_equiv_cex`.
//! 3. Soundness invariants & CLI flags: `-no_lec_first`, `-lec` (SAT never pruned as CEX),
//!    BMC-only engine guard (never classifies `eq_lec_strict`/`eq_sec_strict` without an
//!    unbounded prover, while still catching CEX in `tier2_bmc`), and argument validation.

use informal_fpv::sec::{MutantBatchReport, SEC_BATCH_REPORT_SCHEMA_VERSION};
use informal_fpv::{Flavor, Session, Shell};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "informal-sec-batch-{tag}-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn all_engines() -> Option<Vec<std::sync::Arc<dyn informal_engine::Engine>>> {
    let mut e = informal_bmc::engines();
    e.extend(informal_bitwuzla::engines());
    if e.is_empty() {
        informal_engine::tool_missing("needs the in-house engines (CaDiCaL / Bitwuzla)");
        return None;
    }
    Some(e)
}

fn write_fsm_suite(dir: &std::path::Path) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    // Spec: 2-bit FSM with reachable states 0 -> 1 -> 2 -> 0; state 2'd3 is unreachable after reset.
    let spec_sv = dir.join("spec.sv");
    std::fs::write(
        &spec_sv,
        r#"
module fsm_dut (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       en,
  input  logic [3:0] d,
  output logic [3:0] y
);
  logic [1:0] state_q;
  logic [3:0] out_q;
  always_ff @(posedge clk) begin
    if (!rst_n) begin
      state_q <= 2'd0;
      out_q   <= 4'd0;
    end else if (en) begin
      case (state_q)
        2'd0: begin state_q <= 2'd1; out_q <= d; end
        2'd1: begin state_q <= 2'd2; out_q <= d ^ 4'hF; end
        2'd2: begin state_q <= 2'd0; out_q <= d + 4'd1; end
        default: begin state_q <= 2'd0; out_q <= 4'd0; end
      endcase
    end
  end
  assign y = out_q;
endmodule
"#,
    )
    .unwrap();

    // M1: Combinational-equivalent mutant (`~d` === `d ^ 4'hF`).
    // Should be proven immediately in Tier-1 LEC (`eq_lec_strict`).
    let m1_sv = dir.join("m1_comb_eq.sv");
    std::fs::write(
        &m1_sv,
        r#"
module fsm_dut (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       en,
  input  logic [3:0] d,
  output logic [3:0] y
);
  logic [1:0] state_q;
  logic [3:0] out_q;
  always_ff @(posedge clk) begin
    if (!rst_n) begin
      state_q <= 2'd0;
      out_q   <= 4'd0;
    end else if (en) begin
      case (state_q)
        2'd0: begin state_q <= 2'd1; out_q <= d; end
        2'd1: begin state_q <= 2'd2; out_q <= ~d; end
        2'd2: begin state_q <= 2'd0; out_q <= d + 4'd1; end
        default: begin state_q <= 2'd0; out_q <= 4'd0; end
      endcase
    end
  end
  assign y = out_q;
endmodule
"#,
    )
    .unwrap();

    // M2: Sequential-equivalent mutant — mutates ONLY the unreachable `default` (state_q == 2'd3) arm!
    // Tier-1 LEC cuts `state_q` into a free keypoint, so LEC is SAT and MUST escalate to Tier-2 SEC,
    // which proves sequential equivalence (`eq_sec_strict`).
    let m2_sv = dir.join("m2_seq_eq.sv");
    std::fs::write(
        &m2_sv,
        r#"
module fsm_dut (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       en,
  input  logic [3:0] d,
  output logic [3:0] y
);
  logic [1:0] state_q;
  logic [3:0] out_q;
  always_ff @(posedge clk) begin
    if (!rst_n) begin
      state_q <= 2'd0;
      out_q   <= 4'd0;
    end else if (en) begin
      case (state_q)
        2'd0: begin state_q <= 2'd1; out_q <= d; end
        2'd1: begin state_q <= 2'd2; out_q <= d ^ 4'hF; end
        2'd2: begin state_q <= 2'd0; out_q <= d + 4'd1; end
        default: begin state_q <= 2'd0; out_q <= 4'hA; end
      endcase
    end
  end
  assign y = out_q;
endmodule
"#,
    )
    .unwrap();

    // M3: Genuinely non-equivalent mutant — flips state 2'd0 output (`d + 4'd1` instead of `d`).
    // Fails Tier-1 LEC, escalates to Tier-2 SEC, and is refuted with a concrete CEX & VCD trace.
    let m3_sv = dir.join("m3_non_equiv.sv");
    std::fs::write(
        &m3_sv,
        r#"
module fsm_dut (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       en,
  input  logic [3:0] d,
  output logic [3:0] y
);
  logic [1:0] state_q;
  logic [3:0] out_q;
  always_ff @(posedge clk) begin
    if (!rst_n) begin
      state_q <= 2'd0;
      out_q   <= 4'd0;
    end else if (en) begin
      case (state_q)
        2'd0: begin state_q <= 2'd1; out_q <= d + 4'd1; end
        2'd1: begin state_q <= 2'd2; out_q <= d ^ 4'hF; end
        2'd2: begin state_q <= 2'd0; out_q <= d + 4'd1; end
        default: begin state_q <= 2'd0; out_q <= 4'd0; end
      endcase
    end
  end
  assign y = out_q;
endmodule
"#,
    )
    .unwrap();

    (spec_sv, m1_sv, m2_sv, m3_sv)
}

#[test]
fn check_sec_mutant_batch_two_tier_trimming_and_report_export() {
    let Some(eng) = all_engines() else { return };
    let dir = temp_dir("three_mutants");
    let (spec_sv, m1_sv, m2_sv, m3_sv) = write_fsm_suite(&dir);

    let batch_json = dir.join("batch.json");
    let batch_doc = serde_json::json!({
        "top_module": "fsm_dut",
        "spec_file": spec_sv.display().to_string(),
        "clock": "clk",
        "reset_expr": "!rst_n",
        "assumes": [],
        "lec_first": true,
        "trim_ratio": 0.20,
        "time_limit_secs": 30,
        "mutants": [
            { "id": 1, "imp_file": m1_sv.display().to_string(), "operator": "bit_xor_to_not" },
            { "id": 2, "imp_file": m2_sv.display().to_string(), "operator": "dead_default_const" },
            { "id": 3, "imp_file": m3_sv.display().to_string(), "operator": "arith_add_const" }
        ]
    });
    std::fs::write(
        &batch_json,
        serde_json::to_string_pretty(&batch_doc).unwrap(),
    )
    .unwrap();

    let report_out = dir.join("sec_batch_report.json");
    let sh = Shell::new(Session::new(eng, dir.join("work")), Flavor::Jg);

    let returned = sh
        .eval(&format!(
            "check_sec -mutants {{{}}} -trim_ratio 0.20 -time_limit 30s -report_out {{{}}}",
            batch_json.display(),
            report_out.display()
        ))
        .unwrap();

    assert!(report_out.is_file(), "report_out JSON file must be written");
    let disk_json = std::fs::read_to_string(&report_out).unwrap();
    assert_eq!(returned, disk_json);

    let report: MutantBatchReport = serde_json::from_str(&disk_json).unwrap();
    assert_eq!(report.schema_version, SEC_BATCH_REPORT_SCHEMA_VERSION);
    assert_eq!(report.schema_version, "svfault.sec_batch_report/1");
    assert_eq!(report.top_module, "fsm_dut");
    assert_eq!(report.total, 3);
    assert_eq!(
        report.eq_lec_strict, 1,
        "M1 must be proven in Tier-1 LEC: {report:?}"
    );
    assert_eq!(
        report.eq_sec_strict, 1,
        "M2 must be proven in Tier-2 SEC: {report:?}"
    );
    assert_eq!(report.eq_sec_env, 0);
    assert_eq!(
        report.non_equiv_cex, 1,
        "M3 must be refuted as non_equiv_cex: {report:?}"
    );
    assert_eq!(report.undetermined, 0);
    assert!(
        report.trim_rounds >= 1,
        "expected >=1 trim round for 2 Stage-2 resolved mutants at 0.20 ratio: {report:?}"
    );
    assert_eq!(report.results.len(), 3);

    // M1: Tier-1 combinational LEC proof.
    let v1 = &report.results[0];
    assert_eq!(v1.id, 1);
    assert_eq!(v1.verdict, "eq_lec_strict");
    assert_eq!(v1.stage, "tier1_lec");
    assert!(v1.engine.is_some());
    assert_eq!(v1.cex_depth, None);
    assert_eq!(v1.cex_vcd_path, None);
    assert!(v1.assume_core.is_empty());

    // M2: Escalated past Tier-1 LEC (SAT on unreachable state 3) -> proven in Tier-2 SEC.
    let v2 = &report.results[1];
    assert_eq!(v2.id, 2);
    assert_eq!(v2.verdict, "eq_sec_strict");
    assert_eq!(v2.stage, "tier2_sec");
    assert!(v2.engine.is_some());
    assert_eq!(v2.cex_depth, None);
    assert_eq!(v2.cex_vcd_path, None);
    assert!(v2.assume_core.is_empty());

    // M3: Non-equivalent CEX with depth + side-by-side VCD trace.
    let v3 = &report.results[2];
    assert_eq!(v3.id, 3);
    assert_eq!(v3.verdict, "non_equiv_cex");
    assert!(
        v3.stage == "tier2_bmc" || v3.stage == "tier2_sec",
        "unexpected stage: {}",
        v3.stage
    );
    assert!(v3.engine.is_some());
    assert!(v3.cex_depth.is_some(), "M3 must report cex_depth: {v3:?}");
    let vcd_path = v3
        .cex_vcd_path
        .as_deref()
        .expect("M3 must export a VCD witness path");
    let vcd = std::fs::read_to_string(vcd_path).unwrap();
    assert!(vcd.contains("$scope module shared $end"), "{vcd}");
    assert!(vcd.contains("$scope module spec $end"), "{vcd}");
    assert!(vcd.contains("$scope module imp $end"), "{vcd}");

    // `-report_out` overwrite guard: fails without `-force`, succeeds with `-force`.
    let err = sh
        .eval(&format!(
            "check_sec -mutants {{{}}} -report_out {{{}}}",
            batch_json.display(),
            report_out.display()
        ))
        .unwrap_err();
    assert!(err.message.contains("-force"), "{err}");

    sh.eval(&format!(
        "check_sec -mutants {{{}}} -no_lec_first -report_out {{{}}} -force",
        batch_json.display(),
        report_out.display()
    ))
    .unwrap();
    let no_lec_report: MutantBatchReport =
        serde_json::from_str(&std::fs::read_to_string(&report_out).unwrap()).unwrap();
    assert_eq!(no_lec_report.eq_lec_strict, 0);
    assert_eq!(no_lec_report.eq_sec_strict, 2);
    assert_eq!(no_lec_report.non_equiv_cex, 1);
    assert_eq!(no_lec_report.results[0].stage, "tier2_sec");
}

#[test]
fn check_sec_mutant_batch_env_assumes_and_soundness_guards() {
    let Some(eng) = all_engines() else { return };
    let dir = temp_dir("env_and_soundness");

    // 1. Environment-assumed equivalence (`eq_sec_env` with `assume_core`).
    let spec_env = dir.join("env_spec.sv");
    std::fs::write(
        &spec_env,
        r#"
module env_dut (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       mode,
  input  logic [3:0] a,
  output logic [3:0] y
);
  logic [3:0] q;
  always_ff @(posedge clk) begin
    if (!rst_n)
      q <= 4'd0;
    else if (mode)
      q <= a + 4'd3;
    else
      q <= a + 4'd1;
  end
  assign y = q;
endmodule
"#,
    )
    .unwrap();

    // Mutates only the `mode == 1` branch -> equivalent under assume `mode == 1'b0`.
    let m_env = dir.join("m_env.sv");
    std::fs::write(
        &m_env,
        r#"
module env_dut (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       mode,
  input  logic [3:0] a,
  output logic [3:0] y
);
  logic [3:0] q;
  always_ff @(posedge clk) begin
    if (!rst_n)
      q <= 4'd0;
    else if (mode)
      q <= a ^ 4'hF;
    else
      q <= a + 4'd1;
  end
  assign y = q;
endmodule
"#,
    )
    .unwrap();

    // Mutates the active `mode == 0` branch -> non-equivalent even under `mode == 1'b0`.
    let m_env_bug = dir.join("m_env_bug.sv");
    std::fs::write(
        &m_env_bug,
        r#"
module env_dut (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       mode,
  input  logic [3:0] a,
  output logic [3:0] y
);
  logic [3:0] q;
  always_ff @(posedge clk) begin
    if (!rst_n)
      q <= 4'd0;
    else if (mode)
      q <= a + 4'd3;
    else
      q <= a + 4'd2;
  end
  assign y = q;
endmodule
"#,
    )
    .unwrap();

    let env_batch = dir.join("env_batch.json");
    std::fs::write(
        &env_batch,
        serde_json::to_string_pretty(&serde_json::json!({
            "top_module": "env_dut",
            "spec_file": "env_spec.sv",
            "clock": "clk",
            "reset_expr": "!rst_n",
            "assumes": ["mode == 1'b0"],
            "lec_first": true,
            "mutants": [
                { "id": 10, "imp_file": "m_env.sv" },
                { "id": 11, "imp_file": "m_env_bug.sv" }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let sh = Shell::new(Session::new(eng.clone(), dir.join("work_env")), Flavor::Jg);
    let raw = sh
        .eval(&format!("check_sec -mutants {{{}}}", env_batch.display()))
        .unwrap();
    let rep: MutantBatchReport = serde_json::from_str(&raw).unwrap();
    assert_eq!(rep.schema_version, "svfault.sec_batch_report/1");
    assert_eq!(rep.total, 2);
    assert_eq!(
        rep.eq_lec_strict, 0,
        "Tier-1 LEC must be skipped when assumes are non-empty"
    );
    assert_eq!(rep.eq_sec_strict, 0);
    assert_eq!(rep.eq_sec_env, 1);
    assert_eq!(rep.non_equiv_cex, 1);
    assert_eq!(rep.results[0].id, 10);
    assert_eq!(rep.results[0].verdict, "eq_sec_env");
    assert_eq!(rep.results[0].stage, "tier2_sec");
    assert_eq!(rep.results[0].assume_core, vec!["mode == 1'b0".to_string()]);
    assert_eq!(rep.results[1].id, 11);
    assert_eq!(rep.results[1].verdict, "non_equiv_cex");
    assert!(rep.results[1].cex_depth.is_some());

    // 2. `-lec` only mode: Tier-1 SAT mutants MUST remain `undetermined` (never pruned as CEX).
    let (spec_sv, m1_sv, m2_sv, m3_sv) = write_fsm_suite(&dir);
    let fsm_batch = dir.join("fsm_batch.json");
    std::fs::write(
        &fsm_batch,
        serde_json::to_string_pretty(&serde_json::json!({
            "top_module": "fsm_dut",
            "spec_file": spec_sv.display().to_string(),
            "clock": "clk",
            "reset_expr": "!rst_n",
            "mutants": [
                { "id": 1, "imp_file": m1_sv.display().to_string() },
                { "id": 2, "imp_file": m2_sv.display().to_string() },
                { "id": 3, "imp_file": m3_sv.display().to_string() }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let lec_raw = sh
        .eval(&format!(
            "check_sec -mutants {{{}}} -lec",
            fsm_batch.display()
        ))
        .unwrap();
    let lec_rep: MutantBatchReport = serde_json::from_str(&lec_raw).unwrap();
    assert_eq!(lec_rep.eq_lec_strict, 1);
    assert_eq!(
        lec_rep.non_equiv_cex, 0,
        "Tier-1 LEC SAT must NEVER classify non_equiv_cex"
    );
    assert_eq!(lec_rep.undetermined, 2);
    assert_eq!(lec_rep.results[1].stage, "tier1_lec");
    assert_eq!(lec_rep.results[2].stage, "tier1_lec");

    // 3. BMC-only engine soundness guard: BMC can refute M3 (`tier2_bmc`), NEVER prove M1/M2!
    let bmc_only: Vec<_> = eng
        .into_iter()
        .filter(|e| e.capabilities().kind == informal_engine::EngineKind::Bmc)
        .collect();
    assert!(!bmc_only.is_empty(), "expected at least one BMC engine");
    let sh_bmc = Shell::new(Session::new(bmc_only, dir.join("work_bmc")), Flavor::Jg);
    sh_bmc.eval("set_max_trace_length 5").unwrap();
    let bmc_raw = sh_bmc
        .eval(&format!(
            "check_sec -mutants {{{}}} -time_limit 5s",
            fsm_batch.display()
        ))
        .unwrap();
    let bmc_rep: MutantBatchReport = serde_json::from_str(&bmc_raw).unwrap();
    assert_eq!(
        bmc_rep.eq_lec_strict, 0,
        "BMC-only must never prove eq_lec_strict"
    );
    assert_eq!(
        bmc_rep.eq_sec_strict, 0,
        "BMC-only must never prove eq_sec_strict"
    );
    assert_eq!(
        bmc_rep.undetermined, 2,
        "M1 and M2 must be undetermined under BMC-only"
    );
    assert_eq!(bmc_rep.non_equiv_cex, 1, "M3 must still be caught by BMC");
    assert_eq!(bmc_rep.results[2].stage, "tier2_bmc");
    assert!(bmc_rep.results[2].cex_depth.is_some());

    // 4. Flag validation errors.
    let bad_combo = sh
        .eval(&format!(
            "check_sec -mutants {{{}}} -lec -no_lec_first",
            fsm_batch.display()
        ))
        .unwrap_err();
    assert!(bad_combo.message.contains("cannot combine"), "{bad_combo}");

    let bad_ratio = sh
        .eval(&format!(
            "check_sec -mutants {{{}}} -trim_ratio 0.0",
            fsm_batch.display()
        ))
        .unwrap_err();
    assert!(bad_ratio.message.contains("-trim_ratio"), "{bad_ratio}");
}
