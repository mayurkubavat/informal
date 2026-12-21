//! Integration tests for counter abstraction and SRAM memory abstraction:
//! soundness, spurious vs genuine CEX concretization, IC3/PDR + Certifaiger
//! witnesses, liveness preservation, and SRAM SEC miters.

mod common;

use common::{core_engines, prop_status, verify_certifaiger_dir};
use informal_fpv::complexity::{concretize_cex_on_concrete_model, CexConcretization};
use informal_fpv::sec::SecStatus;
use informal_fpv::{Flavor, Session, Shell};
use std::path::PathBuf;
use std::time::Duration;

fn temp_dir(tag: &str) -> PathBuf {
    common::temp_dir("informal-abs-cnt-sram", tag)
}

#[test]
fn counter_abstraction_soundness_concretization_ic3_l2s_and_certifaiger() {
    let Some(eng) = core_engines() else { return };
    let dir = temp_dir("counter_abs");

    // 12-bit watchdog counter (4096-cycle concrete timeout) abstracted with `-threshold 8`.
    let sv = dir.join("wdog.sv");
    std::fs::write(
        &sv,
        r#"
module wdog (
  input  logic        clk,
  input  logic        rst_n,
  input  logic        kick,
  input  logic        force_err,
  output logic        timeout_q,
  output logic        err_q
);
  logic [11:0] cnt;
  always_ff @(posedge clk) begin
    if (!rst_n) begin
      cnt       <= 12'd0;
      timeout_q <= 1'b0;
      err_q     <= 1'b0;
    end else begin
      if (kick) begin
        cnt       <= 12'd0;
        timeout_q <= 1'b0;
      end else if (cnt == 12'd8) begin
        timeout_q <= 1'b1;
      end else begin
        cnt <= cnt + 12'd1;
      end
      err_q <= force_err;
    end
  end

  // Safety invariant independent of fast-forward jumps: proves under counter abstraction AND concrete!
  a_bound_safe: assert property (@(posedge clk) disable iff (!rst_n)
    cnt <= 12'd8);
  // Property that fails spuriously under counter jump (assumes cnt increments by at most 1):
  a_step_by_one: assert property (@(posedge clk) disable iff (!rst_n)
    (!kick && cnt < 12'd8) |=> (cnt == $past(cnt) + 12'd1));
  // Genuine bug independent of counter jump (`force_err`):
  a_no_err_bug: assert property (@(posedge clk) disable iff (!rst_n) !err_q);
  // Liveness: if kick is never asserted, watchdog eventually times out!
  a_live_timeout: assert property (@(posedge clk) disable iff (!rst_n)
    (!kick) |-> s_eventually (timeout_q || kick));
endmodule
"#,
    )
    .unwrap();

    // 1. Abstract model (`abstract -counter cnt -threshold 8`) with IC3/PDR + Certifaiger.
    let cert_dir = dir.join("certs_cnt");
    let mut s_abs = Session::new(eng.clone(), dir.join("work_abs"));
    s_abs.certificates = Some(cert_dir.clone());
    let sh_abs = Shell::new(s_abs, Flavor::Jg);
    sh_abs
        .eval(&format!(
            "analyze -sv12 {{{}}}\n\
             elaborate -top wdog\n\
             clock clk; reset {{!rst_n}}\n\
             abstract -counter cnt -threshold 8\n\
             set_engines informal-ic3; set_prove_time_limit 30s\n\
             prove -property wdog.a_bound_safe",
            sv.display()
        ))
        .unwrap();
    assert_eq!(prop_status(&sh_abs, "wdog.a_bound_safe").word(), "proven");
    assert!(verify_certifaiger_dir(&cert_dir) >= 1);

    // Concrete model also proves `a_bound_safe` (`abstract PROOF => concrete PROOF`) AND `a_step_by_one`!
    let sh_conc = Shell::new(Session::new(eng.clone(), dir.join("work_conc")), Flavor::Jg);
    sh_conc
        .eval(&format!(
            "analyze -sv12 {{{}}}\n\
             elaborate -top wdog\n\
             clock clk; reset {{!rst_n}}; set_prove_time_limit 30s\n\
             prove -property wdog.a_bound_safe\n\
             prove -property wdog.a_step_by_one",
            sv.display()
        ))
        .unwrap();
    assert_eq!(prop_status(&sh_conc, "wdog.a_bound_safe").word(), "proven");
    assert_eq!(prop_status(&sh_conc, "wdog.a_step_by_one").word(), "proven");

    // 2. Spurious abstract CEX on `a_step_by_one` (uses abstract counter jump) vs
    //    Genuine abstract CEX on `a_no_err_bug` (`force_err`)!
    sh_abs
        .eval("set_engines informal-bmc; prove -property wdog.a_step_by_one; prove -property wdog.a_no_err_bug")
        .unwrap();
    assert_eq!(prop_status(&sh_abs, "wdog.a_step_by_one").word(), "cex");
    assert_eq!(prop_status(&sh_abs, "wdog.a_no_err_bug").word(), "cex");

    let (abs_spur_btor, abs_spur_cert, abs_gen_btor, abs_gen_cert) = {
        let s = sh_abs.session.borrow();
        let i1 = s
            .props
            .iter()
            .position(|p| p.name == "wdog.a_step_by_one")
            .unwrap();
        let i2 = s
            .props
            .iter()
            .position(|p| p.name == "wdog.a_no_err_bug")
            .unwrap();
        (
            s.model_for(i1).unwrap(),
            s.props[i1].certificate.clone().unwrap(),
            s.model_for(i2).unwrap(),
            s.props[i2].certificate.clone().unwrap(),
        )
    };
    let (conc_spur_btor, conc_gen_btor) = {
        let s = sh_conc.session.borrow();
        let i1 = s
            .props
            .iter()
            .position(|p| p.name == "wdog.a_step_by_one")
            .unwrap();
        let i2 = s
            .props
            .iter()
            .position(|p| p.name == "wdog.a_no_err_bug")
            .unwrap();
        (s.model_for(i1).unwrap(), s.model_for(i2).unwrap())
    };
    let spur = concretize_cex_on_concrete_model(
        &abs_spur_btor,
        &abs_spur_cert,
        &conc_spur_btor,
        &eng,
        &dir.join("conc_spur"),
        Duration::from_secs(15),
    )
    .unwrap();
    assert!(
        matches!(spur, CexConcretization::Spurious { .. }),
        "{spur:?}"
    );

    let gen = concretize_cex_on_concrete_model(
        &abs_gen_btor,
        &abs_gen_cert,
        &conc_gen_btor,
        &eng,
        &dir.join("conc_gen"),
        Duration::from_secs(15),
    )
    .unwrap();
    assert!(matches!(gen, CexConcretization::Genuine { .. }), "{gen:?}");

    // 3. Liveness (`l2s`) under counter abstraction (fast-forward preserves `s_eventually`).
    let sh_live = Shell::new(Session::new(eng, dir.join("work_live")), Flavor::Jg);
    sh_live
        .eval(&format!(
            "analyze -sv12 {{{}}}\n\
             elaborate -top wdog\n\
             clock clk; reset {{!rst_n}}\n\
             abstract -counter cnt -threshold 8\n\
             set_prove_time_limit 30s\n\
             prove -property wdog.a_live_timeout",
            sv.display()
        ))
        .unwrap();
    assert_eq!(
        prop_status(&sh_live, "wdog.a_live_timeout").word(),
        "proven"
    );
}

#[test]
fn sram_memory_abstraction_soundness_concretization_ic3_sec_and_certifaiger() {
    let Some(eng) = core_engines() else { return };
    let dir = temp_dir("sram_mem_abs");

    // 8,192-word (65,536-bit) SRAM (> BLAST_WORDS = 4096, kept as unblasted Sort::Array!).
    let sv_ok = dir.join("sram_8k.sv");
    std::fs::write(
        &sv_ok,
        r#"
module sram_8k (
  input  logic        clk,
  input  logic        rst_n,
  input  logic        we,
  input  logic [12:0] waddr,
  input  logic [7:0]  wdata,
  input  logic [12:0] raddr,
  output logic        wr_seen_q,
  output logic [7:0]  rdata
);
  logic [7:0] mem [0:8191];
  logic [12:0] last_addr_q;
  logic [7:0]  last_data_q;

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      wr_seen_q   <= 1'b0;
      last_addr_q <= 13'd0;
      last_data_q <= 8'd0;
    end else if (we) begin
      mem[waddr]  <= wdata;
      wr_seen_q   <= 1'b1;
      last_addr_q <= waddr;
      last_data_q <= wdata;
    end
  end
  assign rdata = mem[raddr];

  // Control-plane invariant (holds even under free-read `-bbox_a 64`):
  a_ctrl_seen: assert property (@(posedge clk) disable iff (!rst_n)
    we |=> wr_seen_q);

  // Read-after-write coherence invariant over ALL 8,192 addresses:
  // Fails spuriously under `-bbox_a 64`, PROVES UNBOUNDED under `abstract -memory mem -slots 1`!
  a_raw_coherent: assert property (@(posedge clk) disable iff (!rst_n)
    (wr_seen_q && (raddr == last_addr_q)) |-> (rdata == last_data_q));
endmodule
"#,
    )
    .unwrap();

    // 1. Free-read SRAM abstraction (`elaborate -bbox_a 64`):
    //    `a_ctrl_seen` PROVES, while `a_raw_coherent` yields a SPURIOUS abstract CEX!
    let sh_bbox_a = Shell::new(
        Session::new(eng.clone(), dir.join("work_bbox_a")),
        Flavor::Jg,
    );
    sh_bbox_a
        .eval(&format!(
            "analyze -sv12 {{{}}}\n\
             elaborate -top sram_8k -bbox_a 64\n\
             clock clk; reset {{!rst_n}}; set_prove_time_limit 30s\n\
             prove -all",
            sv_ok.display()
        ))
        .unwrap();
    assert_eq!(
        prop_status(&sh_bbox_a, "sram_8k.a_ctrl_seen").word(),
        "proven"
    );
    assert_eq!(
        prop_status(&sh_bbox_a, "sram_8k.a_raw_coherent").word(),
        "cex"
    );

    // Concretize `-bbox_a` CEX on concrete 8192-word Sort::Array model -> detected as Spurious!
    let sh_conc = Shell::new(Session::new(eng.clone(), dir.join("work_conc")), Flavor::Jg);
    sh_conc
        .eval(&format!(
            "analyze -sv12 {{{}}}; elaborate -top sram_8k; clock clk; reset {{!rst_n}}",
            sv_ok.display()
        ))
        .unwrap();
    let (bbox_btor, bbox_cert) = {
        let s = sh_bbox_a.session.borrow();
        let idx = s
            .props
            .iter()
            .position(|p| p.name == "sram_8k.a_raw_coherent")
            .unwrap();
        (
            s.model_for(idx).unwrap(),
            s.props[idx].certificate.clone().unwrap(),
        )
    };
    let conc_btor = {
        let s = sh_conc.session.borrow();
        let idx = s
            .props
            .iter()
            .position(|p| p.name == "sram_8k.a_raw_coherent")
            .unwrap();
        s.model_for(idx).unwrap()
    };
    let res_spur = concretize_cex_on_concrete_model(
        &bbox_btor,
        &bbox_cert,
        &conc_btor,
        &eng,
        &dir.join("conc_sram_spur"),
        Duration::from_secs(20),
    )
    .unwrap();
    assert!(
        matches!(res_spur, CexConcretization::Spurious { .. }),
        "free-read -bbox_a RAW CEX must be detected as Spurious on concrete 8K SRAM: {res_spur:?}"
    );

    // 2. Reduced-address / tracked-address sound SRAM abstraction (`abstract -memory mem -slots 1`):
    //    Turns the 65,536-bit `Sort::Array` into 21 state bits (pure BitVec!) so `informal-ic3`
    //    PROVES `a_raw_coherent` UNBOUNDED and emits a Certifaiger witness circuit!
    let cert_dir = dir.join("certs_sram");
    let mut s_mem = Session::new(eng.clone(), dir.join("work_mem_abs"));
    s_mem.certificates = Some(cert_dir.clone());
    let sh_mem = Shell::new(s_mem, Flavor::Jg);
    sh_mem
        .eval(&format!(
            "analyze -sv12 {{{}}}\n\
             elaborate -top sram_8k\n\
             clock clk; reset {{!rst_n}}\n\
             abstract -memory mem -slots 1\n\
             set_engines informal-ic3; set_prove_time_limit 30s\n\
             prove -all",
            sv_ok.display()
        ))
        .unwrap();
    assert_eq!(prop_status(&sh_mem, "sram_8k.a_ctrl_seen").word(), "proven");
    assert_eq!(
        prop_status(&sh_mem, "sram_8k.a_raw_coherent").word(),
        "proven"
    );
    assert!(
        verify_certifaiger_dir(&cert_dir) >= 2,
        "tracked-address SRAM abstraction proofs must pass Certifaiger"
    );

    // 3. Genuine SRAM bug (corrupted write data `wdata ^ 8'h01`):
    //    Fails on tracked-address abstract model AND concretizes as Genuine on concrete 8K SRAM!
    let sv_bug = dir.join("sram_8k_bug.sv");
    std::fs::write(
        &sv_bug,
        r#"
module sram_8k_bug (
  input  logic        clk,
  input  logic        rst_n,
  input  logic        we,
  input  logic [12:0] waddr,
  input  logic [7:0]  wdata,
  input  logic [12:0] raddr,
  output logic        wr_seen_q,
  output logic [7:0]  rdata
);
  logic [7:0] mem [0:8191];
  logic [12:0] last_addr_q;
  logic [7:0]  last_data_q;

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      wr_seen_q   <= 1'b0;
      last_addr_q <= 13'd0;
      last_data_q <= 8'd0;
    end else if (we) begin
      mem[waddr]  <= wdata ^ 8'h01; // genuine write-corruption bug!
      wr_seen_q   <= 1'b1;
      last_addr_q <= waddr;
      last_data_q <= wdata;
    end
  end
  assign rdata = mem[raddr];

  a_raw_coherent: assert property (@(posedge clk) disable iff (!rst_n)
    (wr_seen_q && (raddr == last_addr_q)) |-> (rdata == last_data_q));
endmodule
"#,
    )
    .unwrap();
    let sh_bug_abs = Shell::new(
        Session::new(eng.clone(), dir.join("work_bug_abs")),
        Flavor::Jg,
    );
    sh_bug_abs
        .eval(&format!(
            "analyze -sv12 {{{}}}\n\
             elaborate -top sram_8k_bug\n\
             clock clk; reset {{!rst_n}}\n\
             abstract -memory mem -slots 1\n\
             prove -all",
            sv_bug.display()
        ))
        .unwrap();
    assert_eq!(
        prop_status(&sh_bug_abs, "sram_8k_bug.a_raw_coherent").word(),
        "cex"
    );
    let sh_bug_conc = Shell::new(
        Session::new(eng.clone(), dir.join("work_bug_conc")),
        Flavor::Jg,
    );
    sh_bug_conc
        .eval(&format!(
            "analyze -sv12 {{{}}}; elaborate -top sram_8k_bug; clock clk; reset {{!rst_n}}",
            sv_bug.display()
        ))
        .unwrap();
    let (bug_abs_btor, bug_abs_cert) = {
        let s = sh_bug_abs.session.borrow();
        (
            s.model_for(0).unwrap(),
            s.props[0].certificate.clone().unwrap(),
        )
    };
    let bug_conc_btor = sh_bug_conc.session.borrow().model_for(0).unwrap();
    let res_gen = concretize_cex_on_concrete_model(
        &bug_abs_btor,
        &bug_abs_cert,
        &bug_conc_btor,
        &eng,
        &dir.join("conc_sram_gen"),
        Duration::from_secs(20),
    )
    .unwrap();
    assert!(
        matches!(res_gen, CexConcretization::Genuine { .. }),
        "genuine SRAM write-corruption CEX must concretize on concrete 8K SRAM: {res_gen:?}"
    );

    // 4. SEC miter on small SRAM wrapper verifying equivalent read-mux refactoring.
    let sram_s1 = dir.join("sram_s1.sv");
    std::fs::write(
        &sram_s1,
        r#"
module sram_small (
  input  logic       clk, rst_n, we,
  input  logic [1:0] wa, ra,
  input  logic [3:0] wd,
  output logic [3:0] rd
);
  logic [3:0] mem [0:3];
  always_ff @(posedge clk) begin
    if (!rst_n) begin
      mem[0] <= 4'd0; mem[1] <= 4'd0; mem[2] <= 4'd0; mem[3] <= 4'd0;
    end else if (we) begin
      mem[wa] <= wd;
    end
  end
  assign rd = mem[ra];
endmodule
"#,
    )
    .unwrap();
    let sram_s2 = dir.join("sram_s2.sv");
    std::fs::write(
        &sram_s2,
        r#"
module sram_small (
  input  logic       clk, rst_n, we,
  input  logic [1:0] wa, ra,
  input  logic [3:0] wd,
  output logic [3:0] rd
);
  logic [3:0] r0, r1, r2, r3;
  always_ff @(posedge clk) begin
    if (!rst_n) begin
      r0 <= 4'd0; r1 <= 4'd0; r2 <= 4'd0; r3 <= 4'd0;
    end else if (we) begin
      if (wa == 2'd0) r0 <= wd;
      if (wa == 2'd1) r1 <= wd;
      if (wa == 2'd2) r2 <= wd;
      if (wa == 2'd3) r3 <= wd;
    end
  end
  assign rd = (ra == 2'd0) ? r0 : (ra == 2'd1) ? r1 : (ra == 2'd2) ? r2 : r3;
endmodule
"#,
    )
    .unwrap();
    let sh_sec = Shell::new(Session::new(eng, dir.join("work_sram_sec")), Flavor::Jg);
    sh_sec
        .eval(&format!(
            "check_sec -setup -spec {{{}}} -imp {{{}}} -clock clk -reset {{!rst_n}} -prove",
            sram_s1.display(),
            sram_s2.display()
        ))
        .unwrap();
    assert_eq!(
        sh_sec.session.borrow().sec.checks[0].status,
        SecStatus::Proven
    );
}
