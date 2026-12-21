//! Integration tests for proposal lifecycle, background prove polling,
//! ACI diagnosis (`cex_diagnose`, `convergence_diagnose`), `proposal_validate`
//! scratch-task soundness checks, Poka-Yoke errors, and hydrated MCP prompts.

mod common;

use common::{api, call};
use informal_mcp::{Mode, Server};
use serde_json::{json, Value};
use std::sync::{mpsc, Arc};
use std::time::Duration;

/// In propose mode a change waits for a person; in automatic mode it is
/// applied, tagged, and its effect on results is said and undone.
#[test]
fn proposals_wait_for_a_person_and_ai_changes_are_tagged_and_undone() {
    let Some(api) = api(Mode::Propose, "propose") else {
        return;
    };
    call(
        &api,
        "session_open",
        json!({"script": "tests/fpv/fifo/fifo.jg.tcl"}),
    );
    let p = call(
        &api,
        "proposal_add",
        json!({"kind": "assume", "name": "m_no_push", "expr": "!push", "rationale": "try an empty FIFO"}),
    );
    assert_eq!(p["proposal"]["state"], "pending");
    let id = p["proposal"]["id"].as_u64().unwrap() as u32;
    // Not in the session yet.
    assert_eq!(
        call(&api, "property_list", json!({"origin": "ai"}))["properties"],
        json!([])
    );
    assert_eq!(
        call(&api, "session_summary", json!({}))["ai"]["pending_proposals"],
        1
    );
    // What the session would reject is rejected when proposed.
    let e = api
        .call(
            "proposal_add",
            &json!({"kind": "assert", "expr": "no_such_signal == 1", "rationale": "x"}),
        )
        .unwrap_err();
    assert_eq!(e.code, "rejected");
    assert!(e.message.contains("no_such_signal"), "{}", e.message);
    let e = api
        .call(
            "proposal_add",
            &json!({"kind": "cut_point", "signal": "nope", "rationale": "x"}),
        )
        .unwrap_err();
    assert_eq!(e.code, "rejected");
    // A Tcl command waits too.
    let t = call(
        &api,
        "tcl_eval",
        json!({"command": "set_prove_time_limit 5s", "rationale": "faster"}),
    );
    assert_eq!(t["proposal"]["state"], "pending");
    assert_eq!(t["proposal"]["kind"], "command");
    let command = t["proposal"]["id"].as_u64().unwrap() as u32;
    assert_eq!(
        api.decide(command, false).unwrap()["proposal"]["state"],
        "rejected"
    );
    // The person accepts the assumption: it is in the session, tagged.
    assert_eq!(
        api.decide(id, true).unwrap()["proposal"]["state"],
        "applied"
    );
    let ai = call(&api, "property_list", json!({"origin": "ai"}));
    assert_eq!(ai["properties"][0]["name"], "m_no_push");
    assert_eq!(api.decide(id, true).unwrap_err().code, "rejected");
    // A result found with it in the model says so.
    let r = call(
        &api,
        "prove",
        json!({"properties": ["c_full", "a_count_max"], "time_limit_s": 30}),
    );
    assert_eq!(r["counts"], json!({"proven": 1, "unreachable": 1}));
    for p in r["results"].as_array().unwrap() {
        assert_eq!(p["under_ai"], json!(["m_no_push"]), "{p}");
    }
    // Undo removes it and resets exactly those results.
    let u = call(&api, "proposal_undo", json!({"id": id}));
    assert_eq!(u["undone"], json!([id]));
    assert_eq!(u["reset"], json!(["a_count_max", "c_full"]));
    let after = call(&api, "property_list", json!({"name": "c_full"}));
    assert_eq!(after["properties"][0]["status"], "unprocessed");
    assert_eq!(
        call(&api, "property_list", json!({"origin": "ai"}))["properties"],
        json!([])
    );
    let list = call(&api, "proposal_list", json!({}));
    let states: Vec<&str> = list["proposals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["state"].as_str().unwrap())
        .collect();
    assert_eq!(states, ["undone", "rejected"]);
}

#[test]
fn a_cut_point_is_tagged_and_a_prove_can_run_without_waiting() {
    let Some(api) = api(Mode::Auto, "auto") else {
        return;
    };
    call(
        &api,
        "session_open",
        json!({"script": "tests/fpv/fifo/fifo.jg.tcl"}),
    );
    let p = call(
        &api,
        "proposal_add",
        json!({"kind": "cut_point", "signal": "fifo.count", "rationale": "free the counter"}),
    );
    assert_eq!(p["proposal"]["state"], "applied");
    assert_eq!(p["proposal"]["text"], "count");
    let s = call(&api, "session_summary", json!({}));
    assert_eq!(
        (&s["cut_points"], &s["ai"]["cut_points"]),
        (&json!(["count"]), &json!(1))
    );
    // With count free, the bound on it no longer holds; started without
    // waiting, the result comes with prove_status.
    let started = call(
        &api,
        "prove",
        json!({"properties": ["a_count_max"], "wait": false}),
    );
    assert_eq!(started["started"], true);
    let result = loop {
        let st = call(&api, "prove_status", json!({}));
        if st["running"] == false {
            break st["result"].clone();
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(result["results"][0]["status"], "cex", "{result}");
    assert_eq!(result["results"][0]["under_ai"], json!(["stopat count"]));
    // Undo everything: the cut is gone and the result is reset.
    let u = call(&api, "proposal_undo", json!({}));
    assert_eq!(u["reset"], json!(["a_count_max"]));
    assert_eq!(
        call(&api, "session_summary", json!({}))["cut_points"],
        json!([])
    );
    // The escape hatch runs in automatic mode; a new session forgets the
    // proposals of the last one.
    let t = call(
        &api,
        "tcl_eval",
        json!({"command": "get_property_list -include {type cover}"}),
    );
    assert_eq!(
        (&t["ok"], &t["result"]),
        (&json!(true), &json!("c_full c_status3 c_count5"))
    );
    let t = call(&api, "tcl_eval", json!({"command": "no_such_command"}));
    assert_eq!(t["ok"], false);
    call(
        &api,
        "session_open",
        json!({"script": "tests/fpv/counter/counter.jg.tcl"}),
    );
    assert_eq!(
        call(&api, "proposal_list", json!({}))["proposals"],
        json!([])
    );
    let log = call(&api, "session_log", json!({"last": 500}));
    let lines: Vec<&str> = log["lines"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        lines.contains(&"AI-added cut point (stopat) count"),
        "{lines:#?}"
    );
}

#[test]
fn slice1_aci_diagnose_proposal_validate_poka_yoke_and_prompts() {
    let Some(api) = api(Mode::Propose, "slice1") else {
        return;
    };
    call(
        &api,
        "session_open",
        json!({"script": "tests/fpv/counter/counter.jg.tcl"}),
    );
    call(&api, "prove", json!({}));

    // 1. Poka-Yoke errors: typo property name yields fuzzy candidate + suggested_tool + hint.
    let typo = api
        .call("property_get", &json!({"name": "a_nevr9"}))
        .unwrap_err();
    assert_eq!(typo.code, "not_found");
    assert_eq!(typo.suggested_tool, Some("property_list"));
    assert!(typo.hint.is_some());
    assert!(typo.candidates.iter().any(|c| c == "a_never9"));

    let no_trace = api
        .call("cex_diagnose", &json!({"name": "a_max"}))
        .unwrap_err();
    assert_eq!(no_trace.code, "no_trace");
    assert_eq!(no_trace.suggested_tool, Some("property_get"));
    assert!(no_trace.hint.is_some());

    // 2. Single-call `cex_diagnose`: causal slice + trimmed active trace + signal roles + drivers + triage_hint.
    let diag = call(&api, "cex_diagnose", json!({"name": "a_never9"}));
    assert_eq!(diag["schema"], "informal.cex_diagnose/1");
    assert_eq!(diag["property"]["name"], "a_never9");
    assert_eq!(diag["property"]["status"], "cex");
    assert!(!diag["causal_slice"]["events"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(!diag["active_trace"]["signals"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(!diag["driver_snippets"].as_array().unwrap().is_empty());
    assert!(!diag["triage_hint"].as_str().unwrap().is_empty());
    let roles = diag["signal_roles"].as_object().unwrap();
    assert!(roles
        .values()
        .any(|v| v == "primary_input" || v == "dut_output"));

    // 3. Single-call `convergence_diagnose`: cone + complexity + ranked recommendations.
    let conv = call(&api, "convergence_diagnose", json!({"name": "a_max"}));
    assert_eq!(conv["schema"], "informal.convergence_diagnose/1");
    assert!(!conv["recommendations"].as_array().unwrap().is_empty());

    // 4. `proposal_validate`: zero-side-effect scratch-task soundness oracle.
    let summary_before = call(&api, "session_summary", json!({}));
    let props_before = call(&api, "property_list", json!({}));

    // 4a. Over-constraining assumption (`!en`) kills reachable cover `c_done` -> REJECT.
    let killed = call(
        &api,
        "proposal_validate",
        json!({"kind": "assume", "expr": "!en", "targets": ["a_never9"], "check_covers": true}),
    );
    assert_eq!(killed["schema"], "informal.validate/1");
    assert_eq!(killed["verdict"], "reject");
    assert_eq!(killed["ready_to_propose"], false);
    assert!(killed["lost_covers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c == "c_done"));

    // 4b. Contradictory assumption (`en && !en`) -> environment conflict -> REJECT.
    let conflict = call(
        &api,
        "proposal_validate",
        json!({"kind": "assume", "expr": "en && !en", "check_covers": false}),
    );
    assert_eq!(conflict["verdict"], "reject");
    assert_eq!(conflict["environment"]["conflict"], true);

    // 4c. DUT-output constraint in `assume` -> SVA-FPV-001 static overconstraint warning.
    let out_warn = call(
        &api,
        "proposal_validate",
        json!({"kind": "assume", "expr": "q <= 4'd8", "targets": ["a_never9"], "check_covers": false, "check_dead_end": false}),
    );
    assert!(out_warn["overconstraint_warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w.as_str().unwrap().contains("SVA-FPV-001")));

    // 4d. Sound helper assertion (`q <= 4'd9`) -> PASS.
    let good_lemma = call(
        &api,
        "proposal_validate",
        json!({"kind": "assert", "name": "h_q_bound", "expr": "q <= 4'd9", "targets": []}),
    );
    assert_eq!(good_lemma["verdict"], "pass");
    assert_eq!(good_lemma["ready_to_propose"], true);
    assert_eq!(good_lemma["candidate_result"]["status"], "proven");

    // 4e. False assertion (`q != 4'd9`) -> REJECT.
    let bad_lemma = call(
        &api,
        "proposal_validate",
        json!({"kind": "assert", "name": "h_false", "expr": "q != 4'd9", "targets": []}),
    );
    assert_eq!(bad_lemma["verdict"], "reject");
    assert_eq!(bad_lemma["candidate_result"]["status"], "cex");

    // 4f. Verify ZERO mutation to the real session after all 5 scratch validations!
    assert_eq!(call(&api, "session_summary", json!({})), summary_before);
    assert_eq!(call(&api, "property_list", json!({})), props_before);

    // 5. MCP `prompts/list`, hydrated `prompts/get`, and unknown-tool fuzzy suggestion.
    let (tx, rx) = mpsc::channel::<Value>();
    let server = Server::new(api.clone(), move |msg| {
        let _ = tx.send(msg.clone());
    });
    server.handle(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#);
    let init = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(init["result"]["capabilities"]["prompts"].is_object());

    server.handle(r#"{"jsonrpc":"2.0","id":2,"method":"prompts/list"}"#);
    let plist = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let pnames: Vec<&str> = plist["result"]["prompts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["name"].as_str())
        .collect();
    assert!(pnames.contains(&"triage_cex"));
    assert!(pnames.contains(&"close_undetermined"));
    assert!(pnames.contains(&"spec_to_sva"));
    assert!(pnames.contains(&"audit_signoff"));

    server.handle(
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "prompts/get",
            "params": {"name": "spec_to_sva", "arguments": {"requirement": "q never exceeds 9"}}
        })
        .to_string(),
    );
    let pget = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let ptxt = pget["result"]["messages"][0]["content"]["text"]
        .as_str()
        .unwrap();
    assert!(ptxt.contains("counter"));
    assert!(ptxt.contains("en"));
    assert!(ptxt.contains("q[3:0]"));

    // Unknown tool suggestion
    server.handle(r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"cex_diagnoze","arguments":{}}}"#);
    let unk = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(unk["error"]["code"], -32602);
    assert!(unk["error"]["message"]
        .as_str()
        .unwrap()
        .contains("cex_diagnose"));

    // 6. `gui_present_cex` dispatches atomic `present_cex` with auto-synthesized steps & annotations.
    struct RecordingGui(std::sync::Mutex<Vec<Value>>);
    impl informal_mcp::Gui for RecordingGui {
        fn state(&self) -> Result<Value, String> {
            Ok(json!({"selected_property": "a_never9", "view": "trace"}))
        }
        fn act(&self, action: &Value) -> Result<Value, String> {
            self.0.lock().unwrap().push(action.clone());
            Ok(
                json!({"selected_property": "a_never9", "view": "trace", "layout_preset": "cex-debug"}),
            )
        }
    }
    let rec = Arc::new(RecordingGui(std::sync::Mutex::new(Vec::new())));
    api.set_gui(rec.clone());
    let presented = call(
        &api,
        "gui_present_cex",
        json!({"name": "a_never9", "slice_only": true}),
    );
    assert_eq!(presented["done"], "present_cex");
    let acts = rec.0.lock().unwrap();
    assert_eq!(acts.len(), 1);
    assert_eq!(acts[0]["action"], "present_cex");
    assert_eq!(acts[0]["layout_preset"], "cex-debug");
    assert_eq!(acts[0]["slice_only"], true);
    assert!(!acts[0]["steps"].as_array().unwrap().is_empty());
    assert!(!acts[0]["annotations"].as_array().unwrap().is_empty());
}

#[test]
fn proposal_validate_broken_assume_fails_closed() {
    let Some(api) = api(Mode::Propose, "validate-broken-assume") else {
        return;
    };
    call(
        &api,
        "session_open",
        json!({"script": "tests/fpv/counter/counter.jg.tcl"}),
    );

    // Syntactically malformed assumption (`en &&`) passes name checks during
    // `add_property_in` and fails lowering inside `environment_now(depth)`.
    // `proposal_validate` must fail closed with `verdict: "reject"` and
    // `ready_to_propose: false` instead of returning `"pass"`.
    let broken = call(
        &api,
        "proposal_validate",
        json!({
            "kind": "assume",
            "expr": "en &&",
            "targets": [],
            "check_covers": false,
            "check_dead_end": false
        }),
    );
    assert_eq!(broken["schema"], "informal.validate/1");
    assert_eq!(broken["verdict"], "reject", "{broken:#}");
    assert_eq!(broken["ready_to_propose"], false, "{broken:#}");
    assert!(
        broken["environment"]["error"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "expected recorded environment error in {broken:#}"
    );
    assert_eq!(broken["environment"]["checked"], false);
}
