//! End-to-end integration tests for `check_cov` advanced UNR workflows:
//! 1. Simulation coverage import (`-import_coverage`) in JSON, LCOV, Verilator, and hit-list formats
//! 2. Condition (MC/DC), Expression (FEC), and FSM state/transition UNR + `svfault.cov_mask/1` export
//! 3. Security/FI-countermeasure UNR protection (`-security`) and BMC-only soundness guardrail

use informal_fpv::cov::{
    import_coverage_str, CovModel, CovStatus, UnrExportDoc, UnrKind, COV_MASK_SCHEMA_VERSION,
};
use informal_fpv::{Flavor, Session, Shell};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("informal-cov-unr-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn engines() -> Option<Vec<std::sync::Arc<dyn informal_engine::Engine>>> {
    let e = informal_bmc::engines();
    if e.is_empty() {
        informal_engine::tool_missing("needs the in-house engines (CaDiCaL)");
        return None;
    }
    Some(e)
}

#[test]
fn check_cov_import_coverage_skips_formal_and_supports_all_formats() {
    let Some(eng) = engines() else { return };
    let dir = temp_dir("cov_import");
    let sv = dir.join("imp_dut.sv");
    std::fs::write(
        &sv,
        "\
module imp_dut(
    input logic clk,
    input logic rst_n,
    input logic [1:0] mode,
    output logic act_q,
    output logic stuck_q,
    output logic out_y
);
    always_ff @(posedge clk or negedge rst_n) begin
        if (!rst_n) begin
            act_q <= 1'b0;
            stuck_q <= 1'b0;
        end else begin
            act_q <= (mode == 2'b01);
            stuck_q <= 1'b0;
        end
    end

    always_comb begin
        if (mode == 2'b11)
            out_y = 1'b1;
        else
            out_y = act_q;
    end
endmodule
",
    )
    .unwrap();

    // Verify all 4 import parsers work cleanly on synthetic inputs.
    let lcov_hits = import_coverage_str(
        "SF:imp_dut.sv\nDA:19,7\nBRDA:20,0,0,0\nBRDA:20,0,1,5\nend_of_record\n",
        Some(std::path::Path::new("sim.info")),
    )
    .unwrap();
    assert_eq!(lcov_hits.len(), 3);
    assert_eq!(lcov_hits[0].metric.as_deref(), Some("statement"));
    assert_eq!(lcov_hits[0].sim_hits, 7);
    assert_eq!(lcov_hits[2].metric.as_deref(), Some("branch"));
    assert_eq!(lcov_hits[2].branch.as_deref(), Some("1"));
    assert_eq!(lcov_hits[2].sim_hits, 5);

    let verilator_hits = import_coverage_str(
        "# SystemC::Coverage-3\nC '\x01t\x02toggle\x01f\x02imp_dut.sv\x01l\x0214\x01h\x02imp_dut\x01o\x02act_q' 12\n",
        Some(std::path::Path::new("coverage.dat")),
    )
    .unwrap();
    assert_eq!(verilator_hits.len(), 1);
    assert_eq!(verilator_hits[0].metric.as_deref(), Some("toggle"));
    assert_eq!(
        verilator_hits[0].canonical_path.as_deref(),
        Some("imp_dut.act_q")
    );
    assert_eq!(verilator_hits[0].sim_hits, 12);

    let simple_hits = import_coverage_str(
        "# simple hit list\nimp_dut.act_q._cov_toggle_rise 9\nimp_dut.sv:20 4\n",
        Some(std::path::Path::new("hits.txt")),
    )
    .unwrap();
    assert_eq!(simple_hits.len(), 2);
    assert_eq!(simple_hits[0].sim_hits, 9);
    assert_eq!(simple_hits[1].line, Some(20));

    // Baseline measurement without imported coverage.
    let sh_base = Shell::new(Session::new(eng.clone(), dir.join("work_base")), Flavor::Jg);
    sh_base
        .eval(&format!(
            "analyze -sv {{{}}}; elaborate -top imp_dut; clock clk; reset {{!rst_n}}; set_prove_time_limit 30s",
            sv.display()
        ))
        .unwrap();
    sh_base.eval("assume -name m_no3 {mode != 2'b11}").unwrap();
    sh_base
        .eval("check_cov -init -model {branch toggle}; check_cov -measure")
        .unwrap();
    let (base_checks, act_toggle_names): (usize, Vec<String>) = {
        let s = sh_base.session.borrow();
        assert_eq!(s.cov.sim_skipped, 0);
        let names = s
            .cov
            .items
            .iter()
            .filter(|i| i.model == CovModel::Toggle && i.name.contains("act_q"))
            .map(|i| i.name.clone())
            .collect();
        (s.cov.formal_checks_run, names)
    };
    assert!(!act_toggle_names.is_empty());

    // Build a svfault.cov_mask/1 JSON marking act_q toggle targets as already hit in simulation.
    let entries: Vec<serde_json::Value> = act_toggle_names
        .iter()
        .map(|name| {
            serde_json::json!({
                "canonical_path": name,
                "metric": "toggle",
                "sim_hits": 42
            })
        })
        .collect();
    let cov_json_path = dir.join("sim_cov.json");
    std::fs::write(
        &cov_json_path,
        serde_json::to_string_pretty(&serde_json::json!({
            "schema_version": COV_MASK_SCHEMA_VERSION,
            "entries": entries
        }))
        .unwrap(),
    )
    .unwrap();

    // Also test simple hit-list import via Tcl on a second target.
    let hit_list_path = dir.join("extra_hits.txt");
    std::fs::write(&hit_list_path, "*_false 7\n").unwrap();

    let sh_imp = Shell::new(Session::new(eng, dir.join("work_imp")), Flavor::Jg);
    sh_imp
        .eval(&format!(
            "analyze -sv {{{}}}; elaborate -top imp_dut; clock clk; reset {{!rst_n}}; set_prove_time_limit 30s",
            sv.display()
        ))
        .unwrap();
    sh_imp.eval("assume -name m_no3 {mode != 2'b11}").unwrap();
    sh_imp
        .eval("check_cov -init -model {branch toggle}")
        .unwrap();
    let imported_n = sh_imp
        .eval(&format!(
            "check_cov -import_coverage {{{}}}",
            cov_json_path.display()
        ))
        .unwrap();
    assert_eq!(imported_n, act_toggle_names.len().to_string());
    sh_imp
        .eval(&format!(
            "check_cov -import_coverage {{{}}}",
            hit_list_path.display()
        ))
        .unwrap();
    sh_imp.eval("check_cov -measure").unwrap();

    let s = sh_imp.session.borrow();
    assert!(
        s.cov.sim_skipped >= act_toggle_names.len(),
        "expected >= {} sim-skipped items, got {}",
        act_toggle_names.len(),
        s.cov.sim_skipped
    );
    assert!(
        s.cov.formal_checks_run < base_checks,
        "expected fewer formal solver checks ({}) than baseline ({})",
        s.cov.formal_checks_run,
        base_checks
    );
    for tname in &act_toggle_names {
        let item = s
            .cov
            .items
            .iter()
            .find(|i| &i.name == tname)
            .expect("imported toggle item present");
        assert_eq!(item.status, CovStatus::Covered);
        assert_eq!(item.provenance.as_deref(), Some("sim_imported"));
        assert_eq!(item.sim_hits, Some(42));
    }
    // Uncovered stuck_q toggle was NOT in imported hits -> still formally proven UNR!
    assert!(
        s.cov.items.iter().any(|i| {
            i.model == CovModel::Toggle
                && i.name.contains("stuck_q")
                && i.status == CovStatus::Unreachable
                && i.unr_kind == Some(UnrKind::UnrEnv)
                && i.assume_core.iter().any(|a| a == "m_no3")
        }),
        "expected stuck_q UNR with UnrEnv provenance: {:?}",
        s.cov.items
    );
}

#[test]
fn check_cov_condition_fec_and_fsm_unr_with_export_json() {
    let Some(eng) = engines() else { return };
    let dir = temp_dir("cov_fec_fsm");
    let sv = dir.join("fec_fsm_dut.sv");
    std::fs::write(
        &sv,
        "\
module fec_fsm_dut(
    input logic clk,
    input logic rst_n,
    input logic a,
    input logic b,
    input logic en,
    output logic y_red,
    output logic [3:0] y_cond,
    output logic [1:0] fsm_state_q
);
    // `a` is redundant: (a && b) || (!a && b) == b, so FEC cofactors for `a` are UNR!
    assign y_red = (a && b) || (!a && b);

    // Under `assume {!en}`, `b` cannot independently affect `en && b` in this mux condition.
    always_ff @(posedge clk or negedge rst_n) begin
        if (!rst_n)
            y_cond <= 4'h0;
        else if (en && b)
            y_cond <= 4'hA;
        else
            y_cond <= 4'h5;
    end

    // 2-bit FSM cycling 0 -> 1 -> 2 -> 0; state 3 and transition 0 -> 2 are UNR.
    always_ff @(posedge clk or negedge rst_n) begin
        if (!rst_n)
            fsm_state_q <= 2'd0;
        else case (fsm_state_q)
            2'd0: if (b) fsm_state_q <= 2'd1;
            2'd1: fsm_state_q <= 2'd2;
            2'd2: fsm_state_q <= 2'd0;
            default: fsm_state_q <= 2'd0;
        endcase
    end
endmodule
",
    )
    .unwrap();

    // First verify `Expression` (FEC) and `Fsm` with ZERO assumptions -> UnrStrict!
    let sh_strict = Shell::new(
        Session::new(eng.clone(), dir.join("work_strict")),
        Flavor::Jg,
    );
    sh_strict
        .eval(&format!(
            "analyze -sv {{{}}}; elaborate -top fec_fsm_dut; clock clk; reset {{!rst_n}}; set_prove_time_limit 30s",
            sv.display()
        ))
        .unwrap();
    sh_strict
        .eval("check_cov -init -model {statement expression fsm}; check_cov -measure")
        .unwrap();

    {
        let s = sh_strict.session.borrow();
        // FEC: redundant term `a` in `y_red` is proven UNR (`UnrStrict`), while `b` is Covered!
        let fec_a_unr: Vec<_> = s
            .cov
            .items
            .iter()
            .filter(|i| {
                i.model == CovModel::Expression
                    && i.name.contains("y_red")
                    && i.name.contains("_cov_fec_")
                    && i.name.contains(".a_")
            })
            .collect();
        assert!(
            !fec_a_unr.is_empty()
                && fec_a_unr.iter().all(|i| i.status == CovStatus::Unreachable
                    && i.unr_kind == Some(UnrKind::UnrStrict)),
            "expected redundant FEC term `a` in y_red to be UnrStrict: {:?}",
            s.cov.items
        );
        let fec_b_cov: Vec<_> = s
            .cov
            .items
            .iter()
            .filter(|i| {
                i.model == CovModel::Expression
                    && i.name.contains("y_red")
                    && i.name.contains(".b_")
            })
            .collect();
        assert!(
            !fec_b_cov.is_empty() && fec_b_cov.iter().all(|i| i.status == CovStatus::Covered),
            "expected controlling FEC term `b` in y_red to be Covered: {:?}",
            fec_b_cov
        );

        // FSM: states 0, 1, 2 Covered; state 3 UNR (`UnrStrict`); transition 0->2 UNR!
        let st3 = s
            .cov
            .items
            .iter()
            .find(|i| {
                i.model == CovModel::Fsm
                    && i.name.contains("fsm_state_q")
                    && i.name.ends_with("._cov_fsm_state_3")
            })
            .expect("FSM state 3 item");
        assert_eq!(st3.status, CovStatus::Unreachable);
        assert_eq!(st3.unr_kind, Some(UnrKind::UnrStrict));

        let st2 = s
            .cov
            .items
            .iter()
            .find(|i| {
                i.model == CovModel::Fsm
                    && i.name.contains("fsm_state_q")
                    && i.name.ends_with("._cov_fsm_state_2")
            })
            .expect("FSM state 2 item");
        assert_eq!(st2.status, CovStatus::Covered);

        let tr_0_2 = s
            .cov
            .items
            .iter()
            .find(|i| {
                i.model == CovModel::Fsm
                    && i.name.contains("fsm_state_q")
                    && i.name.ends_with("._cov_fsm_trans_0_to_2")
            })
            .expect("FSM transition 0->2 item");
        assert_eq!(tr_0_2.status, CovStatus::Unreachable);
        assert_eq!(tr_0_2.unr_kind, Some(UnrKind::UnrStrict));

        let tr_1_2 = s
            .cov
            .items
            .iter()
            .find(|i| {
                i.model == CovModel::Fsm
                    && i.name.contains("fsm_state_q")
                    && i.name.ends_with("._cov_fsm_trans_1_to_2")
            })
            .expect("FSM transition 1->2 item");
        assert_eq!(tr_1_2.status, CovStatus::Covered);
    }

    // Second run with `assume -name m_en_zero {!en}` to verify Condition (MC/DC) UNR + export JSON.
    let sh_env = Shell::new(Session::new(eng, dir.join("work_env")), Flavor::Jg);
    sh_env
        .eval(&format!(
            "analyze -sv {{{}}}; elaborate -top fec_fsm_dut; clock clk; reset {{!rst_n}}; set_prove_time_limit 30s",
            sv.display()
        ))
        .unwrap();
    sh_env.eval("assume -name m_en_zero {!en}").unwrap();
    sh_env
        .eval("check_cov -init -model {condition expression fsm}; check_cov -measure")
        .unwrap();

    {
        let s = sh_env.session.borrow();
        assert!(
            s.cov.items.iter().any(|i| {
                i.model == CovModel::Condition
                    && i.status == CovStatus::Unreachable
                    && i.unr_kind == Some(UnrKind::UnrEnv)
                    && i.assume_core.iter().any(|a| a == "m_en_zero")
            }),
            "expected MC/DC condition UNR under m_en_zero: {:?}",
            s.cov.items
        );
    }

    // Export svfault.cov_mask/1 JSON and verify schema, entries, assume_core, fec_prune_hints, and -force guard.
    let export_path = dir.join("unr_export.json");
    sh_env
        .eval(&format!(
            "check_cov -export_unr {{{}}} -no_return",
            export_path.display()
        ))
        .unwrap();
    assert!(
        sh_env
            .eval(&format!(
                "check_cov -export_unr {{{}}} -no_return",
                export_path.display()
            ))
            .is_err(),
        "expected error when overwriting without -force"
    );
    sh_env
        .eval(&format!(
            "check_cov -export_unr {{{}}} -force -no_return",
            export_path.display()
        ))
        .unwrap();

    let raw_json = std::fs::read_to_string(&export_path).unwrap();
    let doc: UnrExportDoc = serde_json::from_str(&raw_json).unwrap();
    assert_eq!(doc.schema_version, COV_MASK_SCHEMA_VERSION);
    assert_eq!(doc.top_module, "fec_fsm_dut");
    assert_eq!(doc.unr_source, "informal");
    assert!(!doc.entries.is_empty());
    assert!(
        doc.entries.iter().any(|e| {
            e.metric == "fsm"
                && e.canonical_path.ends_with("._cov_fsm_state_3")
                && e.unr_status == "unr_env"
                && e.assume_core.iter().any(|a| a == "m_en_zero")
        }),
        "expected exported FSM state 3 UNR entry: {:?}",
        doc.entries
    );
    assert!(
        !doc.fec_prune_hints.is_empty(),
        "expected non-empty fec_prune_hints for proven UNR condition/expression cofactors"
    );
    assert!(
        doc.fec_prune_hints
            .iter()
            .any(|h| h.metric == "expression" && h.term.ends_with(".a")),
        "expected FEC prune hint for redundant term `a`: {:?}",
        doc.fec_prune_hints
    );
    assert!(
        doc.fec_prune_hints.iter().any(|h| h.metric == "condition"),
        "expected MC/DC condition prune hint: {:?}",
        doc.fec_prune_hints
    );

    // Round-trip: exported svfault.cov_mask/1 JSON can be re-imported cleanly!
    let reimp = sh_env
        .eval(&format!(
            "check_cov -import_coverage {{{}}}",
            export_path.display()
        ))
        .unwrap();
    assert_eq!(reimp, doc.entries.len().to_string());
}

#[test]
fn check_cov_security_guard_and_bmc_only_soundness() {
    let Some(eng) = engines() else { return };
    let dir = temp_dir("cov_sec_sound");
    let sv = dir.join("sec_top.sv");
    std::fs::write(
        &sv,
        "\
module prim_alert_guard(
    input logic clk,
    input logic rst_n,
    input logic normal_i,
    output logic alert_fatal_q
);
    // In fault-free RTL, alert_fatal_q never fires (unreachable countermeasure logic).
    always_ff @(posedge clk or negedge rst_n) begin
        if (!rst_n)
            alert_fatal_q <= 1'b0;
        else if (normal_i && !normal_i)
            alert_fatal_q <= 1'b1;
        else
            alert_fatal_q <= 1'b0;
    end
endmodule

module sec_top(
    input logic clk,
    input logic rst_n,
    input logic req_i,
    output logic alert_o,
    output logic dead_normal_q
);
    prim_alert_guard u_sec_alert(
        .clk(clk),
        .rst_n(rst_n),
        .normal_i(req_i),
        .alert_fatal_q(alert_o)
    );

    always_ff @(posedge clk or negedge rst_n) begin
        if (!rst_n)
            dead_normal_q <= 1'b0;
        else
            dead_normal_q <= 1'b0;
    end
endmodule
",
    )
    .unwrap();

    let sh = Shell::new(Session::new(eng.clone(), dir.join("work_sec")), Flavor::Jg);
    sh.eval(&format!(
        "analyze -sv {{{}}}; elaborate -top sec_top; clock clk; reset {{!rst_n}}; set_prove_time_limit 30s",
        sv.display()
    ))
    .unwrap();
    sh.eval("check_cov -init -model {branch toggle}").unwrap();
    sh.eval("check_cov -security -add {*u_sec_alert*}").unwrap();
    assert_eq!(
        sh.eval("check_cov -security -list").unwrap(),
        "*u_sec_alert*"
    );
    sh.eval("check_cov -measure").unwrap();

    {
        let s = sh.session.borrow();
        let sec_unr: Vec<_> = s
            .cov
            .items
            .iter()
            .filter(|i| i.name.contains("u_sec_alert") && i.status == CovStatus::Unreachable)
            .collect();
        assert!(
            !sec_unr.is_empty(),
            "expected UNR items in u_sec_alert: {:?}",
            s.cov.items
        );
        for item in &sec_unr {
            assert_eq!(
                item.unr_kind,
                Some(UnrKind::UnrExpectedSecurity),
                "expected security UNR tag on {}: {:?}",
                item.name,
                item
            );
        }

        let norm_unr = s
            .cov
            .items
            .iter()
            .find(|i| i.name.contains("dead_normal_q") && i.status == CovStatus::Unreachable)
            .expect("expected normal dead_normal_q UNR");
        assert_eq!(norm_unr.unr_kind, Some(UnrKind::UnrStrict));
    }

    // Attempt to bulk-waive everything: normal dead code becomes Waived, but security UNR MUST NOT be waived!
    sh.eval("check_cov -waiver -add -instance * -comment {bulk dead-code waiver}")
        .unwrap();
    {
        let s = sh.session.borrow();
        let norm_items: Vec<_> = s
            .cov
            .items
            .iter()
            .filter(|i| i.name.contains("dead_normal_q"))
            .collect();
        assert!(
            !norm_items.is_empty() && norm_items.iter().all(|i| i.status == CovStatus::Waived),
            "expected normal UNR items to be waived: {:?}",
            norm_items
        );
        let sec_items: Vec<_> = s
            .cov
            .items
            .iter()
            .filter(|i| {
                i.name.contains("u_sec_alert") && i.unr_kind == Some(UnrKind::UnrExpectedSecurity)
            })
            .collect();
        assert!(
            !sec_items.is_empty() && sec_items.iter().all(|i| i.status == CovStatus::Unreachable),
            "security UNR items must NEVER be auto-waived: {:?}",
            sec_items
        );
    }

    // Export JSON and check `unr_expected_security` appears for u_sec_alert.
    let sec_json = dir.join("sec_unr.json");
    sh.eval(&format!(
        "check_cov -export_unr {{{}}} -force -no_return",
        sec_json.display()
    ))
    .unwrap();
    let doc: UnrExportDoc =
        serde_json::from_str(&std::fs::read_to_string(&sec_json).unwrap()).unwrap();
    assert!(doc.entries.iter().any(|e| {
        e.canonical_path.contains("u_sec_alert") && e.unr_status == "unr_expected_security"
    }));

    sh.eval("check_cov -security -clear").unwrap();
    assert_eq!(sh.eval("check_cov -security -list").unwrap(), "");

    // Soundness guardrail: BMC-only solver MUST NEVER classify a bounded check as UNR!
    let sh_bmc = Shell::new(Session::new(eng, dir.join("work_bmc")), Flavor::Jg);
    sh_bmc
        .eval(&format!(
            "analyze -sv {{{}}}; elaborate -top sec_top; clock clk; reset {{!rst_n}}; set_engines informal-bmc; set_max_trace_length 3; set_prove_time_limit 5s",
            sv.display()
        ))
        .unwrap();
    sh_bmc
        .eval("check_cov -init -model {toggle}; check_cov -measure")
        .unwrap();
    {
        let s = sh_bmc.session.borrow();
        let dead_toggles: Vec<_> = s
            .cov
            .items
            .iter()
            .filter(|i| i.model == CovModel::Toggle && i.name.contains("dead_normal_q"))
            .collect();
        assert!(!dead_toggles.is_empty());
        for item in &dead_toggles {
            assert_eq!(
                item.status,
                CovStatus::Undetermined,
                "BMC-only check must NEVER classify as UNR: {:?}",
                item
            );
            assert_eq!(item.unr_kind, Some(UnrKind::Undetermined));
        }
    }
}
