//! Public data types, error constructors, shared session state, property view
//! formatters, and JSON argument helpers for [`crate::api`].

use crate::diagnose as rtl_diag;
use informal_fpv::{Kind, Property, ProveProgress, ProveSink, Session, Status};
use serde_json::{json, Map, Value};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What a client of the interface may do to the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Read and prove; nothing is added or changed.
    ReadOnly,
    /// Changes are recorded as proposals and wait for a person.
    Propose,
    /// Changes apply at once, tagged AI-added: for an evaluation sandbox.
    Auto,
}

impl Mode {
    /// Parse a CLI or config mode string (`"read-only"`, `"propose"`, `"auto"`).
    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "read-only" | "readonly" => Some(Mode::ReadOnly),
            "propose" => Some(Mode::Propose),
            "auto" | "automatic" => Some(Mode::Auto),
            _ => None,
        }
    }

    /// Canonical wire label for this [`Mode`].
    pub fn label(self) -> &'static str {
        match self {
            Mode::ReadOnly => "read-only",
            Mode::Propose => "propose",
            Mode::Auto => "auto",
        }
    }
}

/// The window of the front end a person works in, for the tools that
/// show them something or read what they have selected (the `gui_` tools).
/// The desktop app implements it; a server on its own has none.
pub trait Gui: Send + Sync {
    /// What the window shows: the selected property, the open view, the
    /// open trace with its cursor and signals, the source lines in view.
    fn state(&self) -> Result<Value, String>;
    /// Do one thing in the window (`{"action": "open_trace", ...}`) and
    /// return its state afterwards. `Err` says why it could not be done.
    fn act(&self, action: &Value) -> Result<Value, String>;
}

/// Why a tool call gave no reply. `code` is one of `arguments`, `not_found`,
/// `busy`, `mode`, `rejected`, `no_trace`, `path`, `no_gui`, `internal`.
/// Optional Poka-Yoke fields (`hint`, `suggested_tool`, `candidates`) guide
/// agents directly to the right recovery step without trial-and-error loops.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    /// Machine-readable error category (`arguments`, `not_found`, `busy`, `mode`, etc.).
    pub code: &'static str,
    /// Human-readable explanation of why the call failed.
    pub message: String,
    /// Optional recovery guidance telling the caller what to do next.
    pub hint: Option<String>,
    /// Optional MCP tool name suggested to recover from this error.
    pub suggested_tool: Option<&'static str>,
    /// Optional fuzzy-matched valid names (properties, signals, tasks) near the typo.
    pub candidates: Vec<String>,
}

impl ApiError {
    /// Attach recovery guidance to this error.
    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    /// Attach a suggested follow-up tool name to this error.
    pub fn with_tool(mut self, tool: &'static str) -> Self {
        self.suggested_tool = Some(tool);
        self
    }

    /// Attach fuzzy-matched candidate identifiers to this error.
    pub fn with_candidates(mut self, candidates: Vec<String>) -> Self {
        self.candidates = candidates;
        self
    }

    /// Serialize this error into the `informal.error/1` JSON envelope.
    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("schema".into(), json!("informal.error/1"));
        obj.insert("code".into(), json!(self.code));
        obj.insert("message".into(), json!(self.message));
        if let Some(hint) = &self.hint {
            obj.insert("hint".into(), json!(hint));
        }
        if let Some(tool) = self.suggested_tool {
            obj.insert("suggested_tool".into(), json!(tool));
        }
        if !self.candidates.is_empty() {
            obj.insert("candidates".into(), json!(self.candidates));
        }
        Value::Object(obj)
    }
}

pub(super) fn err(code: &'static str, message: impl Into<String>) -> ApiError {
    ApiError {
        code,
        message: message.into(),
        hint: None,
        suggested_tool: None,
        candidates: Vec::new(),
    }
}

/// Structured JSON reply or [`ApiError`] returned by every tool call.
pub type Reply = Result<Value, ApiError>;

/// A change an AI asked for.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Proposal {
    /// Monotonically increasing proposal ID within the current session.
    pub id: u32,
    /// `assume`, `assert`, `cover`, `cut_point` or `command`.
    pub kind: String,
    /// The property's name, when the proposal gave one or once it is applied.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The property expression, the signal to cut, or the Tcl command.
    pub text: String,
    /// Explanation shown to the reviewer justifying the proposed change.
    pub rationale: String,
    /// `pending`, `applied`, `rejected`, `withdrawn`, `undone`, `failed`,
    /// or `gone` (applied, then the session was cleared).
    pub state: String,
    /// Failure message if applying the proposal in the session errored.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

pub(super) type ProgressHook = Arc<dyn Fn(&ProveProgress) + Send + Sync>;
pub(super) type ChangeHook = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Default)]
pub(super) struct Inner {
    pub(super) proposals: Vec<Proposal>,
    pub(super) next_id: u32,
    pub(super) log: VecDeque<String>,
    pub(super) progress: Option<ProveProgress>,
    pub(super) hook: Option<ProgressHook>,
    pub(super) changed: Option<ChangeHook>,
    /// The reply of the last prove started without waiting.
    pub(super) last_prove: Option<Reply>,
}

/// What the interface keeps beside the session: the proposals, the last
/// console lines and the progress of a running prove. It is the session's
/// [`ProveSink`]; a front end with its own sink forwards to it.
#[derive(Default)]
pub struct State {
    pub(super) inner: Mutex<Inner>,
    /// A prove, a script or a Tcl command is running on the shell thread.
    pub(super) busy: AtomicBool,
    /// Commands of the session's other front end (a person at the app)
    /// that are running or waiting on the shell thread.
    pub(super) foreign: AtomicUsize,
}

/// Held by the session's other front end while a command of its own has
/// the shell thread ([`State::foreign`]).
pub struct Foreign(Arc<State>);

impl Drop for Foreign {
    fn drop(&mut self) {
        self.0.foreign.fetch_sub(1, Ordering::SeqCst);
    }
}

impl State {
    /// Say that the other front end is running a command: until the guard
    /// is dropped, tools answer `busy` at once, not after the command.
    pub fn foreign(self: &Arc<Self>) -> Foreign {
        self.foreign.fetch_add(1, Ordering::SeqCst);
        Foreign(self.clone())
    }

    pub(super) fn is_busy(&self) -> bool {
        self.busy.load(Ordering::SeqCst) || self.foreign.load(Ordering::SeqCst) > 0
    }
}

const LOG_LINES: usize = 500;

impl ProveSink for State {
    fn progress(&self, p: &ProveProgress) {
        let hook = {
            let mut i = self.inner.lock().unwrap();
            i.progress = Some(p.clone());
            i.hook.clone()
        };
        if let Some(h) = hook {
            h(p);
        }
    }

    fn line(&self, text: &str, _err: bool) {
        let mut i = self.inner.lock().unwrap();
        if i.log.len() == LOG_LINES {
            i.log.pop_front();
        }
        i.log.push_back(text.to_string());
    }
}

/// RAII reservation held while a long call owns the shell thread.
pub struct Long(pub(super) Arc<State>);

impl Drop for Long {
    fn drop(&mut self) {
        self.0.busy.store(false, Ordering::SeqCst);
    }
}

/// Configuration for spawning or attaching an [`super::Api`] instance.
#[derive(Debug, Clone)]
pub struct Options {
    /// Permission mode governing read-only, proposal, or automatic edits.
    pub mode: Mode,
    /// Scripts and design files are only opened below this directory.
    pub root: PathBuf,
    /// Scratch directory for script checks.
    pub workdir: PathBuf,
    /// The longest time limit a prove call may ask for.
    pub max_time: Duration,
}

pub(super) fn busy() -> ApiError {
    err(
        "busy",
        "a prove, a script or a Tcl command is running: wait for it, ask prove_status, or prove_stop",
    )
    .with_tool("prove_status")
    .with_hint("Poll prove_status until idle, or call prove_stop to cancel the active run.")
}

pub(super) fn no_trace_err(p: &Property) -> ApiError {
    let base = err(
        "no_trace",
        format!(
            "{} has no trace: its status is {} (a trace comes with cex or covered)",
            p.name,
            p.status.word()
        ),
    );
    match &p.status {
        Status::Unprocessed => base
            .with_tool("prove")
            .with_hint("Run prove on this property first; only cex or covered results generate a trace."),
        Status::Undetermined { .. } => base
            .with_tool("convergence_diagnose")
            .with_hint("This property did not converge; call convergence_diagnose to inspect complexity hotspots and abstraction/lemma options."),
        Status::Proven { .. } | Status::BoundedProven { .. } | Status::Unreachable { .. } => base
            .with_tool("property_get")
            .with_hint("This property is proved (no counterexample trace exists); use property_get for proof stats and vacuity."),
        _ => base
            .with_tool("property_get")
            .with_hint("Inspect property_get for status details."),
    }
}

pub(super) fn find(s: &Session, name: &str) -> Result<usize, ApiError> {
    s.props.iter().position(|p| p.name == name).ok_or_else(|| {
        let cands = rtl_diag::closest_matches(
            name,
            s.props.iter().map(|p| p.name.as_str()),
            3,
        );
        err("not_found", format!("no property named {name}"))
            .with_tool("property_list")
            .with_hint(
                "Call property_list to see valid property names (non-embedded tasks use `task::name`).",
            )
            .with_candidates(cands)
    })
}

pub(super) fn origin_of(p: &Property) -> &'static str {
    match (p.ai, p.rtl) {
        (true, _) => "ai",
        (_, true) => "rtl",
        _ => "user",
    }
}

/// One property as every reply gives it. `full` adds each engine's run.
pub(super) fn prop_view(p: &Property, full: bool) -> Value {
    let mut v = Map::new();
    v.insert("name".into(), json!(p.name));
    v.insert("kind".into(), json!(p.kind.label()));
    v.insert("expr".into(), json!(p.expr));
    v.insert("enabled".into(), json!(p.enabled));
    v.insert("origin".into(), json!(origin_of(p)));
    v.insert("status".into(), json!(p.status.word()));
    match &p.status {
        Status::Proven { engine, ms } | Status::Unreachable { engine, ms } => {
            v.insert("engine".into(), json!(engine));
            v.insert("time_ms".into(), json!(*ms as u64));
        }
        Status::BoundedProven { engine, bound, ms } => {
            v.insert("engine".into(), json!(engine));
            v.insert("depth".into(), json!(bound));
            v.insert("time_ms".into(), json!(*ms as u64));
        }
        Status::Cex { engine, depth, ms } | Status::Covered { engine, depth, ms } => {
            v.insert("engine".into(), json!(engine));
            v.insert("time_ms".into(), json!(*ms as u64));
            if let Some(d) = depth {
                v.insert("depth".into(), json!(d));
            }
        }
        Status::Undetermined { reason } => {
            v.insert("detail".into(), json!(reason));
        }
        Status::Error { message } => {
            v.insert("detail".into(), json!(message));
        }
        Status::Unprocessed => {}
    }
    v.insert("has_trace".into(), json!(p.trace.is_some()));
    v.insert("task".into(), json!(p.task));
    if let Some(c) = &p.copy_of {
        v.insert("copy_of".into(), json!(c));
    }
    if let Some(s) = &p.source {
        v.insert("source".into(), json!({"file": s.file, "line": s.line}));
    }
    if let Some(sp) = &p.span {
        v.insert("span".into(), json!(sp));
    }
    if let Some(mc) = &p.macro_call {
        v.insert("macro_call".into(), json!(mc));
    }
    if !p.under_ai.is_empty() {
        v.insert("under_ai".into(), json!(p.under_ai));
    }
    if let Some(st) = &p.stats {
        v.insert("stats".into(), json!(st));
    }
    match (p.vacuity, &p.status) {
        (Some(x), _) => {
            v.insert("vacuity".into(), json!(x.word()));
        }
        (None, Status::Proven { .. }) if p.kind == Kind::Assert => {
            v.insert("vacuity".into(), json!("not checked"));
        }
        _ => {}
    }
    if full {
        v.insert("engines".into(), json!(p.engines));
    }
    Value::Object(v)
}

/// How many properties have each status word.
pub(super) fn counts<'a>(props: impl Iterator<Item = &'a Property>) -> Value {
    let mut m = Map::new();
    for p in props {
        let n = m.entry(p.status.word()).or_insert(json!(0));
        *n = json!(n.as_u64().unwrap_or(0) + 1);
    }
    Value::Object(m)
}

// ------------------------------------------------------------ arguments

pub(super) fn wrong(key: &str, want: &str) -> ApiError {
    err("arguments", format!("`{key}` must be {want}"))
}

pub(super) fn opt_str(args: &Value, key: &str) -> Result<Option<String>, ApiError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(wrong(key, "a string")),
    }
}

pub(super) fn req_str(args: &Value, key: &str) -> Result<String, ApiError> {
    opt_str(args, key)?
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| err("arguments", format!("`{key}` is required")))
}

pub(super) fn opt_u64(args: &Value, key: &str) -> Result<Option<u64>, ApiError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_u64()
            .map(Some)
            .ok_or_else(|| wrong(key, "a whole number, 0 or more")),
    }
}

pub(super) fn opt_f64(args: &Value, key: &str) -> Result<Option<f64>, ApiError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_f64().map(Some).ok_or_else(|| wrong(key, "a number")),
    }
}

pub(super) fn opt_bool(args: &Value, key: &str) -> Result<Option<bool>, ApiError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_bool()
            .map(Some)
            .ok_or_else(|| wrong(key, "true or false")),
    }
}

/// A list of strings; a single string counts as a list of one.
pub(super) fn strings(args: &Value, key: &str) -> Result<Vec<String>, ApiError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::String(s)) => Ok(vec![s.clone()]),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| v.as_str().map(String::from))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| wrong(key, "a list of strings")),
        Some(_) => Err(wrong(key, "a list of strings")),
    }
}

/// The path of a file below `root`, for callers that build [`Options`].
pub fn default_root() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| Path::new(".").to_path_buf())
}
