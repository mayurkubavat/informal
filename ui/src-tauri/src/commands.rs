//! Tauri IPC command handlers for shell control, traces, source files, AI
//! proposals, structured workbench tools, and secondary pop-out windows.

use crate::ai;
use crate::state::{
    active_workdir, call, find_on_path, lock_or_recover, spawn_detached, tcl_quote, text_in,
    trace_in, vcd_in, DESIGN_FILES, FLAVOR, PROP_NAMES,
};
use crate::templates;
use informal_fpv::{Flavor, Reply, Request, Worker};
use std::path::Path;
use tauri::{AppHandle, Manager, State};

/// Return the current session snapshot, serving a live snapshot without
/// queueing while a prove is running.
#[tauri::command]
pub(crate) async fn snapshot(w: State<'_, Worker>) -> Result<Reply, String> {
    if w.is_running() {
        let snap = w.snapshot_live();
        crate::state::update_caches(&snap.session_json);
        return Ok(Reply {
            ok: true,
            result: String::new(),
            session: snap.session_json.clone(),
        });
    }
    Ok(call(&w, Request::Snapshot).await)
}

/// Evaluate a Tcl snippet on the shell worker thread and return its reply.
#[tauri::command]
pub(crate) async fn shell_eval(w: State<'_, Worker>, script: String) -> Result<Reply, String> {
    Ok(call(&w, Request::Eval(script)).await)
}

/// Source a Tcl script, analyze/elaborate a `.sv`/`.svh` file, or materialize a
/// `template:<name>` starter into the active working directory.
#[tauri::command]
pub(crate) async fn shell_source(w: State<'_, Worker>, path: String) -> Result<Reply, String> {
    if let Some(tpl) = path.strip_prefix("template:") {
        let script = templates::prepare_template_script(&active_workdir(), tpl)?;
        return Ok(call(&w, Request::Eval(script)).await);
    }
    if path.ends_with(".sv") || path.ends_with(".svh") {
        let script = format!("clear -all; analyze -sv12 {}; elaborate", tcl_quote(&path));
        return Ok(call(&w, Request::Eval(script)).await);
    }
    Ok(call(&w, Request::Source(path.into())).await)
}

/// Switch the shell's Tcl compatibility flavor (`jg` or `vcf`).
#[tauri::command]
pub(crate) async fn shell_flavor(w: State<'_, Worker>, flavor: String) -> Result<Reply, String> {
    let f = Flavor::parse(&flavor).ok_or_else(|| format!("unknown flavor {flavor}"))?;
    *lock_or_recover(&FLAVOR) = f;
    Ok(call(&w, Request::Flavor(f)).await)
}

/// Return the shell's active Tcl flavor (`"jg"` or `"vcf"`).
#[tauri::command]
pub(crate) fn current_flavor() -> &'static str {
    match *lock_or_recover(&FLAVOR) {
        Flavor::Jg => "jg",
        Flavor::Vcf => "vcf",
    }
}

/// Console Tab completion over the active flavor's commands and cached property
/// names; answers immediately even while a prove is running.
#[tauri::command]
pub(crate) fn shell_complete(prefix: String) -> Vec<String> {
    let flavor = *lock_or_recover(&FLAVOR);
    let props = lock_or_recover(&PROP_NAMES).clone();
    informal_fpv::compat::complete(flavor, &props, &prefix)
}

/// Request interruption of a running prove by setting the shared stop flag.
#[tauri::command]
pub(crate) async fn shell_stop(w: State<'_, Worker>) -> Result<Reply, String> {
    w.stop();
    Ok(Reply {
        ok: true,
        result: String::new(),
        session: serde_json::Value::Null,
    })
}

/// Read a trace `.vcd` file inside the active work directory as text.
#[tauri::command]
pub(crate) fn read_trace(path: String) -> Result<String, String> {
    trace_in(&active_workdir(), Path::new(&path))
}

/// Stream a binary `IFTR` v1 waveform payload over raw Tauri IPC, preferring
/// the `.fst` sibling when present.
#[tauri::command]
pub(crate) fn read_trace_bin(path: String) -> Result<tauri::ipc::Response, String> {
    let p = vcd_in(&active_workdir(), Path::new(&path))?;
    let bytes = informal_mcp::vcd::encode_iftr_from_path(&p)?;
    Ok(tauri::ipc::Response::new(bytes))
}

/// Read lightweight trace metadata (frame count, signals, format) without
/// loading full value-change blocks.
#[tauri::command]
pub(crate) fn read_trace_meta(path: String) -> Result<informal_mcp::vcd::TraceMeta, String> {
    let p = vcd_in(&active_workdir(), Path::new(&path))?;
    informal_mcp::vcd::read_meta(&p)
}

/// Stream only `[first_frame..=last_frame]` (and optional signal paths) as
/// binary `IFTR` v1 bytes using random-access FST block reads.
#[tauri::command]
pub(crate) fn read_trace_window(
    path: String,
    first_frame: usize,
    last_frame: usize,
    signals: Option<Vec<String>>,
) -> Result<tauri::ipc::Response, String> {
    let p = vcd_in(&active_workdir(), Path::new(&path))?;
    let bytes = informal_mcp::vcd::encode_window_iftr_from_path(
        &p,
        first_frame,
        last_frame,
        signals.as_deref(),
    )?;
    Ok(tauri::ipc::Response::new(bytes))
}

/// Check whether a plain external executable name (such as `surfer`) is on `PATH`.
#[tauri::command]
pub(crate) fn tool_available(name: String) -> bool {
    find_on_path(&name, std::env::var_os("PATH").as_deref()).is_some()
}

/// Open a trace file inside the active work directory in the external Surfer
/// waveform viewer (`<https://surfer-project.org>`), detached from this app.
#[tauri::command]
pub(crate) fn open_in_surfer(path: String) -> Result<(), String> {
    let vcd = vcd_in(&active_workdir(), Path::new(&path))?;
    let target = informal_mcp::vcd::fst_for(&vcd).unwrap_or(vcd);
    let surfer = find_on_path("surfer", std::env::var_os("PATH").as_deref())
        .ok_or("surfer is not on PATH (install it from surfer-project.org)")?;
    spawn_detached(&surfer, &target)
}

/// Read design source or script text for the source view, restricted to the
/// working directory and the session's known design file list.
#[tauri::command]
pub(crate) fn read_text(path: String) -> Result<String, String> {
    let files = lock_or_recover(&DESIGN_FILES).clone();
    let root = std::env::current_dir().map_err(|e| e.to_string())?;
    text_in(&root, &files, Path::new(&path))
}

/// Report the AI socket mode, socket path, and pending/decided proposals.
#[tauri::command]
pub(crate) fn ai_status(ai: State<'_, ai::Ai>) -> ai::AiStatus {
    ai.status()
}

/// Record the user's accept/reject decision for a pending AI proposal.
#[tauri::command]
pub(crate) async fn ai_decide(
    ai: State<'_, ai::Ai>,
    id: u32,
    accept: bool,
) -> Result<serde_json::Value, String> {
    let api = ai.api.clone();
    tauri::async_runtime::spawn_blocking(move || api.decide(id, accept))
        .await
        .map_err(|e| e.to_string())?
        .map(|r| r["proposal"].clone())
        .map_err(|e| e.message)
}

/// Update the cached UI state reported by the frontend for `gui_state` queries.
#[tauri::command]
pub(crate) fn ui_state(ai: State<'_, ai::Ai>, state: serde_json::Value) {
    ai.window.set_state(state);
}

/// Complete a pending `"ai-gui"` action from the frontend with either the new
/// window state or an error message.
#[tauri::command]
pub(crate) fn ai_gui_done(
    ai: State<'_, ai::Ai>,
    id: u64,
    state: Option<serde_json::Value>,
    error: Option<String>,
) {
    let result = match (state, error) {
        (_, Some(e)) => Err(e),
        (Some(s), None) => Ok(s),
        (None, None) => Err("the window gave no state".into()),
    };
    ai.window.done(id, result);
}

/// Run an allowlisted structured MCP tool used directly by rich workbench views
/// (linting, quick-fixes, signal navigation, schematics, complexity, diagnosis).
#[tauri::command]
pub(crate) async fn workbench_tool(
    ai: State<'_, ai::Ai>,
    tool: String,
    args: serde_json::Value,
) -> Result<serde_json::Value, String> {
    const ALLOWED: &[&str] = &[
        "schematic_get",
        "formal_lint",
        "formal_fix_apply",
        "signal_nav",
        "fv_complexity",
        "spec_audit",
        "why_cex",
        "cex_diagnose",
        "convergence_diagnose",
        "proposal_validate",
        "open_workbench",
    ];
    if !ALLOWED.contains(&tool.as_str()) {
        return Err(format!("disallowed workbench tool: {tool}"));
    }
    let api = ai.api.clone();
    tauri::async_runtime::spawn_blocking(move || api.call(&tool, &args))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.message)
}

/// Open or focus a secondary monitor pop-out window (`"trace"` or `"schematic"`).
#[tauri::command]
pub(crate) fn pop_out_window(app: AppHandle, kind: String, title: String) -> Result<(), String> {
    if !matches!(kind.as_str(), "trace" | "schematic") {
        return Err(format!("unsupported pop-out kind: {kind}"));
    }
    let label = format!("informal-popout-{kind}");
    if let Some(existing) = app.get_webview_window(&label) {
        let _ = existing.set_title(&title);
        let _ = existing.set_focus();
        return Ok(());
    }
    tauri::WebviewWindowBuilder::new(
        &app,
        label,
        tauri::WebviewUrl::App(format!("index.html?popout={kind}").into()),
    )
    .title(title)
    .inner_size(1120.0, 680.0)
    .min_inner_size(640.0, 400.0)
    .build()
    .map(|_| ())
    .map_err(|e| e.to_string())
}
