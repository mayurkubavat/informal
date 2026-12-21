//! Formal App MCP tool handlers (`prove_cache`, `check_cov`, `check_conn`,
//! `check_xprop`, `check_spv`, `check_sec`, `check_csr`, and `check_protocol`)
//! with shared Tcl quoting/argument validation and `Mode::ReadOnly` /
//! `Mode::Propose` enforcement.

mod security_equiv;

use super::{
    err, opt_bool, opt_str, prop_view, req_str, strings, wrong, Api, ApiError, Mode, Proposal,
    Reply,
};
use serde_json::{json, Value};
use std::path::Path;

/// Quote a string as a single inert Tcl word so it can never break out into
/// another command, variable substitution, or command substitution.
pub(super) fn tcl_quote(s: &str) -> Result<String, ApiError> {
    if s.contains('\0') {
        return Err(err("arguments", "argument must not contain NUL bytes"));
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '$' => out.push_str("\\$"),
            '[' => out.push_str("\\["),
            ']' => out.push_str("\\]"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    Ok(out)
}

pub(super) fn validate_ident_arg(what: &str, s: &str) -> Result<(), ApiError> {
    if s.trim().is_empty() || s.contains(['{', '}', '\\', '[', ']', '$', ';', '\n', '\r', '\0']) {
        return Err(err("arguments", format!("{what} `{s}` cannot be used")));
    }
    Ok(())
}

pub(super) fn validate_signal_arg(what: &str, s: &str) -> Result<(), ApiError> {
    if s.trim().is_empty() || s.contains(['{', '}', '\\', '$', ';', '\n', '\r', '\0']) {
        return Err(err("arguments", format!("{what} `{s}` cannot be used")));
    }
    Ok(())
}

pub(super) fn validate_expr_arg(what: &str, s: &str) -> Result<(), ApiError> {
    if s.trim().is_empty() || s.contains([';', '\\', '\n', '\r', '\0']) {
        return Err(err("arguments", format!("{what} `{s}` cannot be used")));
    }
    let mut depth: i32 = 0;
    for ch in s.chars() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth < 0 {
                    return Err(err(
                        "arguments",
                        format!("{what} `{s}` has unbalanced braces"),
                    ));
                }
            }
            _ => {}
        }
    }
    if depth != 0 {
        return Err(err(
            "arguments",
            format!("{what} `{s}` has unbalanced braces"),
        ));
    }
    Ok(())
}

pub(super) fn validate_path_arg(what: &str, p: &Path) -> Result<String, ApiError> {
    let s = p.display().to_string();
    if s.trim().is_empty() || s.contains(['{', '}', '\\', '[', ']', '$', ';', '\n', '\r', '\0']) {
        return Err(err("arguments", format!("{what} `{s}` cannot be used")));
    }
    Ok(s)
}

pub(super) fn prove_task_props(s: &mut informal_fpv::Session, task: &str) -> Result<(), ApiError> {
    let t = s.task_name(task).map_err(|e| err("rejected", e))?;
    let which: Vec<usize> = s
        .props_of(&t)
        .into_iter()
        .filter(|&i| s.props[i].enabled && s.props[i].kind != informal_fpv::Kind::Assume)
        .collect();
    if !which.is_empty() {
        s.prove(&which)
            .map_err(|e| err("rejected", format!("{e:#}")))?;
    }
    Ok(())
}

impl Api {
    pub(super) fn propose_app_command(&self, cmd: String, rationale: String) -> Reply {
        self.propose(Proposal {
            id: 0,
            kind: "command".into(),
            name: None,
            text: cmd,
            rationale,
            state: "pending".into(),
            error: None,
        })
    }

    pub(in crate::api) fn prove_cache(&self, args: &Value) -> Reply {
        self.changing()?;
        let enabled = opt_bool(args, "enabled")?;
        let mode = opt_str(args, "mode")?;
        let path_opt = match opt_str(args, "path")? {
            Some(raw) => Some(self.below_root_or_new(&raw)?),
            None => None,
        };
        if let Some(ref m) = mode {
            if !matches!(m.as_str(), "rw" | "ro" | "wo") {
                return Err(wrong("mode", "one of rw, ro, wo"));
            }
        }
        self.on_shell(false, move |sh| {
            let mut s = sh.session.borrow_mut();
            if let Some(en) = enabled {
                s.prove_cache = en;
            }
            if let Some(p) = path_opt {
                s.prove_cache_dir = Some(p);
            }
            if let Some(m) = mode {
                s.prove_cache_mode = informal_fpv::cache::CacheMode::parse(&m)
                    .ok_or_else(|| wrong("mode", "one of rw, ro, wo"))?;
            }
            let mode_str = match s.prove_cache_mode {
                informal_fpv::cache::CacheMode::ReadWrite => "rw",
                informal_fpv::cache::CacheMode::ReadOnly => "ro",
                informal_fpv::cache::CacheMode::WriteOnly => "wo",
            };
            let mut reply = serde_json::Map::new();
            reply.insert("schema".into(), json!("informal.prove_cache/1"));
            reply.insert("enabled".into(), json!(s.prove_cache));
            reply.insert("mode".into(), json!(mode_str));
            if let Some(ref dir) = s.prove_cache_dir {
                reply.insert("path".into(), json!(dir.display().to_string()));
            }
            Ok(Value::Object(reply))
        })?
    }

    pub(in crate::api) fn check_cov(&self, args: &Value, long: bool) -> Reply {
        let action = req_str(args, "action")?;
        if !matches!(action.as_str(), "init" | "measure" | "clear" | "list") {
            return Err(wrong(
                "action",
                &format!("init, measure, list, or clear (got {action})"),
            ));
        }
        if action != "list" {
            self.changing()?;
        }
        let models = strings(args, "models")?;
        let proof_core = opt_bool(args, "proof_core")?.unwrap_or(false);
        let mut parsed_models = Vec::new();
        for m in &models {
            validate_ident_arg("model", m)?;
            for cm in informal_fpv::cov::CovModel::parse_list(m).map_err(|e| err("rejected", e))? {
                if !parsed_models.contains(&cm) {
                    parsed_models.push(cm);
                }
            }
        }
        if action != "list" && self.opts.mode == Mode::Propose {
            let cmd = match action.as_str() {
                "init" => {
                    let mut c = String::from("check_cov -init");
                    if !models.is_empty() {
                        c.push_str(&format!(" -model {}", tcl_quote(&models.join(" "))?));
                    }
                    if proof_core {
                        c.push_str(" -enable_prove_based_proof_core");
                    }
                    c
                }
                "measure" => {
                    let mut c = String::from("check_cov -measure");
                    if !models.is_empty() {
                        c.push_str(&format!(" -type {}", tcl_quote(&models.join(" "))?));
                    }
                    c
                }
                "clear" => "check_cov -clear".into(),
                _ => unreachable!(),
            };
            let rationale = opt_str(args, "rationale")?
                .unwrap_or_else(|| format!("Run formal coverage action `{action}`"));
            return self.propose_app_command(cmd, rationale);
        }
        self.on_shell(long, move |sh| {
            match action.as_str() {
                "init" => {
                    let mut s = sh.session.borrow_mut();
                    let imported_hits = std::mem::take(&mut s.cov.imported_hits);
                    let security_patterns = std::mem::take(&mut s.cov.security_patterns);
                    s.cov = informal_fpv::cov::CovState {
                        initialized: true,
                        models: parsed_models,
                        prove_based: proof_core,
                        waivers: Vec::new(),
                        items: Vec::new(),
                        measured: false,
                        imported_hits,
                        security_patterns,
                        formal_checks_run: 0,
                        sim_skipped: 0,
                    };
                }
                "measure" => {
                    let mut s = sh.session.borrow_mut();
                    informal_fpv::cov::measure(&mut s, &[], &parsed_models, None)
                        .map_err(|e| err("rejected", e))?;
                }
                "clear" => {
                    sh.session.borrow_mut().cov = Default::default();
                }
                "list" => {}
                _ => unreachable!(),
            }
            let s = sh.session.borrow();
            let active_models: Vec<String> = s
                .cov
                .active_models()
                .into_iter()
                .map(|m| m.as_str().to_string())
                .collect();
            let items: Vec<Value> = s
                .cov
                .items
                .iter()
                .map(|it| {
                    json!({
                        "id": it.id,
                        "task": it.task,
                        "model": it.model.as_str(),
                        "name": it.name,
                        "status": it.status.word(),
                        "detail": it.detail,
                    })
                })
                .collect();
            let report = informal_fpv::cov::format_report(&s.cov, None, None, &[], false);
            Ok(json!({
                "schema": "informal.cov/1",
                "initialized": s.cov.initialized,
                "measured": s.cov.measured,
                "proof_core": s.cov.prove_based,
                "models": active_models,
                "report": report,
                "items": items,
            }))
        })?
    }

    pub(in crate::api) fn check_conn(&self, args: &Value, long: bool) -> Reply {
        let action = req_str(args, "action")?;
        if !matches!(action.as_str(), "load" | "prove" | "clear" | "list") {
            return Err(wrong(
                "action",
                &format!("load, prove, list, or clear (got {action})"),
            ));
        }
        if action != "list" {
            self.changing()?;
        }
        let csv_path = match opt_str(args, "file")? {
            Some(f) => {
                validate_signal_arg("file", &f)?;
                let p = self.below_root(&f)?;
                validate_path_arg("file", &p)?;
                Some(p)
            }
            None => None,
        };
        if action == "load" && csv_path.is_none() {
            return Err(err("arguments", "`file` is required when action is `load`"));
        }
        if action != "list" && self.opts.mode == Mode::Propose {
            let cmd = match action.as_str() {
                "load" => format!(
                    "check_conn -load {}",
                    tcl_quote(&csv_path.as_ref().unwrap().display().to_string())?
                ),
                "prove" => "check_conn -prove".into(),
                "clear" => "check_conn -clear".into(),
                _ => unreachable!(),
            };
            let rationale = opt_str(args, "rationale")?
                .unwrap_or_else(|| format!("Run connectivity check action `{action}`"));
            return self.propose_app_command(cmd, rationale);
        }
        self.on_shell(long, move |sh| {
            match action.as_str() {
                "load" => {
                    let p = csv_path.expect("validated above");
                    let mut s = sh.session.borrow_mut();
                    informal_fpv::conn::load_csv_into_session(
                        &mut s,
                        &p,
                        informal_fpv::conn::DEFAULT_CONN_TASK,
                    )
                    .map_err(|e| err("rejected", e))?;
                }
                "prove" => {
                    let mut s = sh.session.borrow_mut();
                    prove_task_props(&mut s, informal_fpv::conn::DEFAULT_CONN_TASK)?;
                }
                "clear" => {
                    let mut s = sh.session.borrow_mut();
                    let task_name = informal_fpv::conn::DEFAULT_CONN_TASK;
                    if s.tasks.iter().any(|t| t.name == task_name) {
                        s.props.retain(|p| {
                            !(p.task == task_name && p.kind == informal_fpv::Kind::Assert)
                        });
                    }
                }
                "list" => {}
                _ => unreachable!(),
            }
            let s = sh.session.borrow();
            let props: Vec<Value> = s
                .props
                .iter()
                .filter(|p| p.task == informal_fpv::conn::DEFAULT_CONN_TASK)
                .map(|p| prop_view(p, false))
                .collect();
            Ok(json!({
                "schema": "informal.conn/1",
                "count": props.len(),
                "properties": props,
            }))
        })?
    }

    pub(in crate::api) fn check_xprop(&self, args: &Value, long: bool) -> Reply {
        let action = req_str(args, "action")?;
        if !matches!(action.as_str(), "init" | "prove" | "clear" | "list") {
            return Err(wrong(
                "action",
                &format!("init, prove, list, or clear (got {action})"),
            ));
        }
        if action != "list" {
            self.changing()?;
        }
        let targets = strings(args, "targets")?;
        let x_sources = strings(args, "x_sources")?;
        let to = strings(args, "to")?;
        let mut parsed_targets = Vec::new();
        for t in &targets {
            validate_ident_arg("target", t)?;
            for tok in t.split(|c: char| c.is_whitespace() || c == ',') {
                if tok.is_empty() {
                    continue;
                }
                let lower = tok.to_ascii_lowercase();
                if !matches!(
                    lower.as_str(),
                    "outputs" | "control" | "memories" | "assertions" | "all"
                ) {
                    return Err(wrong(
                        "targets",
                        &format!("one of outputs, control, memories, assertions, all (got {tok})"),
                    ));
                }
                parsed_targets.push(lower);
            }
        }
        let mut parsed_sources = Vec::new();
        for src in &x_sources {
            validate_signal_arg("x_source", src)?;
            parsed_sources.extend(src.split_whitespace().map(String::from));
        }
        let mut parsed_to = Vec::new();
        for dst in &to {
            validate_signal_arg("to", dst)?;
            parsed_to.extend(dst.split_whitespace().map(String::from));
        }
        if action != "list" && self.opts.mode == Mode::Propose {
            let cmd = match action.as_str() {
                "init" => {
                    let mut c = String::from("check_xprop -init");
                    if !parsed_targets.is_empty() {
                        c.push_str(&format!(
                            " -targets {}",
                            tcl_quote(&parsed_targets.join(" "))?
                        ));
                    }
                    for src in &parsed_sources {
                        c.push_str(&format!(" -x_source {}", tcl_quote(src)?));
                    }
                    for dst in &parsed_to {
                        c.push_str(&format!(" -to {}", tcl_quote(dst)?));
                    }
                    c
                }
                "prove" => "check_xprop -prove".into(),
                "clear" => "check_xprop -clear".into(),
                _ => unreachable!(),
            };
            let rationale = opt_str(args, "rationale")?
                .unwrap_or_else(|| format!("Run X-propagation check action `{action}`"));
            return self.propose_app_command(cmd, rationale);
        }
        self.on_shell(long, move |sh| {
            match action.as_str() {
                "init" => {
                    let mut s = sh.session.borrow_mut();
                    s.xprop = informal_fpv::xprop::XpropState {
                        initialized: true,
                        categories: parsed_targets,
                        x_sources: parsed_sources,
                        explicit_targets: parsed_to,
                        waivers: Vec::new(),
                        items: Vec::new(),
                    };
                }
                "prove" => {
                    let mut s = sh.session.borrow_mut();
                    informal_fpv::xprop::prove(&mut s, None, None)
                        .map_err(|e| err("rejected", e))?;
                }
                "clear" => {
                    sh.session.borrow_mut().xprop = Default::default();
                }
                "list" => {}
                _ => unreachable!(),
            }
            let s = sh.session.borrow();
            let items: Vec<Value> = s
                .xprop
                .items
                .iter()
                .map(|it| {
                    let mut o = serde_json::Map::new();
                    o.insert("name".into(), json!(it.name));
                    o.insert("category".into(), json!(it.category));
                    o.insert("status".into(), json!(it.status.word()));
                    if let informal_fpv::xprop::XpropStatus::Cex { depth: Some(d) } = it.status {
                        o.insert("depth".into(), json!(d));
                    }
                    if let Some(ref eng) = it.engine {
                        o.insert("engine".into(), json!(eng));
                    }
                    if let Some(ref tr) = it.trace {
                        o.insert("trace".into(), json!(tr));
                    }
                    Value::Object(o)
                })
                .collect();
            let report = informal_fpv::xprop::format_report(&s.xprop);
            Ok(json!({
                "schema": "informal.xprop/1",
                "initialized": s.xprop.initialized,
                "report": report,
                "items": items,
            }))
        })?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Options;
    use crate::server::Server;
    use std::sync::{mpsc, Arc};
    use std::time::Duration;

    fn make_api(mode: Mode, root: &Path) -> Arc<Api> {
        Arc::new(Api::spawn(
            Vec::new(),
            root.join("work"),
            Options {
                mode,
                root: root.to_path_buf(),
                workdir: root.join("work"),
                max_time: Duration::from_secs(10),
            },
        ))
    }

    #[test]
    fn all_seven_apps_allow_list_in_read_only_and_reject_mutations() {
        let dir = std::env::temp_dir().join(format!("informal-mcp-apps-ro-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let api = make_api(Mode::ReadOnly, &dir);

        let apps = [
            ("check_cov", "informal.cov/1", json!({"action": "init"})),
            ("check_conn", "informal.conn/1", json!({"action": "clear"})),
            ("check_xprop", "informal.xprop/1", json!({"action": "init"})),
            ("check_spv", "informal.spv/1", json!({"action": "clear"})),
            ("check_sec", "informal.sec/1", json!({"action": "clear"})),
            ("check_csr", "informal.csr/1", json!({"action": "clear"})),
            (
                "check_protocol",
                "informal.protocol/1",
                json!({"action": "clear"}),
            ),
        ];

        let (tx, rx) = mpsc::channel::<Value>();
        let server = Server::new(api.clone(), move |msg| {
            let _ = tx.send(msg.clone());
        });

        for (idx, (tool, schema, mutate_args)) in apps.iter().enumerate() {
            // Direct Api::call allows `action: "list"`.
            let listed = api
                .call(tool, &json!({"action": "list"}))
                .unwrap_or_else(|e| panic!("{tool} list in ReadOnly failed: {e:?}"));
            assert_eq!(listed["schema"], *schema);

            // JSON-RPC Server::handle also allows `action: "list"` in ReadOnly.
            server.handle(
                &json!({
                    "jsonrpc": "2.0",
                    "id": idx + 1,
                    "method": "tools/call",
                    "params": {"name": tool, "arguments": {"action": "list"}}
                })
                .to_string(),
            );
            let reply = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(reply.get("error").is_none(), "{tool}: {reply}");
            assert_eq!(reply["result"]["isError"], false, "{tool}: {reply}");
            assert_eq!(reply["result"]["structuredContent"]["schema"], *schema);

            // Mutating actions are rejected with `mode` error.
            let err = api
                .call(tool, mutate_args)
                .expect_err(&format!("{tool} mutation must fail in ReadOnly"));
            assert_eq!(err.code, "mode", "{tool}: {err:?}");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn prove_cache_blocks_symlink_root_escape_and_allows_in_root_new_dir() {
        let base =
            std::env::temp_dir().join(format!("informal-mcp-cache-sym-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("workspace");
        let outside = base.join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        std::os::unix::fs::symlink(&outside, root.join("escape_link")).unwrap();
        std::os::unix::fs::symlink(outside.join("dangling_target"), root.join("dangling_link"))
            .unwrap();

        let api = make_api(Mode::Auto, &root);

        for bad in [
            "escape_link",
            "escape_link/nested_cache",
            "dangling_link",
            "dangling_link/sub",
            "../outside",
        ] {
            let e = api
                .call("prove_cache", &json!({"enabled": true, "path": bad}))
                .expect_err(&format!("prove_cache must reject `{bad}`"));
            assert_eq!(e.code, "path", "unexpected error for `{bad}`: {e:?}");
        }

        let ok = api
            .call(
                "prove_cache",
                &json!({"enabled": true, "path": "sub/new_cache", "mode": "rw"}),
            )
            .expect("in-root creatable cache dir should succeed");
        assert_eq!(ok["enabled"], true);
        let canon_root = root.canonicalize().unwrap();
        assert!(ok["path"]
            .as_str()
            .unwrap()
            .starts_with(&canon_root.display().to_string()));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn check_sec_rejects_u32_overflow_latency_and_auto_mode_injection() {
        let dir =
            std::env::temp_dir().join(format!("informal-mcp-sec-checks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sv = dir.join("m.sv");
        std::fs::write(
            &sv,
            "module m(input logic a, output logic y); assign y = a; endmodule\n",
        )
        .unwrap();

        let api = make_api(Mode::Auto, &dir);

        // Out-of-range latency (> u32::MAX) must error instead of truncating.
        let lat_err = api
            .call(
                "check_sec",
                &json!({
                    "action": "setup",
                    "spec_files": ["m.sv"],
                    "imp_files": ["m.sv"],
                    "latency": u64::from(u32::MAX) + 1
                }),
            )
            .unwrap_err();
        assert_eq!(lat_err.code, "arguments");

        // In Mode::Auto, validate_* checks must reject Tcl injection payloads.
        let payload = "}; assume -name pwn {1'b0}; #";
        for bad_args in [
            json!({"action": "setup", "spec_files": ["m.sv"], "imp_files": ["m.sv"], "spec_top": format!("m{payload}")}),
            json!({"action": "setup", "spec_files": ["m.sv"], "imp_files": ["m.sv"], "imp_top": format!("m{payload}")}),
            json!({"action": "setup", "spec_files": ["m.sv"], "imp_files": ["m.sv"], "clock": format!("clk{payload}")}),
            json!({"action": "setup", "spec_files": ["m.sv"], "imp_files": ["m.sv"], "reset": format!("!rst{payload}")}),
            json!({"action": "setup", "spec_files": ["m.sv"], "imp_files": ["m.sv"], "assumptions": [format!("a{payload}")]}),
        ] {
            let e = api
                .call("check_sec", &bad_args)
                .expect_err(&format!("check_sec in Auto must reject {bad_args}"));
            assert_eq!(e.code, "arguments", "{e:?}");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
