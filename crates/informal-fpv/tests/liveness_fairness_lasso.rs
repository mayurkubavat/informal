//! Integration tests for temporal liveness, Buchi fairness, k-Liveness / rLive /
//! l2s proving, certified stem+loop lasso replay (`aigsim` + `check_lasso`),
//! and Certifaiger witness certification.

mod common;

use common::{core_engines, prop_status, verify_aigsim_traces_dir, verify_certifaiger_dir};
use informal_fpv::{Flavor, Session, Shell};
use std::path::PathBuf;

fn temp_dir(tag: &str) -> PathBuf {
    common::temp_dir("informal-live-lasso", tag)
}

#[test]
fn liveness_fairness_klive_rlive_l2s_lasso_replay_and_certifaiger() {
    let Some(eng) = core_engines() else { return };
    let dir = temp_dir("liveness_lasso_fair");

    let sv = dir.join("live_arb.sv");
    std::fs::write(
        &sv,
        r#"
module live_arb (
  input  logic clk,
  input  logic rst_n,
  input  logic req,
  input  logic stall,
  output logic gnt
);
  logic [1:0] st;
  assign gnt = (st == 2'd3);

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      st <= 2'd0;
    end else if (st == 2'd0) begin
      if (req) st <= 2'd1;
    end else if (st == 2'd2) begin
      if (!stall) st <= 2'd3;
    end else if (st == 2'd3) begin
      st <= 2'd0;
    end else begin
      st <= st + 2'd1;
    end
  end

  a_req_live: assert property (@(posedge clk) disable iff (!rst_n)
    (req && st == 2'd0) |-> s_eventually gnt);
endmodule
"#,
    )
    .unwrap();

    // 1. Without fairness: `stall` can hold forever -> certified stem + loop lasso counterexample!
    //    Test across `informal-klive`, `informal-rlive`, and explicit `l2s::to_safety` + `informal-bmc`
    //    with `aigsim` trace certificate AND explicit `informal_aig::l2s::check_lasso` verification!
    for eng_name in ["informal-klive", "informal-rlive", "informal-bmc"] {
        let cdir = dir.join(format!("certs_cex_{eng_name}"));
        let mut s = Session::new(eng.clone(), dir.join(format!("work_cex_{eng_name}")));
        s.certificates = Some(cdir.clone());
        let sh = Shell::new(s, Flavor::Jg);
        sh.eval(&format!(
            "analyze -sv12 {{{}}}\n\
             elaborate -top live_arb\n\
             clock clk; reset {{!rst_n}}\n\
             set_engines {eng_name}; set_prove_time_limit 30s\n\
             prove -property live_arb.a_req_live",
            sv.display()
        ))
        .unwrap();
        assert_eq!(
            prop_status(&sh, "live_arb.a_req_live").word(),
            "cex",
            "{eng_name} must find a lasso CEX without fairness"
        );
        {
            let sess = sh.session.borrow();
            let p = sess
                .props
                .iter()
                .find(|p| p.name == "live_arb.a_req_live")
                .unwrap();
            assert!(
                p.trace.is_some(),
                "{eng_name} must replay lasso counterexample to VCD"
            );
            // Explicitly verify stem + loop lasso on the raw pre-l2s AIG!
            let btor = sess.model_for(0).unwrap();
            let raw_btor_path = dir.join(format!("raw_live_{eng_name}.btor2"));
            std::fs::write(&raw_btor_path, &btor).unwrap();
            let raw_aig = informal_aig::load_raw(&raw_btor_path).unwrap();
            assert!(
                !raw_aig.justice.is_empty(),
                "model must carry justice liveness target"
            );
            let mut l2s_aig = raw_aig.clone();
            informal_aig::l2s::to_safety(&mut l2s_aig);
            let save_idx = l2s_aig
                .inputs
                .iter()
                .position(|i| {
                    l2s_aig
                        .names
                        .get(&informal_aig::var(*i))
                        .is_some_and(|n| n == informal_aig::l2s::SAVE)
                })
                .expect("l2s SAVE input");
            if let Some(informal_engine::Certificate::Trace { init, inputs }) = &p.certificate {
                let picks: Vec<bool> = inputs
                    .iter()
                    .map(|row| row.as_bytes().get(save_idx).copied() == Some(b'1'))
                    .collect();
                let loop_start = informal_aig::l2s::lasso(&picks)
                    .expect("lasso trace must mark loop-start step via SAVE");
                let raw_init: Vec<bool> = init
                    .bytes()
                    .take(raw_aig.latches.len())
                    .map(|b| b == b'1')
                    .collect();
                let raw_steps: Vec<Vec<bool>> = inputs[..inputs.len() - 1]
                    .iter()
                    .map(|row| {
                        row.bytes()
                            .take(raw_aig.inputs.len())
                            .map(|b| b == b'1')
                            .collect()
                    })
                    .collect();
                assert!(loop_start < raw_steps.len());
                informal_aig::l2s::check_lasso(&raw_aig, 0, &raw_init, &raw_steps, loop_start)
                    .expect("stem + loop lasso must verify on original justice AIG");
            }
        }
        assert!(
            verify_aigsim_traces_dir(&cdir) >= 1,
            "{eng_name} lasso CEX must pass aigsim verification"
        );
    }

    // 2. With Buchi fairness (`s_eventually !stall`):
    //    `informal-klive`, `informal-rlive`, AND `l2s + informal-ic3` all prove unbounded `proven`!
    //    And `l2s + informal-ic3` emits a Certifaiger witness circuit verified by `certifaiger`!
    for eng_name in ["informal-klive", "informal-rlive", "informal-ic3"] {
        let cdir = dir.join(format!("certs_safe_{eng_name}"));
        let mut s = Session::new(eng.clone(), dir.join(format!("work_safe_{eng_name}")));
        if eng_name == "informal-ic3" {
            s.certificates = Some(cdir.clone());
        }
        let sh = Shell::new(s, Flavor::Jg);
        sh.eval(&format!(
            "analyze -sv12 {{{}}}\n\
             elaborate -top live_arb\n\
             clock clk; reset {{!rst_n}}\n\
             assume -name m_fair_unstall {{disable iff (!rst_n) s_eventually !stall}}\n\
             set_engines {eng_name}; set_prove_time_limit 30s\n\
             prove -property live_arb.a_req_live",
            sv.display()
        ))
        .unwrap();
        assert_eq!(
            prop_status(&sh, "live_arb.a_req_live").word(),
            "proven",
            "{eng_name} must prove unbounded liveness under fairness"
        );
        if eng_name == "informal-ic3" {
            assert!(
                verify_certifaiger_dir(&cdir) >= 1,
                "l2s + informal-ic3 unbounded liveness proof must pass Certifaiger"
            );
        }
    }
}
