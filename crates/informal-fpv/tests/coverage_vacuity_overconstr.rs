//! Integration tests for formal COI structural coverage, assertion & SEC mutant
//! fault-injection coverage, vacuity detection, and automated over-constraint
//! detection (conflicts, 2QBF dead-end trap states, and vacuous fairness).

mod common;

use common::{core_engines, prop_status, verify_certifaiger_dir};
use informal_fpv::cov::{CovModel, CovStatus};
use informal_fpv::sec::MutantBatchReport;
use informal_fpv::{Fairness, Flavor, Session, Shell, Status, Vacuity};
use std::path::{Path, PathBuf};

fn temp_dir(tag: &str) -> PathBuf {
    common::temp_dir("informal-cov-vac", tag)
}

#[test]
fn coi_structural_and_mutation_fault_coverage_bounded_ic3_sec_and_certifaiger() {
    let Some(eng) = core_engines() else { return };
    let dir = temp_dir("coi_mut_cov");

    // Golden RTL with observed datapath (`ctrl_q`, `out_q`) and an unobserved shadow flop (`dead_shadow_q`).
    let golden_sv = dir.join("fsm_cov.sv");
    std::fs::write(
        &golden_sv,
        r#"
module fsm_cov (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       req,
  input  logic [3:0] din,
  output logic       valid_q,
  output logic [3:0] dout_q
);
  logic [3:0] dead_shadow_q;
  always_ff @(posedge clk) begin
    if (!rst_n) begin
      valid_q       <= 1'b0;
      dout_q        <= 4'd0;
      dead_shadow_q <= 4'd0;
    end else begin
      valid_q       <= req;
      dout_q        <= req ? (din ^ 4'h3) : dout_q;
      dead_shadow_q <= din + 4'd1; // outside assertion COI!
    end
  end

  a_valid_tracks_req: assert property (@(posedge clk) disable iff (!rst_n)
    req |=> valid_q);
  a_data_xforms: assert property (@(posedge clk) disable iff (!rst_n)
    req |=> (dout_q == ($past(din) ^ 4'h3)));
endmodule
"#,
    )
    .unwrap();

    // 1. COI structural coverage + prove-based proof core + IC3/PDR + Certifaiger!
    let cdir = dir.join("certs_coi");
    let mut s_cov = Session::new(eng.clone(), dir.join("work_coi"));
    s_cov.certificates = Some(cdir.clone());
    let sh_cov = Shell::new(s_cov, Flavor::Jg);
    sh_cov
        .eval(&format!(
            "analyze -sv12 {{{}}}\n\
             elaborate -top fsm_cov\n\
             clock clk; reset {{!rst_n}}\n\
             set_engines informal-ic3; set_prove_time_limit 30s\n\
             prove -all\n\
             check_cov -init -model coi -enable_prove_based_proof_core\n\
             check_cov -measure",
            golden_sv.display()
        ))
        .unwrap();
    assert_eq!(
        prop_status(&sh_cov, "fsm_cov.a_valid_tracks_req").word(),
        "proven"
    );
    assert_eq!(
        prop_status(&sh_cov, "fsm_cov.a_data_xforms").word(),
        "proven"
    );
    assert!(verify_certifaiger_dir(&cdir) >= 2);
    {
        let sess = sh_cov.session.borrow();
        let coi_items: Vec<_> = sess
            .cov
            .items
            .iter()
            .filter(|it| it.model == CovModel::Coi)
            .collect();
        assert!(
            coi_items
                .iter()
                .any(|it| it.name.contains("dout_q") && it.status == CovStatus::Covered),
            "observed register dout_q must be COI-covered: {coi_items:?}"
        );
        assert!(
            coi_items
                .iter()
                .any(|it| it.name.contains("dead_shadow_q") && it.status == CovStatus::Uncovered),
            "unobserved register dead_shadow_q must be COI-uncovered: {coi_items:?}"
        );
    }

    // 2. Assertion-based mutation fault-injection coverage:
    //    - Stuck-at-0 mutant on `valid_q` -> KILLED by `a_valid_tracks_req` (bounded CEX + VCD!)
    //    - Inverted-condition mutant (`!req` instead of `req`) -> KILLED by `a_data_xforms`!
    //    - Shadow-only mutant (`dead_shadow_q <= 4'hF`) -> SURVIVES assertion suite (not in COI)!
    let mut_sa0 = dir.join("mut_sa0.sv");
    std::fs::write(
        &mut_sa0,
        r#"
module fsm_cov (
  input  logic clk, rst_n, req,
  input  logic [3:0] din,
  output logic valid_q,
  output logic [3:0] dout_q
);
  logic [3:0] dead_shadow_q;
  always_ff @(posedge clk) begin
    if (!rst_n) begin
      valid_q <= 1'b0; dout_q <= 4'd0; dead_shadow_q <= 4'd0;
    end else begin
      valid_q <= 1'b0; // stuck-at-0 fault!
      dout_q <= req ? (din ^ 4'h3) : dout_q;
      dead_shadow_q <= din + 4'd1;
    end
  end
  a_valid_tracks_req: assert property (@(posedge clk) disable iff (!rst_n) req |=> valid_q);
  a_data_xforms: assert property (@(posedge clk) disable iff (!rst_n) req |=> (dout_q == ($past(din) ^ 4'h3)));
endmodule
"#,
    )
    .unwrap();
    let mut_inv = dir.join("mut_inv.sv");
    std::fs::write(
        &mut_inv,
        r#"
module fsm_cov (
  input  logic clk, rst_n, req,
  input  logic [3:0] din,
  output logic valid_q,
  output logic [3:0] dout_q
);
  logic [3:0] dead_shadow_q;
  always_ff @(posedge clk) begin
    if (!rst_n) begin
      valid_q <= 1'b0; dout_q <= 4'd0; dead_shadow_q <= 4'd0;
    end else begin
      valid_q <= req;
      dout_q <= (!req) ? (din ^ 4'h3) : dout_q; // inverted-condition fault!
      dead_shadow_q <= din + 4'd1;
    end
  end
  a_valid_tracks_req: assert property (@(posedge clk) disable iff (!rst_n) req |=> valid_q);
  a_data_xforms: assert property (@(posedge clk) disable iff (!rst_n) req |=> (dout_q == ($past(din) ^ 4'h3)));
endmodule
"#,
    )
    .unwrap();
    let mut_surv = dir.join("mut_surv.sv");
    std::fs::write(
        &mut_surv,
        r#"
module fsm_cov (
  input  logic clk, rst_n, req,
  input  logic [3:0] din,
  output logic valid_q,
  output logic [3:0] dout_q
);
  logic [3:0] dead_shadow_q;
  always_ff @(posedge clk) begin
    if (!rst_n) begin
      valid_q <= 1'b0; dout_q <= 4'd0; dead_shadow_q <= 4'd0;
    end else begin
      valid_q <= req;
      dout_q <= req ? (din ^ 4'h3) : dout_q;
      dead_shadow_q <= 4'hF; // stuck-at-1 on unobserved shadow register -> survives!
    end
  end
  a_valid_tracks_req: assert property (@(posedge clk) disable iff (!rst_n) req |=> valid_q);
  a_data_xforms: assert property (@(posedge clk) disable iff (!rst_n) req |=> (dout_q == ($past(din) ^ 4'h3)));
endmodule
"#,
    )
    .unwrap();

    let run_mutant = |tag: &str, path: &Path| -> (bool, bool) {
        let sh = Shell::new(Session::new(eng.clone(), dir.join(tag)), Flavor::Jg);
        sh.eval(&format!(
            "analyze -sv12 {{{}}}; elaborate -top fsm_cov; clock clk; reset {{!rst_n}}; prove -all",
            path.display()
        ))
        .unwrap();
        let s = sh.session.borrow();
        let killed = s
            .props
            .iter()
            .any(|p| matches!(p.status, Status::Cex { .. }));
        let has_trace = s.props.iter().any(|p| p.trace.is_some());
        (killed, has_trace)
    };
    let (sa0_killed, sa0_trace) = run_mutant("m_sa0", &mut_sa0);
    let (inv_killed, inv_trace) = run_mutant("m_inv", &mut_inv);
    let (surv_killed, _) = run_mutant("m_surv", &mut_surv);
    assert!(
        sa0_killed && sa0_trace,
        "stuck-at-0 mutant must be killed with VCD"
    );
    assert!(
        inv_killed && inv_trace,
        "inverted-condition mutant must be killed with VCD"
    );
    assert!(
        !surv_killed,
        "unobserved shadow mutant survives assertion suite (COI gap)"
    );

    // 3. SEC mutant batch miter (`check_sec -mutants`): classifies equivalent vs killed mutants!
    let batch_json = dir.join("mut_batch.json");
    let batch_doc = serde_json::json!({
        "top_module": "fsm_cov",
        "spec_file": golden_sv.display().to_string(),
        "clock": "clk",
        "reset_expr": "!rst_n",
        "assumes": [],
        "lec_first": true,
        "trim_ratio": 0.5,
        "time_limit_secs": 30,
        "mutants": [
            { "id": 1, "imp_file": mut_sa0.display().to_string(), "operator": "stuck_at_0" },
            { "id": 2, "imp_file": mut_inv.display().to_string(), "operator": "invert_cond" },
            { "id": 3, "imp_file": mut_surv.display().to_string(), "operator": "shadow_equiv" }
        ]
    });
    std::fs::write(
        &batch_json,
        serde_json::to_string_pretty(&batch_doc).unwrap(),
    )
    .unwrap();
    let sh_batch = Shell::new(Session::new(eng, dir.join("work_batch")), Flavor::Jg);
    let json_out = sh_batch
        .eval(&format!("check_sec -mutants {{{}}}", batch_json.display()))
        .unwrap();
    let rep: MutantBatchReport = serde_json::from_str(&json_out).unwrap();
    assert_eq!(
        rep.non_equiv_cex, 2,
        "stuck-at-0 and inverted-cond must be non_equiv_cex: {rep:?}"
    );
    assert_eq!(
        rep.eq_lec_strict + rep.eq_sec_strict,
        1,
        "shadow-only mutant must be proven output-equivalent: {rep:?}"
    );
}

#[test]
fn vacuity_and_automated_overconstraint_detection_conflict_deadend_and_fairness() {
    let Some(eng) = core_engines() else { return };
    let dir = temp_dir("vac_overconstr");

    // 1. Vacuity detection (non-vacuous vs dead antecedent vacuous + witness VCD + Certifaiger).
    let vac_sv = dir.join("vac_dut.sv");
    std::fs::write(
        &vac_sv,
        r#"
module vac_dut (
  input  logic       clk,
  input  logic       rst,
  input  logic       req,
  input  logic       en,
  output logic       ack_q,
  output logic [2:0] cnt_q
);
  always_ff @(posedge clk) begin
    if (rst) begin
      ack_q <= 1'b0;
      cnt_q <= 3'd0;
    end else begin
      ack_q <= req;
      if (en) cnt_q <= cnt_q + 3'd1;
    end
  end

  a_nonvac: assert property (@(posedge clk) disable iff (rst) req |=> ack_q);
  a_dead_ant: assert property (@(posedge clk) disable iff (rst) (req && !req) |=> ack_q);
  a_cnt_small: assert property (@(posedge clk) disable iff (rst) cnt_q <= 3'd2);
endmodule
"#,
    )
    .unwrap();

    let cdir_clean = dir.join("certs_clean");
    let mut s_clean = Session::new(eng.clone(), dir.join("work_clean"));
    s_clean.certificates = Some(cdir_clean.clone());
    let sh = Shell::new(s_clean, Flavor::Jg);
    sh.eval(&format!(
        "analyze -sv12 {{{}}}\n\
         elaborate -top vac_dut -create_related_covers {{precondition witness}}\n\
         clock clk; reset -expression {{rst}}\n\
         set_engines informal-ic3; set_prove_time_limit 30s\n\
         prove -property vac_dut.a_nonvac\n\
         prove -property vac_dut.a_dead_ant",
        vac_sv.display()
    ))
    .unwrap();
    {
        let sess = sh.session.borrow();
        let p_ok = sess
            .props
            .iter()
            .find(|p| p.name == "vac_dut.a_nonvac")
            .unwrap();
        let p_vac = sess
            .props
            .iter()
            .find(|p| p.name == "vac_dut.a_dead_ant")
            .unwrap();
        assert_eq!(p_ok.status.word(), "proven");
        assert_eq!(p_ok.vacuity, Some(Vacuity::NonVacuous));
        assert!(
            p_ok.witness_trace.is_some(),
            "witness VCD must be emitted for non-vacuous proof"
        );
        assert_eq!(p_vac.status.word(), "proven");
        assert_eq!(p_vac.vacuity, Some(Vacuity::Vacuous));
    }
    assert!(verify_certifaiger_dir(&cdir_clean) >= 1);

    // 2. Automated over-constraint detection A: contradictory assumptions conflict core +
    //    `Vacuity::VacuousEnvironment` flagging a bogus proof of `a_cnt_small`!
    let sh_conf = Shell::new(Session::new(eng.clone(), dir.join("work_conf")), Flavor::Jg);
    sh_conf
        .eval(&format!(
            "analyze -sv12 {{{}}}\n\
             elaborate -top vac_dut\n\
             clock clk; reset -expression {{rst}}\n\
             assume -name m_bystander {{rst |-> en}}\n\
             assume -name m_always_en {{en}}\n\
             assume -name m_stop_at_2 {{(cnt_q == 3'd2) |-> !en}}\n\
             prove -property vac_dut.a_cnt_small",
            vac_sv.display()
        ))
        .unwrap();
    {
        let sess = sh_conf.session.borrow();
        let env = sess.environment.as_ref().expect("environment check ran");
        assert!(
            env.conflict(),
            "contradictory assumptions must flag conflict: {env:?}"
        );
        assert_eq!(env.conflict_set, ["m_always_en", "m_stop_at_2", "reset"]);
        let p = sess
            .props
            .iter()
            .find(|p| p.name == "vac_dut.a_cnt_small")
            .unwrap();
        assert_eq!(p.status.word(), "proven");
        assert_eq!(
            p.vacuity,
            Some(Vacuity::VacuousEnvironment),
            "proof under conflicting assumptions must be flagged VacuousEnvironment"
        );
    }
    assert_eq!(
        sh_conf
            .eval("check_assumptions -depth 20 -conflict")
            .unwrap(),
        "m_always_en m_stop_at_2 reset"
    );

    // 3. Automated over-constraint detection B: reachable dead-state / trap-state detection
    //    via 2QBF (`dead_end_now` / `check_assumptions -dead_end`)!
    //    Here `m_no_exit` allows stepping from `cnt_q == 0` -> `1` -> `2` (so finite traces exist
    //    if `en == 0`), YET once `en` takes `cnt_q` to `2`, state `cnt_q == 2` traps ALL next inputs!
    let sh_dead = Shell::new(Session::new(eng.clone(), dir.join("work_dead")), Flavor::Jg);
    sh_dead
        .eval(&format!(
            "analyze -sv12 {{{}}}\n\
             elaborate -top vac_dut\n\
             clock clk; reset -expression {{rst}}\n\
             assume -name m_trap_at_2 {{(cnt_q != 3'd2) || (en && !en)}}",
            vac_sv.display()
        ))
        .unwrap();
    let dead = sh_dead
        .session
        .borrow_mut()
        .dead_end_now(8)
        .expect("2QBF dead-end check must succeed");
    assert!(
        dead.is_some(),
        "2QBF dead-end detector must flag reachable trap state at cnt_q == 2"
    );
    // Clean environment with no trap state returns `None`:
    sh_dead.eval("assume -disable m_trap_at_2").unwrap();
    let clean_dead = sh_dead.session.borrow_mut().dead_end_now(6).unwrap();
    assert!(
        clean_dead.is_none(),
        "clean environment must have no dead-end trap state"
    );

    // 4. Automated over-constraint detection C: unsatisfiable Buchi fairness via `l2s`
    //    (`check_assumptions -live -conflict` -> `Fairness::Vacuous`)!
    let sh_fair = Shell::new(Session::new(eng, dir.join("work_fair_vac")), Flavor::Jg);
    sh_fair
        .eval(&format!(
            "analyze -sv12 {{{}}}\n\
             elaborate -top vac_dut\n\
             clock clk; reset -expression {{rst}}\n\
             assume -name m_fair_req {{s_eventually req}}\n\
             assume -name m_no_req {{!req}}\n\
             assume -name m_extra {{en || !en}}",
            vac_sv.display()
        ))
        .unwrap();
    assert_eq!(sh_fair.eval("check_assumptions -live").unwrap(), "vacuous");
    let fair_env = sh_fair.session.borrow_mut().fairness_now(true).unwrap();
    assert_eq!(fair_env.verdict, Fairness::Vacuous);
    assert!(
        fair_env.conflict_set.iter().any(|n| n == "m_fair_req")
            && fair_env.conflict_set.iter().any(|n| n == "m_no_req"),
        "fairness conflict core must isolate contradictory fairness & safety assumptions: {:?}",
        fair_env.conflict_set
    );
}
