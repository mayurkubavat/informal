//! End-to-end integration tests for formal connectivity, coverage/UNR,
//! proof caching, and blackboxing:
//! 1. Source-less `-bbox_m` (on `analyze` and `elaborate`) + `-bbox_mul` / `-bbox_a`
//! 2. Content-addressed proof cache (`set_prove_cache`, `set_prove_cache_path`, `set_prove_cache_mode`)
//! 3. Formal Connectivity App (`check_conn` with OpenTitan `CONNECTION`/`CONDITION`/`LATENCY` CSVs)
//! 4. Formal Coverage & UNR App (`check_cov` COI observability, branch/toggle UNR, and waivers)

use informal_fpv::cov::{
    import_coverage_str, CovModel, CovStatus, UnrExportDoc, UnrKind, COV_MASK_SCHEMA_VERSION,
};
use informal_fpv::{Flavor, Session, Shell, Status};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let n = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("informal-conncov-{tag}-{}-{n}", std::process::id()));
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
fn sourceless_blackbox_analyze_and_auto_boxing_end_to_end() {
    let Some(eng) = engines() else { return };
    let dir = temp_dir("bbox");
    let sv = dir.join("top.sv");
    std::fs::write(
        &sv,
        "\
module top(
    input logic clk,
    input logic rst_n,
    input logic [15:0] a,
    input logic [15:0] b,
    input logic [5:0] addr,
    output logic [7:0] safe_cnt,
    output logic [7:0] sram_q,
    output logic [15:0] prod_q
);
    logic [7:0] big_arr [0:63];
    always_ff @(posedge clk or negedge rst_n) begin
        if (!rst_n)
            safe_cnt <= 8'd0;
        else if (safe_cnt < 8'd10)
            safe_cnt <= safe_cnt + 8'd1;
    end
    always_ff @(posedge clk) begin
        big_arr[addr] <= a[7:0];
    end
    // `prim_ram_1p` has NO module definition anywhere in the compilation!
    prim_ram_1p #(.Width(8), .Depth(64)) u_ram (
        .clk_i(clk),
        .req_i(1'b1),
        .addr_i(addr),
        .wdata_i(a[7:0]),
        .rdata_o(sram_q)
    );
    assign prod_q = (a * b) ^ {8'd0, big_arr[addr]};
endmodule
",
    )
    .unwrap();

    let sh = Shell::new(Session::new(eng, dir.join("work")), Flavor::Jg);
    sh.eval(&format!(
        "analyze -sv09 {{{}}} -bbox_m {{prim_ram_1p unused_macro_stub}}",
        sv.display()
    ))
    .unwrap();
    sh.eval("elaborate -top top -bbox_mul 16 -bbox_a 32; clock clk; reset {!rst_n}; set_prove_time_limit 30s")
        .unwrap();
    sh.eval("assert -name a_safe {safe_cnt <= 8'd10}").unwrap();
    sh.eval("assert -name a_sram_zero {sram_q == 8'd0}")
        .unwrap();
    sh.eval("assert -name a_prod_zero {prod_q == 16'd0}")
        .unwrap();
    sh.eval("prove -all").unwrap();

    assert_eq!(sh.eval("get_status a_safe").unwrap(), "proven");
    assert_eq!(sh.eval("get_status a_sram_zero").unwrap(), "cex");
    assert_eq!(sh.eval("get_status a_prod_zero").unwrap(), "cex");
}

#[test]
fn prove_cache_hits_and_invalidates_on_cone_or_assumption_change() {
    let Some(eng) = engines() else { return };
    let dir = temp_dir("cache");
    let cache_dir = dir.join("shared_cache");
    let sv = dir.join("cnt.sv");
    std::fs::write(
        &sv,
        "\
module cnt(input logic clk, input logic rst_n, input logic en, output logic [3:0] q);
    always_ff @(posedge clk or negedge rst_n) begin
        if (!rst_n)
            q <= 4'd0;
        else if (en && q < 4'd7)
            q <= q + 4'd1;
    end
endmodule
",
    )
    .unwrap();

    // Run 1: populate proof cache with both a Proven assertion and an Unreachable cover.
    let sh1 = Shell::new(Session::new(eng.clone(), dir.join("w1")), Flavor::Jg);
    sh1.eval(&format!(
        "set_prove_cache on; set_prove_cache_path {{{}}}; analyze -sv {{{}}}; elaborate -top cnt; clock clk; reset {{!rst_n}}",
        cache_dir.display(),
        sv.display()
    ))
    .unwrap();
    sh1.eval("assert -name a_bound {q <= 4'd7}").unwrap();
    sh1.eval("cover -name c_unr {q == 4'd12}").unwrap();
    sh1.eval("prove -all").unwrap();
    assert_eq!(sh1.eval("get_status a_bound").unwrap(), "proven");
    assert_eq!(sh1.eval("get_status c_unr").unwrap(), "unreachable");
    {
        let s1 = sh1.session.borrow();
        assert!(
            matches!(&s1.props[0].status, Status::Proven { engine, .. } if !engine.starts_with("cache("))
        );
    }

    // Run 2: fresh session pointing at the same cache directory -> instant cache hits!
    let sh2 = Shell::new(Session::new(eng.clone(), dir.join("w2")), Flavor::Jg);
    sh2.eval(&format!(
        "set_prove_cache on; set_prove_cache_mode read_only; set_prove_cache_path {{{}}}; analyze -sv {{{}}}; elaborate -top cnt; clock clk; reset {{!rst_n}}",
        cache_dir.display(),
        sv.display()
    ))
    .unwrap();
    sh2.eval("assert -name a_bound {q <= 4'd7}").unwrap();
    sh2.eval("cover -name c_unr {q == 4'd12}").unwrap();
    sh2.eval("assert -name a_diff {q <= 4'd8}").unwrap();
    sh2.eval("prove -all").unwrap();
    {
        let s2 = sh2.session.borrow();
        assert!(
            matches!(&s2.props[0].status, Status::Proven { engine, ms: 0 } if engine.starts_with("cache(")),
            "expected cache hit on a_bound, got {:?}",
            s2.props[0].status
        );
        assert!(
            matches!(&s2.props[1].status, Status::Unreachable { engine, ms: 0 } if engine.starts_with("cache(")),
            "expected cache hit on c_unr, got {:?}",
            s2.props[1].status
        );
        assert!(
            matches!(&s2.props[2].status, Status::Proven { engine, .. } if !engine.starts_with("cache(")),
            "different property cone must miss cache, got {:?}",
            s2.props[2].status
        );
    }
}

#[test]
fn check_conn_proves_and_catches_bugs_on_opentitan_matrix_and_pipeline_csv() {
    let Some(eng) = engines() else { return };
    let dir = temp_dir("conn");
    let sv = dir.join("soc_top.sv");
    std::fs::write(
        &sv,
        "\
module sub_src(input logic [3:0] raw_i, output logic [3:0] sig_o);
    assign sig_o = raw_i;
endmodule

module sub_dst(input logic [3:0] sig_i, output logic [3:0] obs_o);
    assign obs_o = sig_i;
endmodule

module soc_top(
    input logic clk,
    input logic rst_n,
    input logic scan_en,
    input logic [1:0] mode,
    input logic [3:0] raw_a,
    input logic [3:0] raw_b
);
    logic [3:0] a_wire, mux_wire, pipe_q, broken_wire;
    sub_src u_src(.raw_i(raw_a), .sig_o(a_wire));
    assign mux_wire = ((scan_en && mode == 2'b01) || (!scan_en && mode == 2'b10)) ? a_wire : raw_b;
    assign broken_wire = scan_en ? a_wire : (a_wire ^ 4'h1);
    sub_dst u_mux_dst(.sig_i(mux_wire), .obs_o());
    sub_dst u_pipe_dst(.sig_i(pipe_q), .obs_o());
    sub_dst u_bad_dst(.sig_i(broken_wire), .obs_o());

    always_ff @(posedge clk or negedge rst_n) begin
        if (!rst_n)
            pipe_q <= 4'd0;
        else
            pipe_q <= a_wire;
    end
endmodule
",
    )
    .unwrap();

    let csv = dir.join("conn.csv");
    std::fs::write(
        &csv,
        "\
# OpenTitan-format connectivity spec
CONNECTION, mux_conn, soc_top.u_src, sig_o, soc_top.u_mux_dst, sig_i
CONDITION, , scan_en, 1'b1, 1'b0
CONDITION, soc_top, mode, 2'b01, 2'b10

CONNECTION, pipe_conn, u_src, sig_o, u_pipe_dst, sig_i
LATENCY, 1, 1

CONNECTION, bad_conn, u_src, sig_o, u_bad_dst, sig_i
",
    )
    .unwrap();

    let sh = Shell::new(Session::new(eng, dir.join("work")), Flavor::Jg);
    sh.eval(&format!(
        "analyze -sv {{{}}}; elaborate -top soc_top; clock clk; reset {{!rst_n}}; set_prove_time_limit 30s",
        sv.display()
    ))
    .unwrap();
    sh.eval(&format!("check_conn -load {{{}}}", csv.display()))
        .unwrap();
    assert_eq!(
        sh.eval("check_conn -list").unwrap(),
        "Connectivity::mux_conn Connectivity::pipe_conn Connectivity::bad_conn"
    );
    sh.eval("prove -task Connectivity").unwrap();
    let rep = sh.eval("check_conn -report").unwrap();
    assert!(rep.contains("Connectivity::mux_conn"));
    assert_eq!(
        sh.eval("get_status Connectivity::mux_conn").unwrap(),
        "proven"
    );
    assert_eq!(
        sh.eval("get_status Connectivity::pipe_conn").unwrap(),
        "proven"
    );
    assert_eq!(sh.eval("get_status Connectivity::bad_conn").unwrap(), "cex");
}

#[test]
fn check_cov_measures_coi_observability_branch_toggle_unr_and_waivers() {
    let Some(eng) = engines() else { return };
    let dir = temp_dir("cov");
    let sv = dir.join("dut.sv");
    std::fs::write(
        &sv,
        "\
module dut(
    input logic clk,
    input logic rst_n,
    input logic [1:0] mode,
    output logic checked_q,
    output logic shadow_unobs_q,
    output logic stuck_zero_q,
    output logic dead_branch_y
);
    always_ff @(posedge clk or negedge rst_n) begin
        if (!rst_n) begin
            checked_q <= 1'b0;
            shadow_unobs_q <= 1'b0;
            stuck_zero_q <= 1'b0;
        end else begin
            checked_q <= (mode == 2'b01);
            shadow_unobs_q <= (mode == 2'b10);
            stuck_zero_q <= 1'b0;
        end
    end

    always_comb begin
        if (mode == 2'b11)
            dead_branch_y = 1'b1;
        else
            dead_branch_y = checked_q;
    end
endmodule
",
    )
    .unwrap();

    let sh = Shell::new(Session::new(eng, dir.join("work")), Flavor::Jg);
    sh.eval(&format!(
        "analyze -sv {{{}}}; elaborate -top dut; clock clk; reset {{!rst_n}}; set_prove_time_limit 30s",
        sv.display()
    ))
    .unwrap();
    sh.eval("assume -name m_no_mode3 {mode != 2'b11}").unwrap();
    sh.eval("assert -name a_chk {checked_q |-> $past(mode == 2'b01) || !$past(rst_n)}")
        .unwrap();
    sh.eval("check_cov -init -model {coi branch toggle}")
        .unwrap();
    sh.eval("prove -all").unwrap();
    assert_eq!(sh.eval("get_status a_chk").unwrap(), "proven");

    sh.eval("check_cov -measure").unwrap();
    {
        let s = sh.session.borrow();
        // 1. COI: `dut.checked_q` is Covered; `dut.shadow_unobs_q` is Uncovered!
        let coi_checked = s
            .cov
            .items
            .iter()
            .find(|i| i.model == CovModel::Coi && i.name == "dut.checked_q")
            .unwrap();
        assert_eq!(coi_checked.status, CovStatus::Covered);
        let coi_shadow = s
            .cov
            .items
            .iter()
            .find(|i| i.model == CovModel::Coi && i.name == "dut.shadow_unobs_q")
            .unwrap();
        assert_eq!(coi_shadow.status, CovStatus::Uncovered);

        // 2. Branch UNR: `mode == 2'b11` true branch is Unreachable under `assume {mode != 2'b11}`!
        assert!(
            s.cov
                .items
                .iter()
                .any(|i| i.model == CovModel::Branch && i.status == CovStatus::Unreachable),
            "expected dead `mode == 2'b11` branch to be UNR: {:?}",
            s.cov.items
        );

        // 3. Toggle UNR: `stuck_zero_q` never toggles!
        assert!(
            s.cov.items.iter().any(|i| {
                i.model == CovModel::Toggle
                    && i.name.contains("stuck_zero_q")
                    && i.status == CovStatus::Unreachable
            }),
            "expected stuck_zero_q toggle to be UNR: {:?}",
            s.cov.items
        );
    }

    // Add a waiver on `shadow_unobs_q` and generate both text and HTML reports!
    sh.eval("check_cov -waiver -add -type coi -instance shadow_unobs_q -comment {debug shadow}")
        .unwrap();
    {
        let s = sh.session.borrow();
        let coi_shadow = s
            .cov
            .items
            .iter()
            .find(|i| i.model == CovModel::Coi && i.name == "dut.shadow_unobs_q")
            .unwrap();
        assert_eq!(coi_shadow.status, CovStatus::Waived);
    }
    let html_file = dir.join("cov.html");
    sh.eval(&format!(
        "check_cov -report -html -report_file {{{}}} -no_return -force",
        html_file.display()
    ))
    .unwrap();
    let html = std::fs::read_to_string(&html_file).unwrap();
    assert!(html.contains("InFormal Formal Coverage"));
    assert!(html.contains("waived"));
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
