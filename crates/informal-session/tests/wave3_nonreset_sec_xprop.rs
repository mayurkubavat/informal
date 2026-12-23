//! Wave 3 Slice A adversarial regression tests for non-resettable state handling,
//! `check_xprop` (`NR-1`, `NR-8`), `check_sec` (`NR-2`, `NR-11`, `INF-H1`), and
//! `Sort::Array` step-0 ties (`NR-6`).

use informal_engine::{
    Capabilities, CheckRequest, Engine, EngineDomain, EngineKind, EngineResult, ModelFormat,
    RunContext, Verdict,
};
use informal_ir::{Op, Sort};
use informal_session::sec::{prove_sec, setup_sec, SecSetup, SecStatus, SecXMode};
use informal_session::session::{Clock, EMBEDDED};
use informal_session::spv::{prove_spv, SpvRule, SpvStatus};
use informal_session::xprop::{self, XpropStatus};
use informal_session::Session;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn temp_dir(tag: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("informal-wave3-a-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn new_session(dir: &Path) -> Session {
    let mut s = Session::new(informal_bmc::engines(), dir.join("work"));
    s.time_limit = Duration::from_secs(20);
    s
}

fn add_clock(s: &mut Session, sig: &str) {
    s.clocks.push(Clock {
        signal: sig.into(),
        edge: "posedge",
        factor: 1,
        phase: 0,
    });
}

#[test]
fn nr1_xprop_catches_uninit_latch_gated_flop_and_informal_named_reg() {
    let dir = temp_dir("nr1-xprop");

    // 1. Uninitialized level-sensitive latch (`always_latch`).
    let latch_sv = dir.join("latch_x.sv");
    std::fs::write(
        &latch_sv,
        r#"
module latch_x (
  input  logic       clk,
  input  logic       en,
  input  logic [3:0] d,
  output logic [3:0] y
);
  logic [3:0] q;
  always_latch begin
    if (en) q = d;
  end
  assign y = q;
endmodule
"#,
    )
    .unwrap();
    {
        let mut s = new_session(&dir.join("latch"));
        s.design.files.push(latch_sv);
        s.elaborate(Some("latch_x".into()))
            .expect("elaborate latch");
        add_clock(&mut s, "clk");
        s.xprop.explicit_targets = vec!["y".into()];
        xprop::prove(&mut s, None, Some(Duration::from_secs(20))).expect("xprop latch");
        assert_eq!(s.xprop.items.len(), 1);
        assert!(
            matches!(s.xprop.items[0].status, XpropStatus::Cex { .. }),
            "NR-1: uninitialized latch MUST report X-leakage CEX, got {:?}",
            s.xprop.items[0]
        );
    }

    // 2. Uninitialized computed/gated-clock flop (`always_ff @(posedge gclk)`).
    let gclk_sv = dir.join("gclk_x.sv");
    std::fs::write(
        &gclk_sv,
        r#"
module gclk_x (
  input  logic       clk,
  input  logic       en,
  input  logic [3:0] d,
  output logic [3:0] y
);
  wire gclk = clk & en;
  logic [3:0] q;
  always_ff @(posedge gclk) begin
    q <= d;
  end
  assign y = q;
endmodule
"#,
    )
    .unwrap();
    {
        let mut s = new_session(&dir.join("gclk"));
        s.design.files.push(gclk_sv);
        s.elaborate(Some("gclk_x".into())).expect("elaborate gclk");
        add_clock(&mut s, "clk");
        s.xprop.explicit_targets = vec!["y".into()];
        xprop::prove(&mut s, None, Some(Duration::from_secs(20))).expect("xprop gclk");
        assert_eq!(s.xprop.items.len(), 1);
        assert!(
            matches!(s.xprop.items[0].status, XpropStatus::Cex { .. }),
            "NR-1: uninitialized gated-clock flop MUST report X-leakage CEX, got {:?}",
            s.xprop.items[0]
        );
    }

    // 3. Uninitialized 4-state RTL flop whose user name begins with `informal_`.
    let named_sv = dir.join("informal_reg_x.sv");
    std::fs::write(
        &named_sv,
        r#"
module informal_reg_x (
  input  logic       clk,
  input  logic [3:0] d,
  output logic [3:0] y
);
  logic [3:0] informal_user_q;
  always_ff @(posedge clk) begin
    informal_user_q <= d;
  end
  assign y = informal_user_q;
endmodule
"#,
    )
    .unwrap();
    {
        let mut s = new_session(&dir.join("named"));
        s.design.files.push(named_sv);
        s.elaborate(Some("informal_reg_x".into()))
            .expect("elaborate named");
        add_clock(&mut s, "clk");
        s.xprop.explicit_targets = vec!["y".into()];
        xprop::prove(&mut s, None, Some(Duration::from_secs(20))).expect("xprop named");
        assert_eq!(s.xprop.items.len(), 1);
        assert!(
            matches!(s.xprop.items[0].status, XpropStatus::Cex { .. }),
            "NR-1: user flop starting with `informal_` MUST NOT be silently tied, got {:?}",
            s.xprop.items[0]
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn nr8_xprop_proves_anyconst_symbolic_constant_x_clean() {
    let dir = temp_dir("nr8-anyconst");
    let sv = dir.join("anyconst_clean.sv");
    std::fs::write(
        &sv,
        r#"
module anyconst_clean (
  input  logic       clk,
  input  logic       rst_n,
  input  logic [7:0] d,
  output logic [7:0] y
);
  (* anyconst *) logic [7:0] cfg_key;
  logic [7:0] q;
  always_ff @(posedge clk) begin
    if (!rst_n) q <= cfg_key;
    else        q <= q ^ d;
  end
  assign y = q;
endmodule
"#,
    )
    .unwrap();

    let mut s = new_session(&dir.join("work"));
    s.design.files.push(sv);
    s.elaborate(Some("anyconst_clean".into()))
        .expect("elaborate anyconst");
    add_clock(&mut s, "clk");
    s.reset = Some("!rst_n".into());
    s.xprop.explicit_targets = vec!["y".into()];
    xprop::prove(&mut s, None, Some(Duration::from_secs(20))).expect("xprop anyconst");
    assert_eq!(s.xprop.items.len(), 1);
    assert_eq!(
        s.xprop.items[0].status,
        XpropStatus::Proven,
        "NR-8: (* anyconst *) symbolic constant MUST prove X-clean, got {:?}",
        s.xprop.items[0]
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn nr2_nr11_sec_uninit_latch_gated_flop_and_past() {
    let dir = temp_dir("nr2-nr11-sec");
    let spec_sv = dir.join("spec.sv");
    let imp_same_sv = dir.join("imp_same.sv");
    let imp_bad_sv = dir.join("imp_bad.sv");

    let rtl_ok = r#"
module top (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       en,
  input  logic       req,
  input  logic [3:0] d,
  output logic [3:0] y_latch,
  output logic [3:0] y_gclk,
  output logic [3:0] y_rst
);
  (* anyconst *) logic [3:0] cfg_mask;
  logic       en_l;
  logic       gclk;
  logic [3:0] q_latch;
  logic [3:0] q_gclk;
  logic [3:0] q_rst;

  always_latch begin
    if (!clk) en_l = en || !rst_n;
  end
  assign gclk = clk & en_l;

  always_latch begin
    if (en) q_latch = d ^ cfg_mask;
  end

  always_ff @(posedge gclk) begin
    q_gclk <= d;
  end

  always_ff @(posedge clk) begin
    if (!rst_n) q_rst <= cfg_mask;
    else        q_rst <= q_rst ^ d;
  end

  assume property (@(posedge clk) disable iff (!rst_n) $past(req) |-> (d != 4'h0));

  assign y_latch = q_latch;
  assign y_gclk  = q_gclk;
  assign y_rst   = q_rst;
endmodule
"#;
    // Inequivalent imp: drops reset on `q_rst` so `q_rst` stays uninitialized after reset!
    let rtl_bad = r#"
module top (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       en,
  input  logic       req,
  input  logic [3:0] d,
  output logic [3:0] y_latch,
  output logic [3:0] y_gclk,
  output logic [3:0] y_rst
);
  (* anyconst *) logic [3:0] cfg_mask;
  logic       en_l;
  logic       gclk;
  logic [3:0] q_latch;
  logic [3:0] q_gclk;
  logic [3:0] q_rst;

  always_latch begin
    if (!clk) en_l = en || !rst_n;
  end
  assign gclk = clk & en_l;

  always_latch begin
    if (en) q_latch = d ^ cfg_mask;
  end

  always_ff @(posedge gclk) begin
    q_gclk <= d;
  end

  always_ff @(posedge clk) begin
    q_rst <= q_rst ^ d;
  end

  assume property (@(posedge clk) disable iff (!rst_n) $past(req) |-> (d != 4'h0));

  assign y_latch = q_latch;
  assign y_gclk  = q_gclk;
  assign y_rst   = q_rst;
endmodule
"#;

    std::fs::write(&spec_sv, rtl_ok).unwrap();
    std::fs::write(&imp_same_sv, rtl_ok).unwrap();
    std::fs::write(&imp_bad_sv, rtl_bad).unwrap();

    for mode in [SecXMode::Free, SecXMode::CareSet, SecXMode::DualRail] {
        // 1. Identical RTL must prove ALL outputs across Free / CareSet / DualRail.
        let mut s = new_session(&dir.join(format!("same_{}", mode.as_str())));
        let setup = SecSetup {
            spec_files: vec![spec_sv.clone()],
            imp_files: vec![imp_same_sv.clone()],
            clock: Some("clk".into()),
            reset: Some("!rst_n".into()),
            x_mode: mode,
            ..Default::default()
        };
        setup_sec(&mut s, setup).expect("setup same");
        prove_sec(&mut s, None, Some(Duration::from_secs(20))).expect("prove same");
        assert_eq!(s.sec.checks.len(), 3);
        for chk in &s.sec.checks {
            assert_eq!(
                chk.status,
                SecStatus::Proven,
                "NR-2/NR-11: identical RTL with uninit latch + gated flop + $past + anyconst must prove under {mode:?}, got {chk:?}"
            );
        }

        // 2. Missing-reset `imp` must fail on `y_rst` across Free / CareSet / DualRail.
        let mut s_bad = new_session(&dir.join(format!("bad_{}", mode.as_str())));
        let setup_bad = SecSetup {
            spec_files: vec![spec_sv.clone()],
            imp_files: vec![imp_bad_sv.clone()],
            clock: Some("clk".into()),
            reset: Some("!rst_n".into()),
            x_mode: mode,
            ..Default::default()
        };
        setup_sec(&mut s_bad, setup_bad).expect("setup bad");
        prove_sec(&mut s_bad, Some("y_rst"), Some(Duration::from_secs(20))).expect("prove bad");
        assert_eq!(s_bad.sec.checks.len(), 1);
        assert!(
            matches!(s_bad.sec.checks[0].status, SecStatus::Cex { .. }),
            "NR-2: missing reset on imp y_rst must report CEX under {mode:?}, got {:?}",
            s_bad.sec.checks[0]
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn nr6_spv_and_sec_tie_uninit_sort_array_memories_at_step0() {
    struct CaptureArrayEngine {
        captured: Arc<Mutex<Vec<String>>>,
    }
    impl Engine for CaptureArrayEngine {
        fn name(&self) -> &str {
            "capture-array"
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                formats: vec![ModelFormat::Btor2],
                proves: true,
                finds_bugs: true,
                domain: EngineDomain::WordLevel,
                kind: EngineKind::KInduction,
                ..Default::default()
            }
        }
        fn check(&self, req: &CheckRequest, _ctx: &RunContext) -> anyhow::Result<EngineResult> {
            let btor = std::fs::read_to_string(&req.model)?;
            self.captured.lock().unwrap().push(btor);
            Ok(EngineResult {
                engine: self.name().into(),
                verdict: Verdict::Safe,
                wall_ms: 1,
                witness: None,
                certificate: None,
            })
        }
    }

    let assert_has_array_step0_tie = |btor: &str, label: &str| {
        let model = informal_ir::parse(btor)
            .unwrap_or_else(|e| panic!("{label}: invalid miter btor2: {e}"));
        let arr_states: Vec<u32> = model
            .with_op(Op::State)
            .filter(|l| {
                l.sort
                    .and_then(|sid| model.sort(sid))
                    .is_some_and(|s| matches!(s, Sort::Array { .. }))
            })
            .map(|l| l.id)
            .collect();
        assert_eq!(
            arr_states.len(),
            2,
            "{label}: expected two unblasted Sort::Array states in miter, found {arr_states:?}"
        );
        let first_step = model
            .with_op(Op::State)
            .find(|l| {
                l.symbol
                    .as_deref()
                    .is_some_and(|s| s == "miter_first_step" || s == "informal_sec_first_step")
            })
            .map(|l| l.id)
            .unwrap_or_else(|| panic!("{label}: missing step-0 tie state in miter"));
        let has_arr_tie = model.with_op(Op::Constraint).any(|c| {
            let Some(imp_id) = c.args.first().map(|a| a.unsigned_abs() as u32) else {
                return false;
            };
            let Some(imp) = model.line(imp_id) else {
                return false;
            };
            if imp.op != Op::Implies || imp.args.len() < 2 {
                return false;
            }
            if imp.args[0] != first_step as i64 {
                return false;
            }
            let Some(eq) = model.line(imp.args[1].unsigned_abs() as u32) else {
                return false;
            };
            if eq.op != Op::Eq || eq.args.len() < 2 {
                return false;
            }
            let a = eq.args[0].unsigned_abs() as u32;
            let b = eq.args[1].unsigned_abs() as u32;
            (a == arr_states[0] && b == arr_states[1]) || (a == arr_states[1] && b == arr_states[0])
        });
        assert!(
            has_arr_tie,
            "{label}: miter MUST constrain `first_step => (arr0 == arr1)` for uninit Sort::Array"
        );
    };

    let dir = temp_dir("nr6-sort-array");
    let sv = dir.join("sram_8k.sv");
    // 8,192 words (> BLAST_WORDS = 4096) -> unblasted Sort::Array state with no init!
    std::fs::write(
        &sv,
        r#"
module sram_8k (
  input  logic        clk,
  input  logic        wr_en,
  input  logic [12:0] wr_addr,
  input  logic [15:0] pub_data,
  input  logic [15:0] secret_in,
  input  logic [12:0] rd_addr,
  output logic [15:0] rd_data,
  output logic [15:0] secret_sink
);
  logic [15:0] mem [0:8191];
  always_ff @(posedge clk) begin
    if (wr_en) mem[wr_addr] <= pub_data;
  end
  assign rd_data = mem[rd_addr];
  assign secret_sink = secret_in;
endmodule
"#,
    )
    .unwrap();

    // 1. `check_spv`: secret_in does not influence rd_data; uninit Sort::Array `mem` must be tied.
    {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let eng: Arc<dyn Engine> = Arc::new(CaptureArrayEngine {
            captured: Arc::clone(&captured),
        });
        let mut s = Session::new(vec![eng], dir.join("work_spv"));
        s.design.files.push(sv.clone());
        s.elaborate(Some("sram_8k".into())).expect("elaborate spv");
        add_clock(&mut s, "clk");
        s.spv.push(SpvRule {
            name: "no_leak_sram".into(),
            task: EMBEDDED.into(),
            from: vec!["secret_in".into()],
            to: vec!["rd_data".into()],
            cond: None,
            status: SpvStatus::Unprocessed,
            engine: None,
            ms: 0,
            trace: None,
        });
        prove_spv(&mut s, None, Some(Duration::from_secs(20))).expect("prove_spv");
        assert_eq!(s.spv[0].status, SpvStatus::Proven);
        let models = captured.lock().unwrap();
        assert_eq!(models.len(), 1);
        assert_has_array_step0_tie(&models[0], "NR-6 check_spv");
    }

    // 2. `check_sec`: identical uninit Sort::Array SRAMs must tie `spec.mem == imp.mem` at step 0.
    {
        let captured = Arc::new(Mutex::new(Vec::new()));
        let eng: Arc<dyn Engine> = Arc::new(CaptureArrayEngine {
            captured: Arc::clone(&captured),
        });
        let mut s = Session::new(vec![eng], dir.join("work_sec"));
        let setup = SecSetup {
            spec_files: vec![sv.clone()],
            imp_files: vec![sv],
            clock: Some("clk".into()),
            ..Default::default()
        };
        setup_sec(&mut s, setup).expect("setup sec array");
        prove_sec(&mut s, Some("rd_data"), Some(Duration::from_secs(20))).expect("prove sec array");
        assert_eq!(s.sec.checks.len(), 1);
        assert_eq!(s.sec.checks[0].status, SecStatus::Proven);
        let models = captured.lock().unwrap();
        assert_eq!(models.len(), 1);
        assert_has_array_step0_tie(&models[0], "NR-6 check_sec");
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn inf_h1_careset_catches_known_mismatch_eq_and_known_shift_out() {
    let dir = temp_dir("inf-h1-eq-shift");

    // 1. IEEE 1800-2023 §11.4.5: known bit mismatch resolves `==` -> 1'b0 and `!=` -> 1'b1
    //    even when another bit is X; ambiguous equality remains 1'bx.
    let spec_eq = dir.join("spec_eq.sv");
    let imp_eq = dir.join("imp_eq.sv");
    std::fs::write(
        &spec_eq,
        r#"
module eq_known_diff (
  input  logic       clk,
  input  logic [3:0] d,
  output logic       y_eq,
  output logic       y_neq,
  output logic       y_ambig
);
  logic [3:0] u;
  always_ff @(posedge clk) u <= u;
  assign y_eq    = ({2'b10, u[0], 1'b0} == 4'b0000) | (d[0] & 1'b0);
  assign y_neq   = ({2'b10, u[0], 1'b0} != 4'b0000) | (d[0] & 1'b0);
  assign y_ambig = ({2'b00, u[0], 1'b0} == 4'b0000) | (d[0] & 1'b0);
endmodule
"#,
    )
    .unwrap();
    std::fs::write(
        &imp_eq,
        r#"
module eq_known_diff (
  input  logic       clk,
  input  logic [3:0] d,
  output logic       y_eq,
  output logic       y_neq,
  output logic       y_ambig
);
  logic [3:0] u;
  always_ff @(posedge clk) u <= u;
  assign y_eq    = 1'b1 | (d[0] & 1'b0);
  assign y_neq   = 1'b0 | (d[0] & 1'b0);
  assign y_ambig = 1'b1 | (d[0] & 1'b0);
endmodule
"#,
    )
    .unwrap();
    {
        let mut s = new_session(&dir.join("eq_careset"));
        let setup = SecSetup {
            spec_files: vec![spec_eq.clone()],
            imp_files: vec![imp_eq.clone()],
            clock: Some("clk".into()),
            x_mode: SecXMode::CareSet,
            ..Default::default()
        };
        setup_sec(&mut s, setup).expect("setup eq");
        prove_sec(&mut s, None, Some(Duration::from_secs(20))).expect("prove eq");
        let by_sig = |sig: &str| {
            s.sec
                .checks
                .iter()
                .find(|c| c.spec_sig == sig)
                .expect("check present")
                .status
                .clone()
        };
        assert!(
            matches!(by_sig("y_eq"), SecStatus::Cex { .. }),
            "INF-H1: known-mismatch `==` vs 1'b1 MUST fail CareSet, got {:?}",
            by_sig("y_eq")
        );
        assert!(
            matches!(by_sig("y_neq"), SecStatus::Cex { .. }),
            "INF-H1: known-mismatch `!=` vs 1'b0 MUST fail CareSet, got {:?}",
            by_sig("y_neq")
        );
        assert_eq!(
            by_sig("y_ambig"),
            SecStatus::Proven,
            "ambiguous `==` with no known diff is 1'bx -> don't-care under CareSet"
        );
    }
    {
        let mut s = new_session(&dir.join("eq_dualrail"));
        let setup = SecSetup {
            spec_files: vec![spec_eq],
            imp_files: vec![imp_eq],
            clock: Some("clk".into()),
            x_mode: SecXMode::DualRail,
            ..Default::default()
        };
        setup_sec(&mut s, setup).expect("setup eq dualrail");
        prove_sec(&mut s, Some("y_ambig"), Some(Duration::from_secs(20))).expect("prove ambig");
        assert!(
            matches!(s.sec.checks[0].status, SecStatus::Cex { .. }),
            "ambiguous `==` (1'bx) vs 1'b1 MUST fail strict DualRail, got {:?}",
            s.sec.checks[0]
        );
    }

    // 2. IEEE 1800-2023 §11.4.10: shifting out X bits by a known shift amount produces known bits!
    let spec_sh = dir.join("spec_sh.sv");
    let imp_sh = dir.join("imp_sh.sv");
    std::fs::write(
        &spec_sh,
        r#"
module shift_known (
  input  logic       clk,
  input  logic [3:0] d,
  output logic [3:0] y_srl,
  output logic [3:0] y_sll,
  output logic [3:0] y_sra
);
  logic [3:0] u;
  always_ff @(posedge clk) u <= d;
  assign y_srl = {3'b000, u[0]} >> 2;
  assign y_sll = {u[0], 3'b000} << 1;
  assign y_sra = $signed({1'b1, 2'b00, u[0]}) >>> 2;
endmodule
"#,
    )
    .unwrap();
    std::fs::write(
        &imp_sh,
        r#"
module shift_known (
  input  logic       clk,
  input  logic [3:0] d,
  output logic [3:0] y_srl,
  output logic [3:0] y_sll,
  output logic [3:0] y_sra
);
  logic [3:0] u;
  always_ff @(posedge clk) u <= d;
  assign y_srl = 4'b0001;
  assign y_sll = 4'b0001;
  assign y_sra = 4'b0000;
endmodule
"#,
    )
    .unwrap();
    {
        let mut s = new_session(&dir.join("shift_careset"));
        let setup = SecSetup {
            spec_files: vec![spec_sh],
            imp_files: vec![imp_sh],
            clock: Some("clk".into()),
            x_mode: SecXMode::CareSet,
            ..Default::default()
        };
        setup_sec(&mut s, setup).expect("setup shift");
        prove_sec(&mut s, None, Some(Duration::from_secs(20))).expect("prove shift");
        assert_eq!(s.sec.checks.len(), 3);
        for chk in &s.sec.checks {
            assert!(
                matches!(chk.status, SecStatus::Cex { .. }),
                "INF-H1: known-shift-out of X bits must NOT smear all-X under CareSet: {chk:?}"
            );
        }
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn review_r1_must_fix_2_xprop_symbol_matching_survives_counter_abstraction_renumbering() {
    let dir = temp_dir("xprop-abs-renum");
    let sv = dir.join("abs_xprop.sv");
    std::fs::write(
        &sv,
        r#"
module abs_xprop (
  input  logic       clk,
  input  logic       rst,
  input  logic [7:0] d,
  output logic [7:0] q_out,
  output logic [7:0] cfg_out,
  output logic       done
);
  (* anyconst *) logic [7:0] cfg_k;
  logic [15:0] cnt;
  logic [7:0]  q_uninit;
  always_ff @(posedge clk) begin
    if (rst) cnt <= 16'd0;
    else     cnt <= cnt + 16'd1;
  end
  always_ff @(posedge clk) begin
    if (cnt == 16'd100) q_uninit <= d;
  end
  assign q_out   = q_uninit;
  assign cfg_out = cfg_k;
  assign done    = (cnt == 16'd100);
endmodule
"#,
    )
    .unwrap();

    let mut s = new_session(&dir.join("work"));
    s.design.files.push(sv);
    s.elaborate(Some("abs_xprop".into())).unwrap();
    add_clock(&mut s, "clk");
    s.reset = Some("rst".into());
    // Counter abstraction rewrites and renumbers every Btor2 node starting at 1.
    s.counter_abstractions
        .push(informal_session::complexity::CounterAbstraction {
            signal: "cnt".into(),
            threshold: Some(100),
        });
    s.xprop.explicit_targets = vec!["q_out".into(), "cfg_out".into()];
    xprop::prove(&mut s, None, Some(Duration::from_secs(20)))
        .expect("check_xprop with counter abstraction");
    let q_chk = s
        .xprop
        .items
        .iter()
        .find(|c| c.name.ends_with("q_out"))
        .unwrap();
    let cfg_chk = s
        .xprop
        .items
        .iter()
        .find(|c| c.name.ends_with("cfg_out"))
        .unwrap();
    assert!(
        matches!(q_chk.status, XpropStatus::Cex { .. }),
        "q_uninit MUST still catch X-leakage after counter-abstraction renumbering, got {q_chk:?}"
    );
    assert_eq!(
        cfg_chk.status,
        XpropStatus::Proven,
        "(* anyconst *) cfg_k MUST stay X-clean after counter-abstraction renumbering, got {cfg_chk:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
