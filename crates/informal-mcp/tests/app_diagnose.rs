//! Integration test verifying `cex_diagnose` across `xprop::`, `spv::`, and
//! `sec::` Formal App counterexamples.

mod common;

use common::call;
use informal_mcp::{Api, Mode, Options};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

#[test]
fn mcp_cex_diagnose_supports_xprop_spv_and_sec_cexs() {
    let engines = informal_bmc::engines();
    if engines.is_empty() {
        informal_engine::tool_missing("the in-house engines need CaDiCaL");
        return;
    }
    let dir = std::env::temp_dir().join(format!("informal-mcp-app-diag-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let spec_sv = dir.join("dut.sv");
    let imp_sv = dir.join("dut_buggy.sv");
    std::fs::write(
        &spec_sv,
        "\
module dut(
    input  logic       clk,
    input  logic       rst_n,
    input  logic       load_en,
    input  logic [7:0] pub_data,
    input  logic [7:0] secret_key,
    output logic [7:0] clean_out,
    output logic [7:0] leaky_out,
    output logic [7:0] pub_o,
    output logic [7:0] leak_o
);
    logic [7:0] uninit_q;
    always_ff @(posedge clk or negedge rst_n) begin
        if (!rst_n) begin
            clean_out <= 8'd0;
            pub_o     <= 8'd0;
            leak_o    <= 8'd0;
        end else begin
            clean_out <= pub_data;
            pub_o     <= pub_data;
            leak_o    <= secret_key;
        end
    end
    always_ff @(posedge clk) begin
        if (load_en)
            uninit_q <= pub_data;
    end
    assign leaky_out = uninit_q;
endmodule
",
    )
    .unwrap();
    std::fs::write(
        &imp_sv,
        "\
module dut(
    input  logic       clk,
    input  logic       rst_n,
    input  logic       load_en,
    input  logic [7:0] pub_data,
    input  logic [7:0] secret_key,
    output logic [7:0] clean_out,
    output logic [7:0] leaky_out,
    output logic [7:0] pub_o,
    output logic [7:0] leak_o
);
    always_ff @(posedge clk or negedge rst_n) begin
        if (!rst_n) begin
            clean_out <= 8'd0;
            pub_o     <= 8'd0;
            leak_o    <= 8'd0;
            leaky_out <= 8'd0;
        end else begin
            clean_out <= pub_data ^ 8'h01;
            pub_o     <= pub_data;
            leak_o    <= secret_key;
            leaky_out <= load_en ? pub_data : leaky_out;
        end
    end
endmodule
",
    )
    .unwrap();

    let work = dir.join("work");
    let opts = Options {
        mode: Mode::Auto,
        root: dir.clone(),
        workdir: work.clone(),
        max_time: Duration::from_secs(60),
    };
    let api = Arc::new(Api::spawn(engines, work, opts));

    call(
        &api,
        "session_open",
        json!({
            "files": [spec_sv.display().to_string()],
            "top": "dut",
            "clock": "clk",
            "reset": "!rst_n"
        }),
    );

    // 1. X-prop CEX: `cex_diagnose` on `xprop::dut.leaky_out` (and unprefixed fallback).
    call(
        &api,
        "check_xprop",
        json!({"action": "init", "targets": ["outputs"]}),
    );
    call(&api, "check_xprop", json!({"action": "prove"}));

    let xp_diag = call(
        &api,
        "cex_diagnose",
        json!({"name": "xprop::dut.leaky_out"}),
    );
    assert_eq!(xp_diag["schema"], "informal.cex_diagnose/1");
    assert_eq!(xp_diag["property"]["name"], "xprop::dut.leaky_out");
    assert_eq!(xp_diag["property"]["status"], "cex");
    assert!(!xp_diag["causal_slice"]["events"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(!xp_diag["active_trace"]["signals"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(!xp_diag["driver_snippets"].as_array().unwrap().is_empty());
    assert!(
        xp_diag["triage_hint"]
            .as_str()
            .unwrap()
            .contains("X-propagation leak"),
        "{xp_diag:#}"
    );
    let xp_unprefixed = call(&api, "cex_diagnose", json!({"name": "dut.leaky_out"}));
    assert_eq!(xp_unprefixed["property"]["name"], "xprop::dut.leaky_out");
    let xp_clean_err = api
        .call("cex_diagnose", &json!({"name": "xprop::dut.clean_out"}))
        .unwrap_err();
    assert_eq!(xp_clean_err.code, "no_trace");
    assert_eq!(xp_clean_err.suggested_tool, Some("check_xprop"));

    // 2. SPV CEX: `cex_diagnose` on `spv::leak_sec`.
    call(
        &api,
        "check_spv",
        json!({
            "action": "create",
            "name": "leak_sec",
            "from": ["secret_key"],
            "to": ["leak_o"]
        }),
    );
    call(&api, "check_spv", json!({"action": "prove"}));

    let spv_diag = call(&api, "cex_diagnose", json!({"name": "spv::leak_sec"}));
    assert_eq!(spv_diag["schema"], "informal.cex_diagnose/1");
    assert_eq!(spv_diag["property"]["name"], "spv::leak_sec");
    assert_eq!(spv_diag["property"]["status"], "cex");
    assert!(!spv_diag["causal_slice"]["events"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(!spv_diag["active_trace"]["signals"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(!spv_diag["driver_snippets"].as_array().unwrap().is_empty());
    assert!(
        spv_diag["triage_hint"]
            .as_str()
            .unwrap()
            .contains("SPV information-flow leak"),
        "{spv_diag:#}"
    );

    // 3. SEC CEX: `cex_diagnose` on `sec::<check_name>` where `clean_out` diverges.
    call(
        &api,
        "check_sec",
        json!({
            "action": "setup",
            "spec_files": [spec_sv.display().to_string()],
            "imp_files": [imp_sv.display().to_string()],
            "clock": "clk",
            "reset": "!rst_n"
        }),
    );
    let sec_done = call(&api, "check_sec", json!({"action": "prove"}));
    let failing_chk = sec_done["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["status"] == "cex")
        .expect("expected a falsified SEC check");
    let chk_name = failing_chk["name"].as_str().unwrap();

    let sec_diag = call(
        &api,
        "cex_diagnose",
        json!({"name": format!("sec::{chk_name}")}),
    );
    assert_eq!(sec_diag["schema"], "informal.cex_diagnose/1");
    assert_eq!(sec_diag["property"]["name"], format!("sec::{chk_name}"));
    assert_eq!(sec_diag["property"]["status"], "cex");
    assert!(!sec_diag["causal_slice"]["events"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(!sec_diag["active_trace"]["signals"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(!sec_diag["driver_snippets"].as_array().unwrap().is_empty());
    assert!(
        sec_diag["triage_hint"]
            .as_str()
            .unwrap()
            .contains("SEC sequential equivalence mismatch"),
        "{sec_diag:#}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
