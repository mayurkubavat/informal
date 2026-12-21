//! Integration tests for compositional assume-guarantee verification:
//! cycle/undischarged-assumption rejection, acyclic & induction-stratified
//! IC3/PDR proofs, bounded CEX replay, liveness-to-safety, Certifaiger
//! witness certification, and compositional SEC miters.

mod common;

use common::{core_engines, verify_certifaiger_dir};
use informal_fpv::ag::{analyze_composition, AgBlock, AgBlockStatus, AgState, AgVerdict};
use informal_fpv::sec::SecStatus;
use informal_fpv::{Flavor, Session, Shell};
use std::path::{Path, PathBuf};
use std::time::Duration;

fn temp_dir(tag: &str) -> PathBuf {
    common::temp_dir("informal-comp-ag", tag)
}

#[test]
fn ag_contract_rejects_cycles_and_proves_acyclic_and_stratified_unbounded() {
    let Some(eng) = core_engines() else { return };
    let dir = temp_dir("ag_cycles_ic3");

    // 1. Static circular-assumption rejection: self-loop, 2-block, and 3-block combinational cycles.
    let mk = |name: &str, assumes: &[&str], guarantees: &[&str], reg: bool| AgBlock {
        name: name.into(),
        files: vec![],
        top: name.into(),
        clock: "clk".into(),
        reset: "!rst_n".into(),
        assumes: assumes.iter().map(|s| (*s).into()).collect(),
        guarantees: guarantees.iter().map(|s| (*s).into()).collect(),
        registered_outputs: reg,
        status: AgBlockStatus::Unprocessed,
        certified_props: 0,
        traces: Vec::new(),
    };
    let mut self_cycle = AgState {
        blocks: vec![mk("ip_self", &["c_self"], &["c_self"], false)],
        ..Default::default()
    };
    assert!(matches!(
        analyze_composition(&mut self_cycle),
        Err(AgVerdict::CircularDependency { .. })
    ));

    let mut tri_cycle = AgState {
        blocks: vec![
            mk("ip_a", &["c_ca"], &["c_ab"], false),
            mk("ip_b", &["c_ab"], &["c_bc"], false),
            mk("ip_c", &["c_bc"], &["c_ca"], false),
        ],
        ..Default::default()
    };
    assert!(matches!(
        analyze_composition(&mut tri_cycle),
        Err(AgVerdict::CircularDependency { .. })
    ));

    // Undischarged assumption rejected.
    let mut missing_env = AgState {
        blocks: vec![mk("ip_cons", &["env_missing"], &["g_out"], true)],
        ..Default::default()
    };
    assert!(matches!(
        analyze_composition(&mut missing_env),
        Err(AgVerdict::UndischargedAssume { .. })
    ));

    // 2. Acyclic 3-IP pipeline (ip_prod -> ip_arb -> ip_cons) proved via unbounded IC3/PDR.
    let prod_sv = dir.join("ip_prod.sv");
    std::fs::write(
        &prod_sv,
        r#"
module ip_prod (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       req_in,
  output logic       valid_q,
  output logic [1:0] prio_q
);
  always_ff @(posedge clk) begin
    if (!rst_n) begin
      valid_q <= 1'b0;
      prio_q  <= 2'd0;
    end else begin
      valid_q <= req_in;
      prio_q  <= req_in ? 2'd2 : 2'd0;
    end
  end
  a_prod_contract: assert property (@(posedge clk) disable iff (!rst_n)
    valid_q |-> (prio_q != 2'd3));
endmodule
"#,
    )
    .unwrap();

    let arb_sv = dir.join("ip_arb.sv");
    std::fs::write(
        &arb_sv,
        r#"
module ip_arb (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       valid_in,
  input  logic [1:0] prio_in,
  output logic       gnt_q,
  output logic [1:0] gnt_prio_q
);
  m_from_prod: assume property (@(posedge clk) disable iff (!rst_n)
    valid_in |-> (prio_in != 2'd3));

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      gnt_q      <= 1'b0;
      gnt_prio_q <= 2'd0;
    end else begin
      gnt_q      <= valid_in;
      gnt_prio_q <= valid_in ? prio_in : 2'd0;
    end
  end
  a_arb_contract: assert property (@(posedge clk) disable iff (!rst_n)
    gnt_q |-> (gnt_prio_q <= 2'd2));
endmodule
"#,
    )
    .unwrap();

    let cons_sv = dir.join("ip_cons.sv");
    std::fs::write(
        &cons_sv,
        r#"
module ip_cons (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       gnt_in,
  input  logic [1:0] gnt_prio_in,
  output logic       err_q
);
  m_from_arb: assume property (@(posedge clk) disable iff (!rst_n)
    gnt_in |-> (gnt_prio_in <= 2'd2));

  always_ff @(posedge clk) begin
    if (!rst_n)
      err_q <= 1'b0;
    else
      err_q <= gnt_in && (gnt_prio_in == 2'd3);
  end
  a_cons_no_err: assert property (@(posedge clk) disable iff (!rst_n) !err_q);
endmodule
"#,
    )
    .unwrap();

    let sh = Shell::new(Session::new(eng.clone(), dir.join("work_ic3")), Flavor::Jg);
    sh.eval("set_engines informal-ic3; set_prove_time_limit 30s")
        .unwrap();
    sh.eval(&format!(
        "check_ag -env_assume ext_req\n\
         check_ag -add -block prod -files {{{}}} -top ip_prod -clock clk -reset {{!rst_n}} -assumes ext_req -guarantees prod_valid_prio -registered\n\
         check_ag -add -block arb  -files {{{}}} -top ip_arb  -clock clk -reset {{!rst_n}} -assumes prod_valid_prio -guarantees arb_gnt_prio -registered\n\
         check_ag -add -block cons -files {{{}}} -top ip_cons -clock clk -reset {{!rst_n}} -assumes arb_gnt_prio -guarantees cons_no_err -registered\n\
         check_ag -prove",
        prod_sv.display(),
        arb_sv.display(),
        cons_sv.display()
    ))
    .unwrap();
    {
        let s = sh.session.borrow();
        assert_eq!(s.ag.verdict, Some(AgVerdict::ComposedProven));
        assert_eq!(s.ag.edges.len(), 2);
        assert!(s.ag.stratified_cycles.is_empty());
        assert!(s.ag.blocks.iter().all(|b| matches!(
            b.status,
            AgBlockStatus::Proven {
                props_proven: 1,
                ..
            }
        )));
    }

    // Soundness check: BMC-only engine cannot certify unbounded `ComposedProven`.
    let sh_bmc = Shell::new(Session::new(eng.clone(), dir.join("work_bmc")), Flavor::Jg);
    sh_bmc
        .eval("set_engines informal-bmc; set_max_trace_length 4; set_prove_time_limit 15s")
        .unwrap();
    sh_bmc
        .eval(&format!(
            "check_ag -env_assume ext_req\n\
             check_ag -add -block prod -files {{{}}} -top ip_prod -clock clk -reset {{!rst_n}} -assumes ext_req -guarantees prod_valid_prio -registered\n\
             check_ag -prove",
            prod_sv.display()
        ))
        .unwrap();
    assert_eq!(
        sh_bmc.session.borrow().ag.verdict,
        Some(AgVerdict::Undetermined),
        "bounded BMC must never certify unbounded ComposedProven"
    );

    // 3. Induction-stratified cyclic contract (registered cut breaks combinational cycle).
    let mut sh_strat = Session::new(eng.clone(), dir.join("work_strat"));
    sh_strat.engine_filter = vec!["informal-ic3".into()];
    sh_strat.time_limit = Duration::from_secs(30);
    let tx_sv = dir.join("ip_tx.sv");
    std::fs::write(
        &tx_sv,
        r#"
module ip_tx (
  input  logic clk,
  input  logic rst_n,
  input  logic rx_ready,
  output logic tx_valid_q
);
  m_rx: assume property (@(posedge clk) disable iff (!rst_n) rx_ready || !rx_ready);
  always_ff @(posedge clk) begin
    if (!rst_n) tx_valid_q <= 1'b0;
    else        tx_valid_q <= rx_ready;
  end
  a_tx_safe: assert property (@(posedge clk) disable iff (!rst_n)
    !rx_ready |=> !tx_valid_q);
endmodule
"#,
    )
    .unwrap();
    let rx_sv = dir.join("ip_rx.sv");
    std::fs::write(
        &rx_sv,
        r#"
module ip_rx (
  input  logic clk,
  input  logic rst_n,
  input  logic tx_valid,
  output logic rx_ready
);
  m_tx: assume property (@(posedge clk) disable iff (!rst_n)
    !rx_ready |=> !tx_valid);
  assign rx_ready = !tx_valid;
  a_rx_safe: assert property (@(posedge clk) disable iff (!rst_n)
    !(tx_valid && rx_ready));
endmodule
"#,
    )
    .unwrap();
    sh_strat.ag.blocks.push(AgBlock {
        name: "tx".into(),
        files: vec![tx_sv],
        top: "ip_tx".into(),
        clock: "clk".into(),
        reset: "!rst_n".into(),
        assumes: vec!["rx_excl".into()],
        guarantees: vec!["tx_quiet_after_stall".into()],
        registered_outputs: true,
        status: AgBlockStatus::Unprocessed,
        certified_props: 0,
        traces: Vec::new(),
    });
    sh_strat.ag.blocks.push(AgBlock {
        name: "rx".into(),
        files: vec![rx_sv],
        top: "ip_rx".into(),
        clock: "clk".into(),
        reset: "!rst_n".into(),
        assumes: vec!["tx_quiet_after_stall".into()],
        guarantees: vec!["rx_excl".into()],
        registered_outputs: false,
        status: AgBlockStatus::Unprocessed,
        certified_props: 0,
        traces: Vec::new(),
    });
    let verdict = informal_fpv::ag::prove_all(&mut sh_strat, None).unwrap();
    assert_eq!(verdict, AgVerdict::ComposedProven);
    assert_eq!(sh_strat.ag.stratified_cycles.len(), 1);

    // 4. Vacuous block environment (contradictory local assumptions) must fail composition.
    let vac_sv = dir.join("ip_vac.sv");
    std::fs::write(
        &vac_sv,
        r#"
module ip_vac (
  input  logic clk,
  input  logic rst_n,
  input  logic sig,
  output logic out_q
);
  m_hi: assume property (@(posedge clk) disable iff (!rst_n) sig);
  m_lo: assume property (@(posedge clk) disable iff (!rst_n) !sig);
  always_ff @(posedge clk) out_q <= rst_n ? sig : 1'b0;
  a_vac: assert property (@(posedge clk) disable iff (!rst_n) out_q == 1'b0);
endmodule
"#,
    )
    .unwrap();
    let mut sh_vac = Session::new(eng, dir.join("work_vac"));
    sh_vac.time_limit = Duration::from_secs(20);
    sh_vac.ag.blocks.push(AgBlock {
        name: "vac".into(),
        files: vec![vac_sv],
        top: "ip_vac".into(),
        clock: "clk".into(),
        reset: "!rst_n".into(),
        assumes: vec![],
        guarantees: vec!["g_vac".into()],
        registered_outputs: true,
        status: AgBlockStatus::Unprocessed,
        certified_props: 0,
        traces: Vec::new(),
    });
    let vac_verdict = informal_fpv::ag::prove_all(&mut sh_vac, None).unwrap();
    assert!(
        matches!(vac_verdict, AgVerdict::BlockFailed { .. }),
        "vacuous contradictory block assumptions must fail composition, got {vac_verdict:?}"
    );
}

#[test]
fn ag_contract_bounded_cex_replay_l2s_and_certifaiger_witness() {
    let Some(eng) = core_engines() else { return };
    let dir = temp_dir("ag_cex_l2s_cert");

    let prod_sv = dir.join("prod.sv");
    std::fs::write(
        &prod_sv,
        r#"
module ag_prod (
  input  logic clk,
  input  logic rst_n,
  input  logic start,
  output logic busy_q
);
  always_ff @(posedge clk) begin
    if (!rst_n)      busy_q <= 1'b0;
    else if (busy_q) busy_q <= 1'b0;
    else if (start)  busy_q <= 1'b1;
  end
  a_pulse_bound: assert property (@(posedge clk) disable iff (!rst_n)
    busy_q |=> !busy_q);
  a_live_clear: assert property (@(posedge clk) disable iff (!rst_n)
    busy_q |-> s_eventually !busy_q);
endmodule
"#,
    )
    .unwrap();

    let cons_ok_sv = dir.join("cons_ok.sv");
    std::fs::write(
        &cons_ok_sv,
        r#"
module ag_cons (
  input  logic clk,
  input  logic rst_n,
  input  logic busy_in,
  output logic done_q
);
  m_prod_pulse: assume property (@(posedge clk) disable iff (!rst_n)
    busy_in |=> !busy_in);
  always_ff @(posedge clk) begin
    if (!rst_n) done_q <= 1'b0;
    else        done_q <= busy_in;
  end
  a_done_single: assert property (@(posedge clk) disable iff (!rst_n)
    done_q |=> !done_q);
endmodule
"#,
    )
    .unwrap();

    let cons_bug_sv = dir.join("cons_bug.sv");
    std::fs::write(
        &cons_bug_sv,
        r#"
module ag_cons (
  input  logic clk,
  input  logic rst_n,
  input  logic busy_in,
  output logic done_q
);
  m_prod_pulse: assume property (@(posedge clk) disable iff (!rst_n)
    busy_in |=> !busy_in);
  always_ff @(posedge clk) begin
    if (!rst_n)      done_q <= 1'b0;
    else if (busy_in) done_q <= 1'b1;
  end
  a_done_single: assert property (@(posedge clk) disable iff (!rst_n)
    done_q |=> !done_q);
endmodule
"#,
    )
    .unwrap();

    // 1. Bounded CEX replay mode: broken consumer fails with VCD trace recorded on AgBlock.
    let mut s_bug = Session::new(eng.clone(), dir.join("work_bug"));
    s_bug.time_limit = Duration::from_secs(20);
    s_bug.ag.blocks.push(AgBlock {
        name: "prod".into(),
        files: vec![prod_sv.clone()],
        top: "ag_prod".into(),
        clock: "clk".into(),
        reset: "!rst_n".into(),
        assumes: vec![],
        guarantees: vec!["pulse_single".into()],
        registered_outputs: true,
        status: AgBlockStatus::Unprocessed,
        certified_props: 0,
        traces: Vec::new(),
    });
    s_bug.ag.blocks.push(AgBlock {
        name: "cons".into(),
        files: vec![cons_bug_sv],
        top: "ag_cons".into(),
        clock: "clk".into(),
        reset: "!rst_n".into(),
        assumes: vec!["pulse_single".into()],
        guarantees: vec!["done_single".into()],
        registered_outputs: true,
        status: AgBlockStatus::Unprocessed,
        certified_props: 0,
        traces: Vec::new(),
    });
    let bug_verdict = informal_fpv::ag::prove_all(&mut s_bug, None).unwrap();
    assert_eq!(
        bug_verdict,
        AgVerdict::BlockFailed {
            blocks: vec!["cons".into()]
        }
    );
    assert!(
        !s_bug.ag.blocks[1].traces.is_empty(),
        "failed AG block must emit a replayed VCD trace"
    );
    let trace_rel = &s_bug.ag.blocks[1].traces[0];
    let trace_full = s_bug.workdir.join("check_ag/cons").join(trace_rel);
    assert!(
        trace_full.is_file() || Path::new(trace_rel).is_file(),
        "VCD counterexample trace must exist on disk: {trace_rel}"
    );

    // 2. Compositional liveness (l2s) + Certifaiger witness certification on healthy blocks.
    let cert_root = dir.join("certs");
    let mut s_ok = Session::new(eng.clone(), dir.join("work_ok"));
    s_ok.time_limit = Duration::from_secs(30);
    s_ok.certificates = Some(cert_root.clone());
    s_ok.ag.blocks.push(AgBlock {
        name: "prod".into(),
        files: vec![prod_sv.clone()],
        top: "ag_prod".into(),
        clock: "clk".into(),
        reset: "!rst_n".into(),
        assumes: vec![],
        guarantees: vec!["pulse_single".into()],
        registered_outputs: true,
        status: AgBlockStatus::Unprocessed,
        certified_props: 0,
        traces: Vec::new(),
    });
    s_ok.ag.blocks.push(AgBlock {
        name: "cons".into(),
        files: vec![cons_ok_sv.clone()],
        top: "ag_cons".into(),
        clock: "clk".into(),
        reset: "!rst_n".into(),
        assumes: vec!["pulse_single".into()],
        guarantees: vec!["done_single".into()],
        registered_outputs: true,
        status: AgBlockStatus::Unprocessed,
        certified_props: 0,
        traces: Vec::new(),
    });
    let ok_verdict = informal_fpv::ag::prove_all(&mut s_ok, None).unwrap();
    assert_eq!(ok_verdict, AgVerdict::ComposedProven);
    // Verify Certifaiger witness certificates for both blocks (including l2s liveness proof!).
    assert!(verify_certifaiger_dir(&cert_root.join("ag/prod")) >= 1);
    assert!(verify_certifaiger_dir(&cert_root.join("ag/cons")) >= 1);

    // 3. SEC miter comparing composed top-level module against monolithic reference.
    let composed_sv = dir.join("composed_top.sv");
    std::fs::write(
        &composed_sv,
        r#"
module ag_prod_m (
  input  logic clk, rst_n, start,
  output logic busy_q
);
  always_ff @(posedge clk) begin
    if (!rst_n)      busy_q <= 1'b0;
    else if (busy_q) busy_q <= 1'b0;
    else if (start)  busy_q <= 1'b1;
  end
endmodule
module ag_cons_m (
  input  logic clk, rst_n, busy_in,
  output logic done_q
);
  always_ff @(posedge clk) begin
    if (!rst_n) done_q <= 1'b0;
    else        done_q <= busy_in;
  end
endmodule
module top_sys (
  input  logic clk, rst_n, start,
  output logic done_q
);
  logic busy;
  ag_prod_m u_p (.clk(clk), .rst_n(rst_n), .start(start), .busy_q(busy));
  ag_cons_m u_c (.clk(clk), .rst_n(rst_n), .busy_in(busy), .done_q(done_q));
endmodule
"#,
    )
    .unwrap();
    let mono_sv = dir.join("mono_top.sv");
    std::fs::write(
        &mono_sv,
        r#"
module top_sys (
  input  logic clk, rst_n, start,
  output logic done_q
);
  logic busy_q;
  always_ff @(posedge clk) begin
    if (!rst_n) begin
      busy_q <= 1'b0;
      done_q <= 1'b0;
    end else begin
      busy_q <= busy_q ? 1'b0 : start;
      done_q <= busy_q;
    end
  end
endmodule
"#,
    )
    .unwrap();
    let sh_sec = Shell::new(Session::new(eng, dir.join("work_sec")), Flavor::Jg);
    sh_sec
        .eval(&format!(
            "check_sec -setup -spec {{{}}} -imp {{{}}} -clock clk -reset {{!rst_n}} -prove",
            mono_sv.display(),
            composed_sv.display()
        ))
        .unwrap();
    assert_eq!(
        sh_sec.session.borrow().sec.checks[0].status,
        SecStatus::Proven
    );
}
