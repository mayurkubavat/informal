//! The Model Context Protocol side: JSON-RPC 2.0 messages, one per line,
//! answered from the tools in [`crate::api`]. The transport is any reader
//! and writer; `informal mcp` uses standard input and output.

use crate::api::{Api, Mode, Reply};
use crate::tools;
use informal_fpv::{ProgressKind, ProveProgress};
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

/// Protocol revisions this server speaks, newest first.
const PROTOCOLS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
const APP_MIME: &str = "text/html;profile=mcp-app";
const WORKBENCH_HTML: &str = include_str!("../assets/workbench.html");

fn read_workbench_html() -> String {
    if let Ok(p) = std::env::var("INFORMAL_MCP_UI_HTML") {
        if let Ok(s) = std::fs::read_to_string(p) {
            return s;
        }
    }
    WORKBENCH_HTML.to_string()
}

const INSTRUCTIONS: &str = "InFormal is an IEEE 1800 SystemVerilog formal property verification tool. \
Workflow: open a design with `session_open` (run `formal_lint` early for SVA-FPV-001..005 hygiene), \
run `prove` to settle properties, call `cex_diagnose` first on any `cex` (single-call causal slice + \
active trace + signal roles + RTL drivers), and call `convergence_diagnose` first on any `undetermined` \
property. Decision D17: only a `prove` verdict establishes truth; NEVER mask an RTL bug or constrain \
DUT outputs/internal state inside an `assume`. Always call `proposal_validate` (zero-side-effect scratch \
task checking environment consistency, 2QBF dead-end freedom, cover non-regression, vacuity, and target \
impact) BEFORE `proposal_add`. When an `fvp.spec.json` (`informal.spec/1`) verification plan exists, \
call `spec_audit` to check requirement-to-SVA completeness, input-only assumption boundaries, and signoff \
gates. On a desktop window, prefer `gui_present_cex` for an atomic visual walkthrough. Use MCP \
`prompts/list` for hydrated playbooks (`triage_cex`, `close_undetermined`, `spec_to_sva`, `audit_signoff`, `audit_low_power`).";

type Out = Arc<dyn Fn(&Value) + Send + Sync>;

/// RAII cleanup guard ensuring progress hooks and in-flight tracking are
/// cleared BEFORE the [`crate::api::Long`] reservation drops, even on unwind.
struct LongCleanup {
    api: Arc<Api>,
    running: Arc<Mutex<Option<Value>>>,
}

impl Drop for LongCleanup {
    fn drop(&mut self) {
        self.api.set_progress_hook(None);
        *self.running.lock().unwrap() = None;
    }
}

/// One client's connection to the session.
pub struct Server {
    api: Arc<Api>,
    out: Out,
    /// The request id of the long tool call in flight, for cancellation.
    long: Arc<Mutex<Option<Value>>>,
    /// Join handle for the currently running (or most recently finished) long
    /// worker thread, joined before spawning the next worker and on EOF.
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl Server {
    /// `out` is called with every message for the client: replies, which
    /// for a long tool call come later and from another thread, and
    /// progress notifications.
    pub fn new(api: Arc<Api>, out: impl Fn(&Value) + Send + Sync + 'static) -> Server {
        Server {
            api,
            out: Arc::new(out),
            long: Arc::default(),
            worker: Mutex::default(),
        }
    }

    /// Wait for any spawned long-call worker thread to finish.
    pub fn join_worker(&self) {
        if let Some(handle) = self.worker.lock().unwrap().take() {
            let _ = handle.join();
        }
    }

    /// Take one message from the client.
    pub fn handle(&self, line: &str) {
        let msg: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(e) => return (self.out)(&error(Value::Null, -32700, &format!("not JSON: {e}"))),
        };
        let id = msg.get("id").cloned();
        let Some(method) = msg.get("method").and_then(Value::as_str) else {
            // A reply to a request of ours (we make none), or not a message.
            if msg.get("result").is_none() && msg.get("error").is_none() {
                (self.out)(&error(id.unwrap_or(Value::Null), -32600, "not a request"));
            }
            return;
        };
        let params = msg.get("params").cloned().unwrap_or(json!({}));
        let Some(id) = id else {
            // A notification: nothing is answered.
            if method == "notifications/cancelled" {
                let running = self.long.lock().unwrap().clone();
                if running.is_some() && running.as_ref() == params.get("requestId") {
                    self.api.stop();
                }
            }
            return;
        };
        match method {
            "initialize" => {
                let asked = params.get("protocolVersion").and_then(Value::as_str);
                let version = PROTOCOLS
                    .iter()
                    .find(|p| Some(**p) == asked)
                    .unwrap_or(&PROTOCOLS[0]);
                (self.out)(&result(
                    id,
                    json!({
                        "protocolVersion": version,
                        "capabilities": {
                            "tools": {"listChanged": false},
                            "resources": {"listChanged": false},
                            "prompts": {"listChanged": false},
                        },
                        "serverInfo": {
                            "name": "informal",
                            "title": "InFormal formal verification",
                            "version": env!("CARGO_PKG_VERSION"),
                        },
                        "instructions": format!(
                            "{INSTRUCTIONS} This server runs in {} mode.",
                            self.api.mode().label()
                        ),
                    }),
                ));
            }
            "ping" => (self.out)(&result(id, json!({}))),
            "tools/list" => {
                let list: Vec<Value> = tools::for_mode(self.api.mode(), self.api.has_gui())
                    .iter()
                    .map(|t| {
                        let mut item = json!({
                            "name": t.name,
                            "title": t.title,
                            "description": t.description,
                            "inputSchema": t.input,
                            "outputSchema": t.output,
                            "annotations": {"readOnlyHint": !t.changes},
                        });
                        if let Some(meta) = tools::ui_meta(t.name) {
                            item["_meta"] = meta;
                        }
                        item
                    })
                    .collect();
                (self.out)(&result(id, json!({"tools": list})));
            }
            "resources/list" => {
                (self.out)(&result(
                    id,
                    json!({
                        "resources": [
                            {
                                "uri": tools::APP_URI,
                                "name": "InFormal Workbench",
                                "description": "Interactive formal verification waveform, causal schematic, RTL source, and Formal Apps workbench",
                                "mimeType": APP_MIME,
                                "_meta": {
                                    "ui": {"prefersBorder": false}
                                }
                            }
                        ]
                    }),
                ));
            }
            "resources/read" => {
                let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
                if uri != tools::APP_URI {
                    return (self.out)(&error(id, -32602, &format!("unknown resource: {uri}")));
                }
                (self.out)(&result(
                    id,
                    json!({
                        "contents": [
                            {
                                "uri": tools::APP_URI,
                                "mimeType": APP_MIME,
                                "text": read_workbench_html(),
                                "_meta": {
                                    "ui": {"prefersBorder": false}
                                }
                            }
                        ]
                    }),
                ));
            }
            "prompts/list" => (self.out)(&result(id, crate::prompts::list())),
            "prompts/get" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or(json!({}));
                let ctx = self.api.prompt_context();
                match crate::prompts::get(name, &args, &ctx) {
                    Ok(v) => (self.out)(&result(id, v)),
                    Err(msg) => (self.out)(&error(id, -32602, &msg)),
                }
            }
            "tools/call" => self.call(id, &params),
            _ => (self.out)(&error(id, -32601, &format!("no method {method}"))),
        }
    }

    fn call(&self, id: Value, params: &Value) {
        let name = params.get("name").and_then(Value::as_str).unwrap_or("");
        let args = params.get("arguments").cloned().unwrap_or(json!({}));
        let available = tools::for_mode(self.api.mode(), self.api.has_gui());
        let allowed = available.iter().any(|t| t.name == name)
            || (self.api.mode() == Mode::ReadOnly && tools::allows_readonly_call(name, &args));
        if !allowed {
            let cands = crate::diagnose::closest_matches(name, available.iter().map(|t| t.name), 3);
            let msg = if cands.is_empty() {
                format!("unknown tool: {name}")
            } else {
                format!("unknown tool: {name} (did you mean: {}?)", cands.join(", "))
            };
            return (self.out)(&error(id, -32602, &msg));
        }
        if !Api::is_long(name, &args) {
            return (self.out)(&result(id, tool_result(self.api.call(name, &args))));
        }
        // A long call answers from a thread of its own, so that a stop or
        // a status request can be read meanwhile.
        let long = match self.api.begin_long() {
            Ok(l) => l,
            Err(e) => return (self.out)(&result(id, tool_result(Err(e)))),
        };
        // Any prior worker already released `long` before `begin_long` succeeded;
        // join its finished handle before spawning the replacement thread.
        self.join_worker();
        *self.long.lock().unwrap() = Some(id.clone());
        let token = params.pointer("/_meta/progressToken").cloned();
        let (api, out, running, name) = (
            self.api.clone(),
            self.out.clone(),
            self.long.clone(),
            name.to_string(),
        );
        let handle = std::thread::spawn(move || {
            // `long` is declared before `cleanup` so `cleanup` drops first
            // (clearing progress_hook and `running`) while `busy` is still true.
            let long = long;
            let cleanup = LongCleanup {
                api: api.clone(),
                running,
            };
            if let Some(token) = token {
                let (out, last) = (out.clone(), Mutex::new(None));
                api.set_progress_hook(Some(Arc::new(move |p: &ProveProgress| {
                    // One note per property settled, not per heartbeat.
                    let mut last = last.lock().unwrap();
                    if p.kind == ProgressKind::Update && *last == Some(p.done) {
                        return;
                    }
                    *last = Some(p.done);
                    out(&json!({
                        "jsonrpc": "2.0",
                        "method": "notifications/progress",
                        "params": {
                            "progressToken": token,
                            "progress": p.done,
                            "total": p.total,
                            "message": format!("{} of {} properties settled", p.done, p.total),
                        },
                    }));
                })));
            }
            let reply = api.call_long(&name, &args, &long);
            drop(cleanup);
            drop(long);
            api.notify_long_changed(&name);
            out(&result(id, tool_result(reply)));
        });
        *self.worker.lock().unwrap() = Some(handle);
    }
}

fn result(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// A tool's reply as the protocol carries it: the JSON as structured
/// content, and the same as text for clients that only read text. A tool
/// error is a result too, so that the model sees it.
fn tool_result(reply: Reply) -> Value {
    match reply {
        Ok(v) => json!({
            "content": [{"type": "text", "text": v.to_string()}],
            "structuredContent": v,
            "isError": false,
        }),
        Err(e) => {
            let v = e.to_json();
            json!({"content": [{"type": "text", "text": v.to_string()}], "isError": true})
        }
    }
}

/// Serve `api` to one client until `input` ends. A long call of this
/// client that is still running then is stopped and its worker thread is
/// joined before returning; what another front end on the same session
/// started is left alone.
pub fn serve(
    api: Arc<Api>,
    input: impl BufRead,
    output: impl Write + Send + 'static,
) -> std::io::Result<()> {
    let output = Mutex::new(output);
    let server = Server::new(api.clone(), move |msg| {
        let mut w = output.lock().unwrap();
        let _ = writeln!(w, "{msg}");
        let _ = w.flush();
    });
    for line in input.lines() {
        let line = line?;
        if !line.trim().is_empty() {
            server.handle(&line);
        }
    }
    if server.long.lock().unwrap().is_some() {
        api.stop();
    }
    server.join_worker();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Options;
    use std::io::Cursor;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    #[test]
    fn long_call_clears_tracking_before_releasing_busy_and_serve_joins_on_eof() {
        let dir = std::env::temp_dir().join(format!("informal-mcp-srv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let api = Arc::new(Api::spawn(
            Vec::new(),
            dir.join("work"),
            Options {
                mode: Mode::Auto,
                root: dir.clone(),
                workdir: dir.join("work"),
                max_time: Duration::from_secs(10),
            },
        ));

        // 1. Verify `serve()` waits for a spawned long-call worker thread to
        //    finish and flush its reply before returning on EOF.
        let req = json!({
            "jsonrpc": "2.0",
            "id": 42,
            "method": "tools/call",
            "params": {
                "name": "tcl_eval",
                "arguments": {"command": "get_property_list"},
                "_meta": {"progressToken": "tok-1"}
            }
        });
        let input = Cursor::new(format!("{req}\n"));
        let out_buf: Arc<Mutex<Vec<u8>>> = Arc::default();
        struct SharedBuf(Arc<Mutex<Vec<u8>>>);
        impl Write for SharedBuf {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        serve(api.clone(), input, SharedBuf(out_buf.clone())).unwrap();

        // Because `serve()` joined the worker thread before returning, the
        // reply MUST already be written and `begin_long()` MUST succeed at once.
        let raw = String::from_utf8(out_buf.lock().unwrap().clone()).unwrap();
        let reply: Value = serde_json::from_str(raw.trim()).expect("reply flushed before EOF exit");
        assert_eq!(reply["id"], 42);
        assert_eq!(reply["result"]["isError"], false);

        // 2. Verify `Long` stays held across `call_long` so a concurrent
        //    `begin_long` fails with `busy` until the caller finishes cleanup.
        let long = api.begin_long().expect("idle after serve joined");
        assert_eq!(api.begin_long().err().map(|e| e.code), Some("busy"));
        let res = api.call_long("tcl_eval", &json!({"command": "get_property_list"}), &long);
        assert!(res.is_ok(), "{res:?}");
        // `call_long` borrowed `&long`, so `busy` is STILL held until we drop `long`.
        assert_eq!(api.begin_long().err().map(|e| e.code), Some("busy"));
        let hook_saw_idle = Arc::new(AtomicBool::new(false));
        let flag = hook_saw_idle.clone();
        let api_check = api.clone();
        api.set_change_hook(Some(Arc::new(move |_| {
            flag.store(api_check.begin_long().is_ok(), Ordering::SeqCst);
        })));
        drop(long);
        api.notify_long_changed("tcl_eval");
        assert!(
            hook_saw_idle.load(Ordering::SeqCst),
            "change hook should run after Long is released"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
