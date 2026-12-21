//! Integration tests for Formal Apps (`check_cov`, `check_conn`,
//! `check_xprop`, `check_spv`, `check_sec`, `check_csr`, `check_protocol`),
//! Tcl injection resistance, and macro call-site provenance.

mod common;

use common::{api, call};
use informal_mcp::{Api, Mode, Options};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

#[test]
fn mcp_why_cex_and_formal_app_tools_conform_to_schemas() {
    let Some(api) = api(Mode::Auto, "apps") else {
        return;
    };
    call(
        &api,
        "session_open",
        json!({"script": "tests/fpv/counter/counter.jg.tcl"}),
    );
    call(&api, "prove", json!({}));

    let slice = call(&api, "why_cex", json!({"name": "a_never9"}));
    assert_eq!(slice["schema"], "informal.why_cex/1");
    assert_eq!(slice["status"], "cex");
    assert!(!slice["events"].as_array().unwrap().is_empty());

    let wb = call(
        &api,
        "open_workbench",
        json!({"focus_property": "a_never9"}),
    );
    assert_eq!(wb["schema"], "informal.workbench/1");
    assert_eq!(wb["focus_property"], "a_never9");

    let schem = call(
        &api,
        "schematic_get",
        json!({"name": "a_never9", "max_depth": 2}),
    );
    assert_eq!(schem["schema"], "informal.schematic/1");
    assert!(!schem["nodes"].as_array().unwrap().is_empty());

    let lint = call(&api, "formal_lint", json!({}));
    assert_eq!(lint["schema"], "informal.lint/1");

    let nav = call(&api, "signal_nav", json!({"signal": "counter.q"}));
    assert_eq!(nav["schema"], "informal.signal_nav/1");
    assert!(!nav["declarations"].as_array().unwrap().is_empty());

    let comp = call(&api, "fv_complexity", json!({}));
    assert_eq!(comp["schema"], "informal.complexity/1");

    let pc = call(&api, "prove_cache", json!({"enabled": true, "mode": "rw"}));
    assert_eq!(pc["enabled"], true);

    let cov_init = call(
        &api,
        "check_cov",
        json!({"action": "init", "models": ["coi"]}),
    );
    assert_eq!(cov_init["initialized"], true);
    let cov_meas = call(
        &api,
        "check_cov",
        json!({"action": "measure", "models": ["coi"]}),
    );
    assert_eq!(cov_meas["measured"], true);

    let xp = call(
        &api,
        "check_xprop",
        json!({"action": "init", "targets": ["outputs"]}),
    );
    assert_eq!(xp["initialized"], true);
    let xp_done = call(&api, "check_xprop", json!({"action": "prove"}));
    assert_eq!(xp_done["schema"], "informal.xprop/1");

    let spv = call(&api, "check_spv", json!({"action": "list"}));
    assert_eq!(spv["schema"], "informal.spv/1");
    let conn = call(&api, "check_conn", json!({"action": "list"}));
    assert_eq!(conn["schema"], "informal.conn/1");
    let csr = call(&api, "check_csr", json!({"action": "list"}));
    assert_eq!(csr["schema"], "informal.csr/1");
    let proto = call(&api, "check_protocol", json!({"action": "list"}));
    assert_eq!(proto["schema"], "informal.protocol/1");

    let sec_setup = call(
        &api,
        "check_sec",
        json!({
            "action": "setup",
            "spec_files": ["tests/fpv/counter/counter.sv"],
            "imp_files": ["tests/fpv/counter/counter.sv"],
            "clock": "clk",
            "reset": "!rst_n"
        }),
    );
    assert_eq!(sec_setup["schema"], "informal.sec/1");
    assert_eq!(sec_setup["configured"], true);
    let sec_done = call(&api, "check_sec", json!({"action": "prove"}));
    assert_eq!(sec_done["schema"], "informal.sec/1");
    assert_eq!(sec_done["checks"][0]["status"], "proven");
}

#[test]
fn mcp_xprop_and_spv_cex_emit_traces_and_why_cex_slices() {
    let engines = informal_bmc::engines();
    if engines.is_empty() {
        informal_engine::tool_missing("the in-house engines need CaDiCaL");
        return;
    }
    let dir = std::env::temp_dir().join(format!("informal-mcp-xprop-spv-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let sv = dir.join("dut.sv");
    std::fs::write(
        &sv,
        "\
module dut(
    input logic clk,
    input logic rst_n,
    input logic load_en,
    input logic [7:0] pub_data,
    input logic [7:0] secret_key,
    output logic [7:0] clean_out,
    output logic [7:0] leaky_out,
    output logic [7:0] pub_o,
    output logic [7:0] leak_o
);
    logic [7:0] uninit_q;
    always_ff @(posedge clk or negedge rst_n) begin
        if (!rst_n) begin
            clean_out <= 8'd0;
            pub_o <= 8'd0;
            leak_o <= 8'd0;
        end else begin
            clean_out <= pub_data;
            pub_o <= pub_data;
            leak_o <= secret_key;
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
            "files": [sv.display().to_string()],
            "top": "dut",
            "clock": "clk",
            "reset": "!rst_n"
        }),
    );

    // 1. check_xprop: clean_out is proven without trace, leaky_out emits trace + why_cex.
    call(
        &api,
        "check_xprop",
        json!({"action": "init", "targets": ["outputs"]}),
    );
    let xp_done = call(&api, "check_xprop", json!({"action": "prove"}));
    let xp_items = xp_done["items"].as_array().unwrap();
    let xp_clean = xp_items
        .iter()
        .find(|i| i["name"] == "dut.clean_out")
        .unwrap();
    assert_eq!(xp_clean["status"], "proven");
    assert!(xp_clean.get("trace").is_none());

    let xp_clean_err = api
        .call("why_cex", &json!({"name": "dut.clean_out"}))
        .unwrap_err();
    assert_eq!(xp_clean_err.code, "no_trace");

    let xp_leaky = xp_items
        .iter()
        .find(|i| i["name"] == "dut.leaky_out")
        .unwrap();
    assert_eq!(xp_leaky["status"], "cex");
    let xp_trace = xp_leaky["trace"].as_str().expect("xprop trace path");
    assert!(Path::new(xp_trace).is_file());
    assert!(Path::new(xp_trace).with_extension("trace.btor2").is_file());
    let xp_vcd_text = std::fs::read_to_string(xp_trace).unwrap();
    informal_mcp::vcd::parse(&xp_vcd_text).expect("xprop VCD must parse");

    let xp_why = call(&api, "why_cex", json!({"name": "dut.leaky_out"}));
    assert_eq!(xp_why["schema"], "informal.why_cex/1");
    assert_eq!(xp_why["status"], "cex");
    assert!(!xp_why["events"].as_array().unwrap().is_empty());

    // 2. check_spv: iso_pub is proven without trace, leak_sec emits trace + why_cex.
    call(
        &api,
        "check_spv",
        json!({
            "action": "create",
            "name": "iso_pub",
            "from": ["secret_key"],
            "to": ["pub_o"]
        }),
    );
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
    let spv_done = call(&api, "check_spv", json!({"action": "prove"}));
    let spv_rules = spv_done["rules"].as_array().unwrap();
    let spv_clean = spv_rules.iter().find(|r| r["name"] == "iso_pub").unwrap();
    assert_eq!(spv_clean["status"], "proven");
    assert!(spv_clean.get("trace").is_none());

    let spv_clean_err = api
        .call("why_cex", &json!({"name": "iso_pub"}))
        .unwrap_err();
    assert_eq!(spv_clean_err.code, "no_trace");

    let spv_leak = spv_rules.iter().find(|r| r["name"] == "leak_sec").unwrap();
    assert_eq!(spv_leak["status"], "cex");
    let spv_trace = spv_leak["trace"].as_str().expect("spv trace path");
    assert!(Path::new(spv_trace).is_file());
    assert!(Path::new(spv_trace).with_extension("trace.btor2").is_file());
    let spv_vcd_text = std::fs::read_to_string(spv_trace).unwrap();
    informal_mcp::vcd::parse(&spv_vcd_text).expect("spv VCD must parse");

    let spv_why = call(&api, "why_cex", json!({"name": "leak_sec"}));
    assert_eq!(spv_why["schema"], "informal.why_cex/1");
    assert_eq!(spv_why["status"], "cex");
    assert!(!spv_why["events"].as_array().unwrap().is_empty());

    // 3. SVA properties inside formal tasks literally named `xprop` / `spv` / `sec` must resolve
    //    via `why_cex` (falling back to `s.props` when no X-prop/SPV/SEC item matches).
    call(
        &api,
        "tcl_eval",
        json!({
            "command": concat!(
                "task -create xprop; ",
                "assert -name xprop_task_prop -task xprop {pub_o == 8'h00}; ",
                "assert -name xprop_task_clean -task xprop {clean_out == clean_out}; ",
                "task -create spv; ",
                "assert -name spv_task_prop -task spv {pub_o == 8'h00}; ",
                "prove -task xprop -all; ",
                "prove -task spv -all"
            )
        }),
    );

    let xp_task_why = call(&api, "why_cex", json!({"name": "xprop::xprop_task_prop"}));
    assert_eq!(xp_task_why["schema"], "informal.why_cex/1");
    assert_eq!(xp_task_why["property"], "xprop::xprop_task_prop");
    assert_eq!(xp_task_why["status"], "cex");
    assert!(!xp_task_why["events"].as_array().unwrap().is_empty());

    let spv_task_why = call(&api, "why_cex", json!({"name": "spv::spv_task_prop"}));
    assert_eq!(spv_task_why["schema"], "informal.why_cex/1");
    assert_eq!(spv_task_why["property"], "spv::spv_task_prop");
    assert_eq!(spv_task_why["status"], "cex");
    assert!(!spv_task_why["events"].as_array().unwrap().is_empty());

    let xp_task_clean_err = api
        .call("why_cex", &json!({"name": "xprop::xprop_task_clean"}))
        .unwrap_err();
    assert_eq!(xp_task_clean_err.code, "no_trace");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mcp_why_cex_cex_diagnose_and_design_source_surface_macro_call_sites() {
    let engines = informal_bmc::engines();
    if engines.is_empty() {
        informal_engine::tool_missing("the in-house engines need CaDiCaL");
        return;
    }
    let dir = std::env::temp_dir().join(format!("informal-mcp-macro-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let hdr = dir.join("macros.svh");
    let dut = dir.join("dut.sv");
    let tcl = dir.join("run.tcl");
    std::fs::write(
        &hdr,
        "\
`define MY_REG(CLK, RST_N, Q, D) \\
  always_ff @(posedge CLK) if (!RST_N) Q <= 4'd0; else Q <= D

`define ASSERT_BOUND(LBL, CLK, RST_N, COND) \\
  LBL: assert property (@(posedge CLK) disable iff (!RST_N) COND)
",
    )
    .unwrap();
    std::fs::write(
        &dut,
        "\
`include \"macros.svh\"
module dut (
    input  logic       clk,
    input  logic       rst_n,
    input  logic [3:0] din,
    output logic [3:0] q
);
  `MY_REG(clk, rst_n, q, din);
  `ASSERT_BOUND(a_small, clk, rst_n, q < 4'd4);
endmodule
",
    )
    .unwrap();
    std::fs::write(
        &tcl,
        format!(
            "analyze -sv +incdir+{} {}\nelaborate -top dut\nclock clk\nreset -expression {{!rst_n}}\n",
            dir.display(),
            dut.display()
        ),
    )
    .unwrap();
    let opts = Options {
        mode: Mode::ReadOnly,
        root: dir.canonicalize().unwrap(),
        workdir: dir.join("work"),
        max_time: Duration::from_secs(30),
    };
    let api = Arc::new(Api::spawn(engines, dir.join("work"), opts));

    let opened = call(&api, "session_open", json!({"script": "run.tcl"}));
    assert_eq!(opened["ok"], true, "{opened:#}");
    call(&api, "prove", json!({"property": "dut.a_small"}));

    let prop = call(&api, "property_get", json!({"name": "dut.a_small"}));
    assert_eq!(prop["property"]["macro_call"]["macro_name"], "ASSERT_BOUND");
    assert_eq!(prop["property"]["macro_call"]["line"], 9);

    let why = call(&api, "why_cex", json!({"name": "dut.a_small"}));
    assert_eq!(why["macro_call"]["macro_name"], "ASSERT_BOUND");
    assert_eq!(why["macro_call"]["line"], 9);
    let has_reg_macro_ev = why["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|ev| ev["signal"] == "dut.q" && ev["macro_call"]["macro_name"] == "MY_REG");
    assert!(
        has_reg_macro_ev,
        "expected MY_REG macro_call on dut.q causal event: {why:#}"
    );

    let diag = call(&api, "cex_diagnose", json!({"name": "dut.a_small"}));
    assert_eq!(diag["property"]["macro_call"]["macro_name"], "ASSERT_BOUND");
    assert!(
        diag["driver_snippets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["signal"] == "dut.q" && d["macro_call"]["macro_name"] == "MY_REG"),
        "expected MY_REG macro_call in driver_snippets: {diag:#}"
    );

    let src = call(
        &api,
        "design_source",
        json!({"file": "dut.sv", "first_line": 1, "last_line": 20}),
    );
    let macro_names: Vec<&str> = src["macro_calls"]
        .as_array()
        .expect("design_source should return macro_calls")
        .iter()
        .map(|m| m["macro_name"].as_str().unwrap())
        .collect();
    assert_eq!(macro_names, ["MY_REG", "ASSERT_BOUND"]);

    // Included header `macros.svh` is also readable via `design_source`.
    let hdr_src = call(
        &api,
        "design_source",
        json!({"file": "macros.svh", "first_line": 1, "last_line": 10}),
    );
    assert!(hdr_src["lines"]
        .as_array()
        .unwrap()
        .iter()
        .any(|l| l.as_str().unwrap().contains("ASSERT_BOUND")));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mcp_apps_reject_tcl_brace_injection() {
    let payload = "}; assume -name pwn {1'b0}; #";

    // 1. In Mode::Auto, every Formal App tool must reject brace-injection payloads
    //    and never inject an `assume` named `pwn`.
    let Some(auto_api) = api(Mode::Auto, "apps-inject-auto") else {
        return;
    };
    call(
        &auto_api,
        "session_open",
        json!({"script": "tests/fpv/counter/counter.jg.tcl"}),
    );

    let cases: &[(&str, Value)] = &[
        (
            "check_cov",
            json!({"action": "init", "models": [format!("coi{payload}")]}),
        ),
        (
            "check_cov",
            json!({"action": "measure", "models": [format!("coi{payload}")]}),
        ),
        (
            "check_conn",
            json!({"action": "load", "file": format!("conn{payload}.csv")}),
        ),
        (
            "check_xprop",
            json!({"action": "init", "targets": [format!("outputs{payload}")]}),
        ),
        (
            "check_xprop",
            json!({"action": "init", "x_sources": [format!("en{payload}")]}),
        ),
        (
            "check_xprop",
            json!({"action": "init", "to": [format!("q{payload}")]}),
        ),
        (
            "check_spv",
            json!({"action": "create", "name": format!("r{payload}"), "from": ["en"], "to": ["q"]}),
        ),
        (
            "check_spv",
            json!({"action": "create", "from": [format!("en{payload}")], "to": ["q"]}),
        ),
        (
            "check_spv",
            json!({"action": "create", "from": ["en"], "to": ["q"], "cond": format!("en{payload}")}),
        ),
        (
            "check_sec",
            json!({
                "action": "setup",
                "spec_files": ["tests/fpv/counter/counter.sv"],
                "imp_files": ["tests/fpv/counter/counter.sv"],
                "spec_top": format!("counter{payload}")
            }),
        ),
        (
            "check_csr",
            json!({"action": "load", "file": "tests/fpv/counter/counter.sv", "prefix": format!("u{payload}")}),
        ),
        (
            "check_csr",
            json!({"action": "load", "file": "tests/fpv/counter/counter.sv", "we": format!("en{payload}")}),
        ),
        (
            "check_protocol",
            json!({"action": "create", "protocol": format!("apb{payload}")}),
        ),
        (
            "check_protocol",
            json!({"action": "create", "protocol": "apb", "name": format!("vip{payload}")}),
        ),
        (
            "check_protocol",
            json!({"action": "create", "protocol": "apb", "prefix": format!("bus_{payload}")}),
        ),
    ];

    for (tool, args) in cases {
        let err = auto_api
            .call(tool, args)
            .expect_err(&format!("{tool} must reject injection payload: {args}"));
        assert!(
            matches!(err.code, "arguments" | "rejected" | "path"),
            "unexpected error code for {tool}: {err:?}"
        );
    }

    let props = call(&auto_api, "property_list", json!({}));
    assert!(
        !props["properties"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"].as_str().unwrap_or("").contains("pwn")),
        "injection created unexpected `pwn` property: {props}"
    );

    // 2. In Mode::Propose, state-mutating Formal App calls must NOT mutate the session directly;
    //    they must wait as pending proposals, and injection payloads are still rejected upfront.
    let Some(prop_api) = api(Mode::Propose, "apps-inject-propose") else {
        return;
    };
    call(
        &prop_api,
        "session_open",
        json!({"script": "tests/fpv/counter/counter.jg.tcl"}),
    );

    // Injection payload is still rejected in Mode::Propose (never even queued as a proposal).
    assert!(prop_api
        .call(
            "check_spv",
            &json!({"action": "create", "name": format!("r{payload}"), "from": ["en"], "to": ["q"]}),
        )
        .is_err());

    // Valid mutating app calls in Mode::Propose become pending proposals without mutating state.
    let p_cov = call(
        &prop_api,
        "check_cov",
        json!({"action": "init", "models": ["coi"]}),
    );
    assert_eq!(p_cov["schema"], "informal.proposal/1");
    assert_eq!(p_cov["proposal"]["state"], "pending");
    assert_eq!(p_cov["proposal"]["kind"], "command");
    let cov_list = call(&prop_api, "check_cov", json!({"action": "list"}));
    assert_eq!(cov_list["initialized"], false);

    let p_spv = call(
        &prop_api,
        "check_spv",
        json!({"action": "create", "name": "sec_rule", "from": ["en"], "to": ["q"]}),
    );
    assert_eq!(p_spv["schema"], "informal.proposal/1");
    assert_eq!(p_spv["proposal"]["state"], "pending");
    let spv_list = call(&prop_api, "check_spv", json!({"action": "list"}));
    assert_eq!(spv_list["rules"], json!([]));

    let p_xp = call(
        &prop_api,
        "check_xprop",
        json!({"action": "init", "targets": ["outputs"]}),
    );
    assert_eq!(p_xp["schema"], "informal.proposal/1");
    assert_eq!(p_xp["proposal"]["state"], "pending");
    let xp_list = call(&prop_api, "check_xprop", json!({"action": "list"}));
    assert_eq!(xp_list["initialized"], false);

    let props_after = call(&prop_api, "property_list", json!({}));
    assert!(
        !props_after["properties"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"].as_str().unwrap_or("").contains("pwn")),
        "propose mode created unexpected `pwn` property: {props_after}"
    );
}
