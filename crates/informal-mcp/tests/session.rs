//! End-to-end golden replies, schema conformance, desktop window tools, and
//! JSON-RPC agent protocol tests on the `tests/fpv` designs.

mod common;

use common::{api, call, golden, root, Client};
use informal_mcp::{tools, Api, Mode, Options};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

#[test]
fn the_tool_list_is_the_golden_one() {
    let list: Vec<Value> = tools::all()
        .iter()
        .map(|t| json!({"name": t.name, "description": t.description, "changes": t.changes, "input": t.input, "output": t.output}))
        .collect();
    golden("tools", &json!(list));
    // The document lists every tool.
    let doc = std::fs::read_to_string(root().join("docs/ai-interface.md")).unwrap();
    for t in tools::all().into_iter().chain(tools::gui()) {
        assert!(
            doc.contains(&format!("`{}`", t.name)),
            "docs/ai-interface.md lacks {}",
            t.name
        );
    }
    // A read-only server offers no tool that changes the session.
    let read_only = tools::for_mode(Mode::ReadOnly, false);
    assert!(read_only.iter().all(|t| !t.changes));
    assert!(!read_only
        .iter()
        .any(|t| t.name == "proposal_add" || t.name == "tcl_eval"));
}

#[test]
fn fifo_replies_match_the_goldens() {
    let Some(api) = api(Mode::ReadOnly, "fifo") else {
        return;
    };
    let open = call(
        &api,
        "session_open",
        json!({"script": "tests/fpv/fifo/fifo.jg.tcl"}),
    );
    golden("fifo_open", &open);
    golden("fifo_summary", &call(&api, "session_summary", json!({})));
    golden("fifo_properties", &call(&api, "property_list", json!({})));
    golden(
        "fifo_property",
        &call(&api, "property_get", json!({"name": "a_data"})),
    );
    golden("fifo_hierarchy", &call(&api, "design_hierarchy", json!({})));
    golden(
        "fifo_cone",
        &call(
            &api,
            "property_cone",
            json!({"name": "a_data", "helpers": true}),
        ),
    );
    golden(
        "fifo_source",
        &call(
            &api,
            "design_source",
            json!({"file": "tests/fpv/fifo/fifo.sv", "first_line": 38, "last_line": 48}),
        ),
    );
    golden(
        "fifo_check",
        &call(
            &api,
            "script_check",
            json!({"script": "tests/fpv/fifo/fifo.jg.tcl"}),
        ),
    );
    // Filters.
    let covers = call(
        &api,
        "property_list",
        json!({"kind": "cover", "status": "covered"}),
    );
    let names: Vec<&str> = covers["properties"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["c_full", "c_status3"]);
    // The trace's values depend on the engine that found it; what must
    // hold is that it shows the failure: count is 3 where a_wrong fails.
    let t = call(&api, "trace_get", json!({"name": "a_wrong"}));
    let hit = t["hit_at"][0].as_u64().unwrap() as usize;
    assert_eq!(hit as u64 + 1, t["frames"].as_u64().unwrap());
    assert_eq!(
        t["signals"][0]["name"], "fifo.count",
        "the property's own signal comes first"
    );
    assert_eq!(t["signals"][0]["values"][hit], "3");
    assert_eq!(t["signals"][0]["values"].as_array().unwrap().len(), hit + 1);
    // A window and a choice of signals.
    let w = call(
        &api,
        "trace_get",
        json!({"name": "a_wrong", "signals": ["push", "u_wp.*"], "first": hit - 1}),
    );
    let names: Vec<&str> = w["signals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&"fifo.push") && names.contains(&"fifo.u_wp.p"),
        "{names:?}"
    );
    assert!(
        names
            .iter()
            .all(|n| *n == "fifo.push" || n.starts_with("fifo.u_wp.")),
        "{names:?}"
    );
    assert_eq!(w["signals"][0]["values"].as_array().unwrap().len(), 2);
    // Errors are data with a code.
    let e = api
        .call("trace_get", &json!({"name": "a_data"}))
        .unwrap_err();
    assert_eq!(e.code, "no_trace");
    let e = api
        .call("property_get", &json!({"name": "nope"}))
        .unwrap_err();
    assert_eq!(e.code, "not_found");
    // Nothing outside the root is opened or read.
    let e = api
        .call("session_open", &json!({"script": "/etc/hostname"}))
        .unwrap_err();
    assert_eq!(e.code, "path");
    let e = api
        .call("design_source", &json!({"file": "../../../etc/hostname"}))
        .unwrap_err();
    assert_eq!(e.code, "path");
    // A read-only interface changes nothing.
    let e = api
        .call(
            "proposal_add",
            &json!({"kind": "assume", "expr": "!push", "rationale": "x"}),
        )
        .unwrap_err();
    assert_eq!(e.code, "mode");
    let e = api
        .call("tcl_eval", &json!({"command": "clear -all"}))
        .unwrap_err();
    assert_eq!(e.code, "mode");
}

#[test]
fn counter_replies_match_the_goldens() {
    let Some(api) = api(Mode::ReadOnly, "counter") else {
        return;
    };
    let open = call(
        &api,
        "session_open",
        json!({"script": "tests/fpv/counter/counter.vcf.tcl"}),
    );
    golden("counter_open", &open);
    golden(
        "counter_properties",
        &call(&api, "property_list", json!({})),
    );
    // From files: no script, no properties yet.
    let open = call(
        &api,
        "session_open",
        json!({"files": ["tests/fpv/counter/counter.sv"], "top": "counter", "clock": "clk", "reset": "!rst_n"}),
    );
    golden("counter_open_files", &open);
    // A script given as a design file is pointed to the right argument.
    let e = api
        .call(
            "session_open",
            &json!({"files": ["tests/fpv/counter/counter.jg.tcl"]}),
        )
        .unwrap_err();
    assert!(
        e.code == "arguments" && e.message.contains("`script`"),
        "{e:?}"
    );
    // A setup that fails says why, as data: this file is not SystemVerilog.
    let open = call(&api, "session_open", json!({"files": ["README.md"]}));
    assert_eq!(open["ok"], false);
    assert!(
        open["error"].as_str().is_some_and(|e| !e.is_empty()),
        "{open}"
    );
}

/// A window that records what it is asked to do.
struct FakeWindow(std::sync::Mutex<Vec<Value>>);

impl informal_mcp::Gui for FakeWindow {
    fn state(&self) -> Result<Value, String> {
        Ok(
            json!({"selected_property": "a_wrong", "view": "table", "filter": "", "trace": null, "source": null}),
        )
    }
    fn act(&self, action: &Value) -> Result<Value, String> {
        if action["name"] == "nope" {
            return Err("no property named nope".into());
        }
        self.0.lock().unwrap().push(action.clone());
        Ok(json!({"selected_property": action["name"], "view": "trace",
                  "trace": {"property": action["name"], "cursor": action["frame"], "signals": []}}))
    }
}

/// The window tools exist only with a window; they pass the action on and
/// return what the window then shows.
#[test]
fn window_tools_need_a_window_and_drive_it() {
    let work = std::env::temp_dir().join(format!("informal-mcp-gui-{}", std::process::id()));
    let opts = Options {
        mode: Mode::ReadOnly,
        root: root(),
        workdir: work.clone(),
        max_time: Duration::from_secs(5),
    };
    let api = Arc::new(Api::spawn(Vec::new(), work, opts));
    let names = |api: &Api| -> Vec<&'static str> {
        tools::for_mode(api.mode(), api.has_gui())
            .iter()
            .map(|t| t.name)
            .collect()
    };
    assert!(!names(&api).iter().any(|n| n.starts_with("gui_")));
    let e = api.call("gui_state", &json!({})).unwrap_err();
    assert_eq!(e.code, "no_gui");
    let window = Arc::new(FakeWindow(Default::default()));
    api.set_gui(window.clone());
    assert_eq!(
        names(&api).iter().filter(|n| n.starts_with("gui_")).count(),
        12
    );
    golden(
        "tools_gui",
        &tools::gui()
            .iter()
            .map(|t| json!({"name": t.name, "description": t.description, "input": t.input, "output": t.output}))
            .collect::<Vec<_>>()
            .into(),
    );
    let seen = call(&api, "gui_state", json!({}));
    assert_eq!(seen["window"]["selected_property"], "a_wrong");
    let shown = call(
        &api,
        "gui_open_trace",
        json!({"name": "a_wrong", "frame": 4}),
    );
    assert_eq!(shown["done"], "open_trace");
    assert_eq!(shown["window"]["trace"]["cursor"], 4);
    call(
        &api,
        "gui_highlight_source",
        json!({"file": "tests/fpv/fifo/fifo.sv", "first_line": 40}),
    );
    call(&api, "gui_add_signals", json!({"signals": ["fifo.count"]}));
    call(&api, "gui_select_property", json!({"name": "a_data"}));
    call(
        &api,
        "gui_set_view",
        json!({"view": "schematic", "layout_preset": "cex-debug"}),
    );
    call(
        &api,
        "gui_toggle_why_cex",
        json!({"open": true, "slice_only": true}),
    );
    call(
        &api,
        "gui_annotate_trace",
        json!({"annotations": [{"frame": 4, "signal": "fifo.count", "label": "hits 3", "tone": "danger"}]}),
    );
    call(
        &api,
        "gui_present_walkthrough",
        json!({"title": "FIFO CEX", "steps": [{"label": "Cycle 4", "note": "count reaches 3", "frame": 4}]}),
    );
    call(
        &api,
        "gui_open_schematic",
        json!({"name": "a_wrong", "max_depth": 2}),
    );
    call(&api, "gui_capture_view", json!({"target": "trace"}));
    let actions = window.0.lock().unwrap().clone();
    assert_eq!(actions.len(), 10);
    assert_eq!(
        &actions[..4],
        [
            json!({"action": "open_trace", "name": "a_wrong", "frame": 4}),
            json!({"action": "highlight_source", "file": "tests/fpv/fifo/fifo.sv", "first_line": 40, "last_line": 40}),
            json!({"action": "add_signals", "signals": ["fifo.count"]}),
            json!({"action": "select_property", "name": "a_data"}),
        ]
    );
    // What the window refuses comes back as the tool's error.
    let e = api
        .call("gui_select_property", &json!({"name": "nope"}))
        .unwrap_err();
    assert_eq!(
        (e.code, e.message.as_str()),
        ("rejected", "no property named nope")
    );
    let e = api.call("gui_add_signals", &json!({})).unwrap_err();
    assert_eq!(e.code, "arguments");
    let e = api
        .call("gui_highlight_source", &json!({"file": "x.sv"}))
        .unwrap_err();
    assert_eq!(e.code, "arguments");
}

#[test]
fn an_agent_finds_the_failing_assertion_and_proposes_a_fix() {
    let Some(api) = api(Mode::Auto, "agent") else {
        return;
    };
    let mut c = Client::new(api);
    let init = c.request("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}}));
    assert_eq!(init["protocolVersion"], "2025-06-18");
    assert_eq!(init["serverInfo"]["name"], "informal");
    c.server
        .handle(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
    let listed = c.request("tools/list", json!({}));
    assert_eq!(
        listed["tools"].as_array().unwrap().len(),
        tools::all().len()
    );

    // 1. Open the design and find what fails.
    let open = c.tool(
        "session_open",
        json!({"script": "tests/fpv/fifo/fifo.jg.tcl"}),
    );
    assert_eq!(open["summary"]["properties"]["by_status"]["cex"], 1);
    let failing = c.tool("property_list", json!({"kind": "assert", "status": "cex"}));
    let prop = &failing["properties"][0];
    assert_eq!(prop["name"], "a_wrong");
    // 2. Where it was written, and what it says.
    let line = prop["source"]["line"].as_u64().unwrap();
    let src = c.tool(
        "design_source",
        json!({"file": prop["source"]["file"], "first_line": line, "last_line": line}),
    );
    assert!(src["lines"][0].as_str().unwrap().contains("count != 3'd3"));
    // 3. The trace as data: count walks up to 3, which a 4-entry FIFO may.
    let trace = c.tool(
        "trace_get",
        json!({"name": "a_wrong", "signals": ["count", "push", "pop"]}),
    );
    let hit = trace["hit_at"][0].as_u64().unwrap() as usize;
    let count = trace["signals"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "fifo.count")
        .unwrap();
    assert_eq!(count["values"][hit], "3");
    // 4. The fix: the assertion is wrong, not the design. Propose the
    // bound the design keeps, and let the engines say whether it holds.
    let fix = c.tool(
        "proposal_add",
        json!({"kind": "assert", "name": "a_count_legal", "expr": "count <= 3'd4",
               "rationale": "a_wrong forbids count == 3, a legal fill level of a 4-entry FIFO; the bound is 4"}),
    );
    assert_eq!(fix["proposal"]["state"], "applied");
    let proved = c.tool(
        "prove",
        json!({"properties": ["a_count_legal"], "time_limit_s": 30}),
    );
    assert_eq!(proved["results"][0]["status"], "proven");
    assert_eq!(proved["results"][0]["origin"], "ai");

    // MCP App SEP-1865 resource discovery and read (`ui://informal/workbench.html`).
    let resources = c.request("resources/list", json!({}));
    assert_eq!(
        resources["resources"][0]["uri"],
        "ui://informal/workbench.html"
    );
    assert_eq!(
        resources["resources"][0]["mimeType"],
        "text/html;profile=mcp-app"
    );
    let read_res = c.request(
        "resources/read",
        json!({"uri": "ui://informal/workbench.html"}),
    );
    assert_eq!(
        read_res["contents"][0]["mimeType"],
        "text/html;profile=mcp-app"
    );
    assert!(read_res["contents"][0]["text"]
        .as_str()
        .unwrap()
        .contains("<html"));

    // Protocol errors: an unknown tool and an unknown method.
    c.server
        .handle(r#"{"jsonrpc":"2.0","id":"x","method":"tools/call","params":{"name":"nope"}}"#);
    let e = c.rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(e["error"]["code"], -32602);
    c.server
        .handle(r#"{"jsonrpc":"2.0","id":"y","method":"unknown/method"}"#);
    assert_eq!(
        c.rx.recv_timeout(Duration::from_secs(5)).unwrap()["error"]["code"],
        -32601
    );
    c.server.handle("not json");
    assert_eq!(
        c.rx.recv_timeout(Duration::from_secs(5)).unwrap()["error"]["code"],
        -32700
    );
    // A tool's own error is a result the model can read.
    let r = c.request(
        "tools/call",
        json!({"name": "trace_get", "arguments": {"name": "a_count_legal"}}),
    );
    assert_eq!(r["isError"], true);
    assert!(r["content"][0]["text"]
        .as_str()
        .unwrap()
        .contains("no_trace"));
}
