//! The tools behind the AI interface: each takes JSON arguments and gives
//! one versioned JSON reply about the FPV session, or changes it in the
//! way its mode allows (decision D17).

mod apps;
mod diagnose;
mod diagnose_apps;
mod live_read;
mod lp;
mod prove;
mod session;
mod spec_lint;
mod types;

pub use types::{
    default_root, ApiError, Foreign, Gui, Long, Mode, Options, Proposal, Reply, State,
};

use crate::{diagnose as rtl_diag, spec};
use informal_engine::Engine;
use informal_fpv::{Flavor, Session, Shell, Status, Worker};
use serde_json::{json, Value};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use types::{
    busy, counts, err, find, no_trace_err, opt_bool, opt_f64, opt_str, opt_u64, origin_of,
    prop_view, req_str, strings, wrong, ChangeHook, ProgressHook,
};

/// Thread-safe handle dispatching MCP tool calls to a live InFormal [`Session`]
/// worker while enforcing [`Mode`], workspace root bounds, and long-call locking.
pub struct Api {
    worker: Worker,
    pub(super) state: Arc<State>,
    pub(super) opts: Options,
    pub(super) gui: OnceLock<Arc<dyn Gui>>,
}

impl Api {
    /// A session of its own on a shell thread.
    pub fn spawn(engines: Vec<Arc<dyn Engine>>, session_workdir: PathBuf, opts: Options) -> Api {
        let state = Arc::new(State::default());
        let sink = state.clone();
        let worker = Worker::spawn(Flavor::Jg, move || {
            let mut s = Session::new(engines, session_workdir);
            s.sink = Some(sink);
            s
        });
        Api::attach(worker, state, opts)
    }

    /// Serve a session another front end owns. Its sink must forward
    /// progress and lines to `state`.
    pub fn attach(worker: Worker, state: Arc<State>, mut opts: Options) -> Api {
        opts.root = opts.root.canonicalize().unwrap_or(opts.root);
        Api {
            worker,
            state,
            opts,
            gui: OnceLock::new(),
        }
    }

    /// Attach the window (once): the `gui_` tools are offered from then on.
    pub fn set_gui(&self, gui: Arc<dyn Gui>) {
        let _ = self.gui.set(gui);
    }

    /// True if a desktop GUI window has been attached via [`Api::set_gui`].
    pub fn has_gui(&self) -> bool {
        self.gui.get().is_some()
    }

    /// Active permission [`Mode`] governing mutating tool calls.
    pub fn mode(&self) -> Mode {
        self.opts.mode
    }

    /// What the interface keeps beside the session.
    pub fn state(&self) -> &Arc<State> {
        &self.state
    }

    /// Ask a running prove to stop.
    pub fn stop(&self) {
        self.worker.stop();
    }

    /// Called with every progress event of a prove (`None` to end it).
    pub fn set_progress_hook(&self, hook: Option<ProgressHook>) {
        self.state.inner.lock().unwrap().hook = hook;
    }

    /// Called with the tool's name after every call that may have changed
    /// the session or the proposals, so that another front end on the same
    /// session can redraw.
    pub fn set_change_hook(&self, hook: Option<ChangeHook>) {
        self.state.inner.lock().unwrap().changed = hook;
    }

    pub(super) fn changed(&self, tool: &str) {
        let hook = self.state.inner.lock().unwrap().changed.clone();
        if let Some(h) = hook {
            h(tool);
        }
    }

    /// Notify attached change listeners after a long call completes and its
    /// [`Long`] reservation has been dropped.
    pub(crate) fn notify_long_changed(&self, tool: &str) {
        if !matches!(tool, "proposal_validate" | "spec_audit") {
            self.changed(tool);
        }
    }

    /// True for the tools that hold the shell thread for long: a caller
    /// that must stay responsive runs them on a thread of their own, after
    /// [`Api::begin_long`].
    pub fn is_long(tool: &str, args: &Value) -> bool {
        match tool {
            "session_open" | "tcl_eval" | "proposal_validate" => true,
            "spec_audit" => args
                .get("check_dead_end")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            "prove" => args.get("wait").and_then(Value::as_bool).unwrap_or(true),
            "check_cov" => args.get("action").and_then(Value::as_str) == Some("measure"),
            "check_conn" | "check_xprop" | "check_spv" | "check_sec" | "check_csr"
            | "check_protocol" => args.get("action").and_then(Value::as_str) == Some("prove"),
            "load_upf" => args.get("liberty").is_some_and(|v| !v.is_null()),
            "check_lp" => {
                let formal_flag = ["prove_corruption", "prove_waivers", "sec", "lec"]
                    .iter()
                    .any(|k| args.get(*k).and_then(Value::as_bool).unwrap_or(false));
                let stage_long = matches!(
                    args.get("stage").and_then(Value::as_str),
                    None | Some("all" | "formal" | "netlist" | "pg")
                );
                formal_flag || stage_long
            }
            _ => false,
        }
    }

    /// Lightweight live session snapshot for hydrating MCP `prompts/get`
    /// without blocking when a long prove is running.
    pub fn prompt_context(&self) -> Value {
        let mut ctx = json!({
            "mode": self.opts.mode.label(),
            "has_gui": self.has_gui(),
            "top": "(not elaborated)",
            "clocks": "none",
            "reset": "none",
            "inputs": "(unknown)",
            "outputs": "(unknown)",
            "cex_properties": "none",
            "undetermined_properties": "none",
            "spec_file": Value::Null,
            "lp_domains": "none",
            "lp_files": "none",
            "lp_stages": "none",
            "lp_open_violations": 0,
        });
        if self.state.is_busy() {
            let live = self.live_prompt_context();
            if let (Some(dst), Some(src)) = (ctx.as_object_mut(), live.as_object()) {
                for (k, v) in src {
                    dst.insert(k.clone(), v.clone());
                }
            }
            return ctx;
        }
        let root = self.opts.root.clone();
        if let Ok(live) = self.on_shell(false, move |sh| {
            let s = sh.session.borrow();
            let top = s.design.top.as_deref().unwrap_or("(not elaborated)").to_string();
            let clocks = if s.clocks.is_empty() {
                "none".to_string()
            } else {
                s.clocks
                    .iter()
                    .map(|c| format!("{} ({})", c.signal, c.edge))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let reset = s.reset.clone().unwrap_or_else(|| "none".into());
            let (ins, outs, _) = rtl_diag::top_ports(&s.design.hierarchy);
            let cex: Vec<String> = s
                .props
                .iter()
                .filter(|p| matches!(p.status, Status::Cex { .. }))
                .map(|p| p.name.clone())
                .take(12)
                .collect();
            let undet: Vec<String> = s
                .props
                .iter()
                .filter(|p| matches!(p.status, Status::Undetermined { .. }))
                .map(|p| p.name.clone())
                .take(12)
                .collect();
            let spec_file = spec::discover_spec_file(&s, &root)
                .map(|p| p.display().to_string());
            let lp_domains: Vec<String> = s
                .lp
                .resolved
                .as_ref()
                .map(|r| r.intent.domains.iter().map(|d| d.name.clone()).collect())
                .unwrap_or_default();
            let lp_files: Vec<String> = s
                .lp
                .upf_files
                .iter()
                .map(|u| u.path.display().to_string())
                .collect();
            let lp_open_violations = s
                .lp
                .violations
                .iter()
                .filter(|v| {
                    matches!(
                        v.status,
                        informal_fpv::lp::LpStatus::Open | informal_fpv::lp::LpStatus::FormalCex
                    )
                })
                .count();
            json!({
                "top": top,
                "clocks": clocks,
                "reset": reset,
                "inputs": if ins.is_empty() { "(none)".into() } else { ins.join(", ") },
                "outputs": if outs.is_empty() { "(none)".into() } else { outs.join(", ") },
                "cex_properties": if cex.is_empty() { "none".into() } else { cex.join(", ") },
                "undetermined_properties": if undet.is_empty() { "none".into() } else { undet.join(", ") },
                "spec_file": spec_file,
                "lp_domains": if lp_domains.is_empty() { "none".into() } else { lp_domains.join(", ") },
                "lp_files": if lp_files.is_empty() { "none".into() } else { lp_files.join(", ") },
                "lp_stages": if s.lp.stages_run.is_empty() { "none".into() } else { s.lp.stages_run.join(", ") },
                "lp_open_violations": lp_open_violations,
            })
        }) {
            if let (Some(dst), Some(src)) = (ctx.as_object_mut(), live.as_object()) {
                for (k, v) in src {
                    dst.insert(k.clone(), v.clone());
                }
            }
        }
        ctx
    }

    /// Reserve the shell thread for a long call, or say it is busy.
    pub fn begin_long(&self) -> Result<Long, ApiError> {
        if self.state.foreign.load(Ordering::SeqCst) > 0
            || self.state.busy.swap(true, Ordering::SeqCst)
        {
            return Err(busy());
        }
        Ok(Long(self.state.clone()))
    }

    /// Call a tool and wait for its reply.
    pub fn call(self: &Arc<Self>, tool: &str, args: &Value) -> Reply {
        if Api::is_long(tool, args) {
            let long = self.begin_long()?;
            let reply = self.call_long(tool, args, &long);
            drop(long);
            self.notify_long_changed(tool);
            return reply;
        }
        let reply = match tool {
            "script_check" => self.script_check(args),
            "session_summary" => self.session_summary(),
            "session_log" => self.session_log(args),
            "property_list" => self.property_list(args),
            "property_get" => self.property_get(args),
            "property_cone" => self.property_cone(args),
            "design_hierarchy" => self.design_hierarchy(args),
            "design_info" => self.design_info(),
            "design_source" => self.design_source(args),
            "trace_get" => self.trace_get(args),
            "why_cex" => self.why_cex(args),
            "cex_diagnose" => self.cex_diagnose(args),
            "convergence_diagnose" => self.convergence_diagnose(args),
            "open_workbench" => self.open_workbench(args),
            "schematic_get" => self.schematic_get(args),
            "formal_lint" => self.formal_lint(args),
            "formal_fix_apply" => self.formal_fix_apply(args),
            "signal_nav" => self.signal_nav(args),
            "fv_complexity" => self.fv_complexity(args),
            "spec_audit" => self.spec_audit(args, false),
            "prove_cache" => self.prove_cache(args),
            "check_cov" => self.check_cov(args, false),
            "check_conn" => self.check_conn(args, false),
            "check_xprop" => self.check_xprop(args, false),
            "check_spv" => self.check_spv(args, false),
            "check_sec" => self.check_sec(args, false),
            "check_csr" => self.check_csr(args, false),
            "check_protocol" => self.check_protocol(args, false),
            "load_upf" => self.load_upf(args, false),
            "check_lp" => self.check_lp(args, false),
            "lp_diagnose" => self.lp_diagnose(args),
            "prove" => self.prove_start(args),
            "prove_status" => self.prove_status(),
            "prove_stop" => {
                self.stop();
                Ok(json!({"schema": "informal.stop/1", "requested": true}))
            }
            "proposal_add" => self.proposal_add(args),
            "proposal_list" => self.proposal_list(args),
            "proposal_undo" => self.proposal_undo(args),
            t if t.starts_with("gui_") => self.gui_tool(t, args),
            _ => Err(err("not_found", format!("no tool named {tool}"))),
        };
        let is_readonly_list = crate::tools::allows_readonly_call(tool, args);
        if !is_readonly_list
            && matches!(
                tool,
                "proposal_add"
                    | "proposal_undo"
                    | "formal_fix_apply"
                    | "prove_cache"
                    | "check_cov"
                    | "check_conn"
                    | "check_xprop"
                    | "check_spv"
                    | "check_sec"
                    | "check_csr"
                    | "check_protocol"
                    | "load_upf"
                    | "check_lp"
            )
        {
            self.changed(tool);
        }
        reply
    }

    /// Execute a long tool while holding the [`Long`] reservation from
    /// [`Api::begin_long`]. Callers keep the guard alive until after clearing
    /// progress hooks and tracking state so concurrent `begin_long` calls
    /// cannot race with cleanup.
    pub fn call_long(&self, tool: &str, args: &Value, _long: &Long) -> Reply {
        match tool {
            "session_open" => self.session_open(args),
            "tcl_eval" => self.tcl_eval(args),
            "prove" => self.prove(args),
            "proposal_validate" => self.proposal_validate(args),
            "spec_audit" => self.spec_audit(args, true),
            "check_cov" => self.check_cov(args, true),
            "check_conn" => self.check_conn(args, true),
            "check_xprop" => self.check_xprop(args, true),
            "check_spv" => self.check_spv(args, true),
            "check_sec" => self.check_sec(args, true),
            "check_csr" => self.check_csr(args, true),
            "check_protocol" => self.check_protocol(args, true),
            "load_upf" => self.load_upf(args, true),
            "check_lp" => self.check_lp(args, true),
            _ => Err(err("not_found", format!("no long tool named {tool}"))),
        }
    }

    /// Run `f` on the shell thread. Without `long`, the call is a short
    /// one: it gives up when a long one has the thread.
    pub(super) fn on_shell<R: Send + 'static>(
        &self,
        long: bool,
        f: impl FnOnce(&Shell) -> R + Send + 'static,
    ) -> Result<R, ApiError> {
        if !long && self.state.is_busy() {
            return Err(busy());
        }
        self.worker
            .with(f)
            .ok_or_else(|| err("internal", "the shell thread has stopped"))
    }

    /// A path a client named, made absolute; `Err` when it is not an existing
    /// path below [`Options::root`].
    pub(super) fn below_root(&self, path: &str) -> Result<PathBuf, ApiError> {
        let p = self.opts.root.join(path);
        let p = p
            .canonicalize()
            .map_err(|e| err("path", format!("{path}: {e}")))?;
        if !p.starts_with(&self.opts.root) {
            return Err(err(
                "path",
                format!("{path} is outside {}", self.opts.root.display()),
            )
            .with_hint(format!(
                "Pass a path below `{}` (or start informal mcp with a broader `--root`).",
                self.opts.root.display()
            )));
        }
        Ok(p)
    }

    /// Like [`Api::below_root`], but permits a leaf directory/file that does
    /// not yet exist while canonicalizing the deepest existing ancestor and
    /// rejecting any `..` traversal or symlink (including dangling symlinks)
    /// that resolves outside [`Options::root`].
    pub(super) fn below_root_or_new(&self, raw: &str) -> Result<PathBuf, ApiError> {
        if Path::new(raw)
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(err("path", format!("{raw} must not contain '..'")));
        }
        let joined = self.opts.root.join(raw);
        if let Ok(canon) = joined.canonicalize() {
            if !canon.starts_with(&self.opts.root) {
                return Err(err(
                    "path",
                    format!("{raw} is outside {}", self.opts.root.display()),
                ));
            }
            return Ok(canon);
        }
        let mut tail: Vec<std::ffi::OsString> = Vec::new();
        let mut cur = joined.as_path();
        loop {
            if let Ok(meta) = std::fs::symlink_metadata(cur) {
                if meta.file_type().is_symlink() {
                    // Existing symlink whose canonicalization failed (e.g. dangling
                    // target): refuse rather than risking an escape outside root.
                    let canon = cur.canonicalize().map_err(|_| {
                        err(
                            "path",
                            format!("{raw} traverses a dangling or unreadable symlink"),
                        )
                    })?;
                    if !canon.starts_with(&self.opts.root) {
                        return Err(err(
                            "path",
                            format!("{raw} is outside {}", self.opts.root.display()),
                        ));
                    }
                    let mut out = canon;
                    for seg in tail.into_iter().rev() {
                        out.push(seg);
                    }
                    return Ok(out);
                }
                let canon = cur
                    .canonicalize()
                    .map_err(|e| err("path", format!("{raw}: {e}")))?;
                if !canon.starts_with(&self.opts.root) {
                    return Err(err(
                        "path",
                        format!("{raw} is outside {}", self.opts.root.display()),
                    ));
                }
                let mut out = canon;
                for seg in tail.into_iter().rev() {
                    out.push(seg);
                }
                return Ok(out);
            }
            let Some(name) = cur.file_name() else {
                return Err(err(
                    "path",
                    format!("{raw} is outside {}", self.opts.root.display()),
                ));
            };
            tail.push(name.to_os_string());
            let Some(parent) = cur.parent() else {
                return Err(err(
                    "path",
                    format!("{raw} is outside {}", self.opts.root.display()),
                ));
            };
            cur = parent;
        }
    }

    /// `Err` in read-only mode.
    pub(super) fn changing(&self) -> Result<(), ApiError> {
        match self.opts.mode {
            Mode::ReadOnly => Err(err(
                "mode",
                "the interface is read-only: nothing can be added or changed",
            )
            .with_tool("proposal_validate")
            .with_hint(
                "Read-only servers still support cex_diagnose, convergence_diagnose, and zero-side-effect proposal_validate.",
            )),
            _ => Ok(()),
        }
    }
}
