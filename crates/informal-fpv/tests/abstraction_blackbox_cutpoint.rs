//! Integration tests for blackbox submodule and internal signal cutpoint
//! abstractions: soundness under IC3/PDR + Certifaiger, spurious vs genuine
//! CEX concretization, liveness preservation, and SEC miters.

mod common;

use common::{core_engines, prop_status, verify_certifaiger_dir};
use informal_engine::Certificate;
use informal_fpv::complexity::{concretize_cex_on_concrete_model, CexConcretization};
use informal_fpv::sec::SecStatus;
use informal_fpv::{Flavor, Session, Shell};
use std::path::PathBuf;
use std::time::Duration;

fn temp_dir(tag: &str) -> PathBuf {
    common::temp_dir("informal-abs-bbox", tag)
}

#[test]
fn blackbox_cutpoint_soundness_ic3_and_certifaiger_witness() {
    let Some(eng) = core_engines() else { return };
    let dir = temp_dir("bbox_cut_ic3_cert");

    let sv = dir.join("bbox_design.sv");
    std::fs::write(
        &sv,
        r#"
module heavy_alu (
  input  logic [7:0] x,
  input  logic [7:0] y,
  output logic [7:0] z
);
  assign z = (x * y) & 8'hFE; // always even!
endmodule

module top_ctrl (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       en,
  input  logic [7:0] a,
  input  logic [7:0] b,
  output logic       valid_q,
  output logic [7:0] res_q
);
  logic [7:0] alu_out;
  logic [7:0] mid_bus;
  heavy_alu u_alu (.x(a), .y(b), .z(alu_out));
  assign mid_bus = alu_out | 8'h02;

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      valid_q <= 1'b0;
      res_q   <= 8'd0;
    end else if (en) begin
      valid_q <= 1'b1;
      res_q   <= mid_bus;
    end else begin
      valid_q <= 1'b0;
    end
  end

  // Control invariant independent of ALU internals: holds under -bbox_m and stopat mid_bus!
  a_ctrl_ok: assert property (@(posedge clk) disable iff (!rst_n)
    !en |=> !valid_q);
  // Datapath invariant relying on ALU always producing an even output (bit 0 == 0):
  a_alu_even: assert property (@(posedge clk) disable iff (!rst_n)
    valid_q |-> (res_q[0] == 1'b0));
endmodule
"#,
    )
    .unwrap();

    // 1. Abstract model with blackboxed `heavy_alu` + `stopat mid_bus`:
    //    `a_ctrl_ok` MUST prove unbounded via IC3/PDR and emit a valid Certifaiger witness.
    let abs_certs = dir.join("certs_abs");
    let mut s_abs = Session::new(eng.clone(), dir.join("work_abs"));
    s_abs.certificates = Some(abs_certs.clone());
    let sh_abs = Shell::new(s_abs, Flavor::Jg);
    sh_abs
        .eval(&format!(
            "analyze -sv12 {{{}}}\n\
             elaborate -top top_ctrl -bbox_m heavy_alu\n\
             clock clk; reset {{!rst_n}}\n\
             stopat mid_bus\n\
             set_engines informal-ic3; set_prove_time_limit 30s\n\
             prove -property top_ctrl.a_ctrl_ok",
            sv.display()
        ))
        .unwrap();
    assert_eq!(prop_status(&sh_abs, "top_ctrl.a_ctrl_ok").word(), "proven");
    assert!(
        verify_certifaiger_dir(&abs_certs) >= 1,
        "blackbox + cutpoint proof must emit a Certifaiger-checked witness"
    );

    // 2. Soundness theorem check (`abstract PROOF => concrete PROOF`):
    //    Concrete model (no blackbox, no stopat) also proves BOTH `a_ctrl_ok` and `a_alu_even`!
    let conc_certs = dir.join("certs_conc");
    let mut s_conc = Session::new(eng, dir.join("work_conc"));
    s_conc.certificates = Some(conc_certs.clone());
    let sh_conc = Shell::new(s_conc, Flavor::Jg);
    sh_conc
        .eval(&format!(
            "analyze -sv12 {{{}}}\n\
             elaborate -top top_ctrl\n\
             clock clk; reset {{!rst_n}}\n\
             set_engines informal-ic3; set_prove_time_limit 30s\n\
             prove -all",
            sv.display()
        ))
        .unwrap();
    assert_eq!(prop_status(&sh_conc, "top_ctrl.a_ctrl_ok").word(), "proven");
    assert_eq!(
        prop_status(&sh_conc, "top_ctrl.a_alu_even").word(),
        "proven"
    );
    assert!(verify_certifaiger_dir(&conc_certs) >= 2);
}

#[test]
fn blackbox_cutpoint_cex_concretization_spurious_vs_genuine_and_sec_miter() {
    let Some(eng) = core_engines() else { return };
    let dir = temp_dir("bbox_cut_concretize");

    let sv = dir.join("concretize_dut.sv");
    std::fs::write(
        &sv,
        r#"
module helper_even (
  input  logic [3:0] x,
  output logic [3:0] y
);
  assign y = {x[2:0], 1'b0}; // always even
endmodule

module concretize_dut (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       go,
  input  logic       inject_bug,
  input  logic [3:0] din,
  output logic       valid_q,
  output logic [3:0] dout_q
);
  logic [3:0] even_val;
  helper_even u_even (.x(din), .y(even_val));

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      valid_q <= 1'b0;
      dout_q  <= 4'd0;
    end else if (go) begin
      valid_q <= 1'b1;
      dout_q  <= inject_bug ? 4'hF : even_val;
    end else begin
      valid_q <= 1'b0;
    end
  end

  // Property 1: holds on concrete design when `!inject_bug`, fails spuriously under -bbox_m helper_even!
  a_even_when_clean: assert property (@(posedge clk) disable iff (!rst_n)
    (go && !inject_bug) |=> (dout_q[0] == 1'b0));
  // Property 2: genuinely buggy on BOTH abstract and concrete designs when `inject_bug` is asserted!
  a_always_even_buggy: assert property (@(posedge clk) disable iff (!rst_n)
    valid_q |-> (dout_q[0] == 1'b0));
  // Property 3: liveness property preserved under blackbox abstraction (l2s)!
  a_live_idle: assert property (@(posedge clk) disable iff (!rst_n)
    (!go) |-> s_eventually !valid_q);
endmodule
"#,
    )
    .unwrap();

    // Concrete session to obtain unmodified concrete single-target Btor2 models.
    let sh_conc = Shell::new(Session::new(eng.clone(), dir.join("work_conc")), Flavor::Jg);
    sh_conc
        .eval(&format!(
            "analyze -sv12 {{{}}}; elaborate -top concretize_dut; clock clk; reset {{!rst_n}}",
            sv.display()
        ))
        .unwrap();

    // Abstract session with `-bbox_m helper_even` (blackbox turns `even_val` into unconstrained input).
    let sh_abs = Shell::new(Session::new(eng.clone(), dir.join("work_abs")), Flavor::Jg);
    sh_abs
        .eval(&format!(
            "analyze -sv12 {{{}}}\n\
             elaborate -top concretize_dut -bbox_m helper_even\n\
             clock clk; reset {{!rst_n}}; set_prove_time_limit 20s\n\
             prove -all",
            sv.display()
        ))
        .unwrap();

    // 1. Spurious abstract CEX on `a_even_when_clean`:
    //    Abstract model produces a CEX, which `concretize_cex_on_concrete_model` classifies as Spurious!
    assert_eq!(
        prop_status(&sh_abs, "concretize_dut.a_even_when_clean").word(),
        "cex"
    );
    let (abs_btor_spur, abs_cert_spur) = {
        let s = sh_abs.session.borrow();
        let idx = s
            .props
            .iter()
            .position(|p| p.name == "concretize_dut.a_even_when_clean")
            .unwrap();
        (
            s.model_for(idx).unwrap(),
            s.props[idx]
                .certificate
                .clone()
                .expect("abstract CEX trace"),
        )
    };
    let conc_btor_spur = {
        let s = sh_conc.session.borrow();
        let idx = s
            .props
            .iter()
            .position(|p| p.name == "concretize_dut.a_even_when_clean")
            .unwrap();
        s.model_for(idx).unwrap()
    };
    let res_spur = concretize_cex_on_concrete_model(
        &abs_btor_spur,
        &abs_cert_spur,
        &conc_btor_spur,
        &eng,
        &dir.join("conc_spur"),
        Duration::from_secs(15),
    )
    .unwrap();
    assert!(
        matches!(res_spur, CexConcretization::Spurious { .. }),
        "blackbox CEX on a_even_when_clean must be detected as Spurious, got {res_spur:?}"
    );

    // 2. Genuine abstract CEX on `a_always_even_buggy`:
    //    Run with `stopat even_val` and force `inject_bug` bug path; concretization verifies
    //    `CexConcretization::Genuine` via `certify::replay_unsafe` on the concrete AIG!
    let sv_genuine = dir.join("genuine_dut.sv");
    std::fs::write(
        &sv_genuine,
        r#"
module sub_const (input logic [3:0] x, output logic [3:0] y);
  assign y = x + 4'd1;
endmodule
module genuine_dut (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       trig,
  input  logic [3:0] din,
  output logic       bad_flag_q,
  output logic [3:0] sub_q
);
  logic [3:0] sub_out;
  sub_const u_sub (.x(din), .y(sub_out));
  always_ff @(posedge clk) begin
    if (!rst_n) begin
      bad_flag_q <= 1'b0;
      sub_q      <= 4'd0;
    end else begin
      bad_flag_q <= trig;
      sub_q      <= sub_out;
    end
  end
  a_no_bad_flag: assert property (@(posedge clk) disable iff (!rst_n) !bad_flag_q);
endmodule
"#,
    )
    .unwrap();
    let sh_g_conc = Shell::new(Session::new(eng.clone(), dir.join("work_gc")), Flavor::Jg);
    sh_g_conc
        .eval(&format!(
            "analyze -sv12 {{{}}}; elaborate -top genuine_dut; clock clk; reset {{!rst_n}}",
            sv_genuine.display()
        ))
        .unwrap();
    let sh_g_abs = Shell::new(Session::new(eng.clone(), dir.join("work_ga")), Flavor::Jg);
    sh_g_abs
        .eval(&format!(
            "analyze -sv12 {{{}}}\n\
             elaborate -top genuine_dut -bbox_i u_sub\n\
             clock clk; reset {{!rst_n}}; stopat sub_out\n\
             prove -all",
            sv_genuine.display()
        ))
        .unwrap();
    assert_eq!(
        prop_status(&sh_g_abs, "genuine_dut.a_no_bad_flag").word(),
        "cex"
    );
    let (g_abs_btor, g_abs_cert) = {
        let s = sh_g_abs.session.borrow();
        let idx = s
            .props
            .iter()
            .position(|p| p.name == "genuine_dut.a_no_bad_flag")
            .unwrap();
        assert!(s.props[idx].trace.is_some(), "VCD trace must be emitted");
        (
            s.model_for(idx).unwrap(),
            s.props[idx].certificate.clone().expect("CEX certificate"),
        )
    };
    let g_conc_btor = {
        let s = sh_g_conc.session.borrow();
        let idx = s
            .props
            .iter()
            .position(|p| p.name == "genuine_dut.a_no_bad_flag")
            .unwrap();
        s.model_for(idx).unwrap()
    };
    let res_gen = concretize_cex_on_concrete_model(
        &g_abs_btor,
        &g_abs_cert,
        &g_conc_btor,
        &eng,
        &dir.join("conc_gen"),
        Duration::from_secs(15),
    )
    .unwrap();
    assert!(
        matches!(
            res_gen,
            CexConcretization::Genuine {
                certificate: Certificate::Trace { .. },
                ..
            }
        ),
        "genuine abstract CEX must concretize cleanly on concrete model: {res_gen:?}"
    );

    // 3. Liveness (`l2s`) preserved under blackbox abstraction: `a_live_idle` proven!
    assert_eq!(
        prop_status(&sh_abs, "concretize_dut.a_live_idle").word(),
        "proven"
    );

    // 4. SEC miter verifying concrete design vs structurally refactored submodule.
    let sv_ref = dir.join("ref_dut.sv");
    std::fs::write(
        &sv_ref,
        r#"
module concretize_dut (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       go,
  input  logic       inject_bug,
  input  logic [3:0] din,
  output logic       valid_q,
  output logic [3:0] dout_q
);
  always_ff @(posedge clk) begin
    if (!rst_n) begin
      valid_q <= 1'b0;
      dout_q  <= 4'd0;
    end else if (go) begin
      valid_q <= 1'b1;
      dout_q  <= inject_bug ? 4'hF : (din << 1);
    end else begin
      valid_q <= 1'b0;
    end
  end
endmodule
"#,
    )
    .unwrap();
    let sh_sec = Shell::new(Session::new(eng, dir.join("work_sec_bbox")), Flavor::Jg);
    sh_sec
        .eval(&format!(
            "check_sec -setup -spec {{{}}} -imp {{{}}} -clock clk -reset {{!rst_n}} -prove",
            sv.display(),
            sv_ref.display()
        ))
        .unwrap();
    assert!(sh_sec
        .session
        .borrow()
        .sec
        .checks
        .iter()
        .all(|c| c.status == SecStatus::Proven));
}
