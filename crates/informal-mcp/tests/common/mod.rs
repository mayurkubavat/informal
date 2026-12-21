//! Shared harness for `informal-mcp` integration tests: spawning an [`Api`]
//! with in-house engines, schema validation, golden normalization, and a
//! line-based JSON-RPC [`Client`].

#![allow(dead_code)]

use informal_mcp::{tools, Api, Mode, Options, Server};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::time::Duration;

pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

pub fn api(mode: Mode, tag: &str) -> Option<Arc<Api>> {
    let engines = informal_bmc::engines();
    if engines.is_empty() {
        informal_engine::tool_missing("the in-house engines need CaDiCaL");
        return None;
    }
    let work = std::env::temp_dir().join(format!("informal-mcp-{tag}-{}", std::process::id()));
    let opts = Options {
        mode,
        root: root(),
        workdir: work.clone(),
        max_time: Duration::from_secs(60),
    };
    Some(Arc::new(Api::spawn(engines, work, opts)))
}

/// What `schema` (the subset of JSON Schema the tools use) rejects in `v`.
pub fn violations(schema: &Value, v: &Value, at: &str, out: &mut Vec<String>) {
    let is = |t: &str| match t {
        "object" => v.is_object(),
        "array" => v.is_array(),
        "string" => v.is_string(),
        "boolean" => v.is_boolean(),
        "integer" => v.is_u64() || v.is_i64(),
        "number" => v.is_number(),
        "null" => v.is_null(),
        _ => false,
    };
    let types: Vec<&str> = match &schema["type"] {
        Value::String(t) => vec![t],
        Value::Array(a) => a.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    if !types.is_empty() && !types.iter().any(|t| is(t)) {
        return out.push(format!("{at}: {v} is not {types:?}"));
    }
    if let Some(c) = schema.get("const") {
        if c != v {
            out.push(format!("{at}: {v} is not {c}"));
        }
    }
    if let Some(e) = schema.get("enum").and_then(Value::as_array) {
        if !e.contains(v) {
            out.push(format!("{at}: {v} is not one of {e:?}"));
        }
    }
    if let (Some(o), Some(props)) = (v.as_object(), schema.get("properties")) {
        for r in schema["required"].as_array().into_iter().flatten() {
            if !o.contains_key(r.as_str().unwrap()) {
                out.push(format!("{at}: {r} is missing"));
            }
        }
        for (k, child) in o {
            match props.get(k) {
                Some(s) => violations(s, child, &format!("{at}.{k}"), out),
                // A reply says nothing its schema does not describe.
                None => out.push(format!("{at}: {k} is not in the schema")),
            }
        }
    }
    if let (Some(a), Some(items)) = (v.as_array(), schema.get("items")) {
        for (i, child) in a.iter().enumerate() {
            violations(items, child, &format!("{at}[{i}]"), out);
        }
    }
}

/// Call a tool, and hold its reply to the tool's output schema.
pub fn call(api: &Arc<Api>, tool: &str, args: Value) -> Value {
    let reply = api
        .call(tool, &args)
        .unwrap_or_else(|e| panic!("{tool} {args}: {e:?}"));
    let all: Vec<tools::Tool> = tools::all().into_iter().chain(tools::gui()).collect();
    let t = all.iter().find(|t| t.name == tool).unwrap();
    let mut bad = Vec::new();
    violations(&t.output, &reply, tool, &mut bad);
    assert!(
        bad.is_empty(),
        "{tool} breaks its schema: {bad:#?}\n{reply:#}"
    );
    reply
}

/// A reply without what differs from run to run or machine to machine:
/// which engine won and how fast, the depth it happened to find, the
/// engines of this build, and where the repository is.
pub fn stable(v: &Value) -> Value {
    match v {
        Value::Object(o) => o
            .iter()
            .map(|(k, v)| {
                let v = match k.as_str() {
                    "engine" => json!("<engine>"),
                    "time_ms" | "depth" => json!(0),
                    "engines" => json!("<engines>"),
                    // Measured times and engine-dependent sizes; their
                    // content is tested in informal-fpv's tests/stats.rs.
                    "stats" => json!("<stats>"),
                    _ => stable(v),
                };
                (k.clone(), v)
            })
            .collect::<serde_json::Map<_, _>>()
            .into(),
        Value::Array(a) => a.iter().map(stable).collect(),
        Value::String(s) => json!(s.replace(&root().display().to_string(), "<root>")),
        _ => v.clone(),
    }
}

/// Compare with `tests/golden/<name>.json`. `INFORMAL_BLESS=1` rewrites the
/// file instead (the gate clears that variable).
pub fn golden(name: &str, v: &Value) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/golden/{name}.json"));
    let got = format!("{:#}\n", stable(v));
    if std::env::var_os("INFORMAL_BLESS").is_some() {
        std::fs::write(&path, &got).unwrap();
        return;
    }
    let want = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        got == want,
        "{name} differs from {} (INFORMAL_BLESS=1 rewrites it):\n{got}",
        path.display()
    );
}

/// A client on the protocol itself: JSON-RPC lines in, lines out.
pub struct Client {
    pub server: Server,
    pub rx: mpsc::Receiver<Value>,
    next: u64,
}

impl Client {
    pub fn new(api: Arc<Api>) -> Client {
        let (tx, rx) = mpsc::channel();
        let tx = std::sync::Mutex::new(tx);
        let server = Server::new(api, move |m| {
            let _ = tx.lock().unwrap().send(m.clone());
        });
        Client {
            server,
            rx,
            next: 0,
        }
    }

    pub fn request(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let msg = json!({"jsonrpc": "2.0", "id": self.next, "method": method, "params": params});
        self.server.handle(&msg.to_string());
        loop {
            let m = self
                .rx
                .recv_timeout(Duration::from_secs(120))
                .expect("a reply");
            if m["id"] == self.next {
                assert!(m.get("error").is_none(), "{method}: {m}");
                return m["result"].clone();
            }
        }
    }

    /// The structured content of a tool call that did not fail.
    pub fn tool(&mut self, name: &str, args: Value) -> Value {
        let r = self.request("tools/call", json!({"name": name, "arguments": args}));
        assert_eq!(r["isError"], false, "{name}: {r}");
        // The text block carries the same JSON for clients that read text.
        let text: Value = serde_json::from_str(r["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(text, r["structuredContent"]);
        r["structuredContent"].clone()
    }
}
