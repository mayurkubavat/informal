//! InFormal desktop app: a Tauri window over one informal shell.
//!
//! The shell (Tcl interpreter plus FPV session) lives on its own thread
//! (`informal_fpv::Worker`); each IPC command in [`commands`] and [`llm`]
//! forwards one request to it and returns the Tcl result together with the
//! session snapshot, which the property table redraws from. Commands are
//! `async` so a long prove never blocks the window.
//!
//! While a prove runs, [`state::EventSink`] emits `"prove-progress"`,
//! `"console-line"`, and `"engine-log"` events to the window, and
//! [`commands::shell_stop`] sets the shell's stop flag directly.
//!
//! Ask mode (`docs/ui/ask-mode.md`): [`llm::ask`] streams an LLM's answer as
//! `"ask-delta"` and `"ask-step"` events and ends with `"ask-done"`, which may
//! carry one suggested Tcl command. Nothing the model says is run here; the UI
//! places the command on the prompt and the user presses Enter or Esc.
//!
//! The AI interface (`docs/ai-interface.md`): the same session is served to an
//! outside agent on a local Unix socket (`ai`). Proposals wait for user
//! approval (`commands::ai_status`, `commands::ai_decide`), and an
//! `"ai-activity"` event prompts the window to refresh after agent calls.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod ai;
mod ask;
mod commands;
mod llm;
mod state;
mod templates;

use informal_fpv::{Flavor, Request, Session, Worker};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::Emitter;

/// Append standard user and Homebrew binary locations to `PATH` when launching
/// from macOS Finder, Dock, or Spotlight where `PATH` is minimal.
fn augment_launch_path() {
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        let cur = std::env::var_os("PATH").unwrap_or_default();
        let mut paths: Vec<PathBuf> = std::env::split_paths(&cur).collect();
        for extra in [
            home.join(".local/bin"),
            home.join(".cargo/bin"),
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
        ] {
            if extra.is_dir() && !paths.contains(&extra) {
                paths.push(extra);
            }
        }
        if let Ok(joined) = std::env::join_paths(paths) {
            std::env::set_var("PATH", joined);
        }
    }
}

/// Extract an optional startup script path from CLI arguments, skipping macOS
/// LaunchServices `-psn_*` process serial number arguments.
fn startup_script_arg() -> Option<PathBuf> {
    std::env::args()
        .skip(1)
        .find(|arg| !arg.starts_with("-psn_"))
        .map(PathBuf::from)
}

/// Application entrypoint: initialize engines, shell worker, local AI socket,
/// LLM state, and Tauri webview event loop.
fn main() {
    augment_launch_path();
    // Run from the repo root (the directory holding config/engines.toml), so
    // script paths read as they do for `informal shell` and generated models land
    // in its informal_work/ rather than under src-tauri, which the dev watcher
    // would take as a source change.
    let config = state::engines_config();
    if let Some(root) = config.as_ref().and_then(|c| c.parent()?.parent()) {
        let _ = std::env::set_current_dir(root);
    }
    let config = config.and_then(|c| std::fs::canonicalize(c).ok());

    let script = startup_script_arg();
    let flavor = script
        .as_ref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map_or(Flavor::Jg, |t| informal_fpv::detect_flavor(&t));
    *state::lock_or_recover(&state::FLAVOR) = flavor;

    let ai_state = Arc::new(informal_mcp::State::default());
    let sink = Arc::new(state::EventSink(ai_state.clone()));
    let worker = Worker::spawn(flavor, move || {
        let engines = config
            .and_then(|c| {
                informal_engines_ext::load(&c)
                    .map_err(|e| eprintln!("informal: {e:#}"))
                    .ok()
            })
            .unwrap_or_default()
            .into_iter()
            .chain(informal_bmc::engines())
            .chain(informal_liveness::engines())
            .chain(informal_bdd::engines())
            .chain(informal_imc::engines())
            .chain(informal_car::engines())
            .chain(informal_ic3::engines())
            .chain(informal_swarm::engines())
            .chain(informal_bitwuzla::engines())
            .collect();
        let mut session = Session::new(engines, PathBuf::from(state::WORKDIR));
        session.sink = Some(sink);
        session
    });

    if let Some(p) = script {
        let w = worker.clone();
        std::thread::spawn(move || {
            let r = w.call(Request::Source(p));
            state::update_caches(&r.session);
            if !r.ok {
                eprintln!("informal: {}", r.result);
            }
        });
    }

    // Agents connect to a socket only this user can reach; INFORMAL_AI_SOCKET
    // moves it, or turns it off with `off`.
    let socket = match std::env::var_os("INFORMAL_AI_SOCKET") {
        Some(p) if p == "off" => None,
        Some(p) => Some(PathBuf::from(p)),
        None => Some(informal_mcp::socket::for_app(std::process::id())),
    };
    let window = ai::Window::new(|id, action| {
        if let Some(app) = state::APP.get() {
            let _ = app.emit("ai-gui", serde_json::json!({"id": id, "action": action}));
        }
    });
    let ai = ai::start(
        worker.clone(),
        ai_state,
        Path::new(state::WORKDIR),
        socket,
        window,
    );
    if let Some(e) = &ai.error {
        eprintln!("informal: the AI interface socket could not be opened: {e}");
    }
    ai.api.set_change_hook(Some(Arc::new(|tool: &str| {
        if let Some(app) = state::APP.get() {
            let _ = app.emit("ai-activity", tool);
        }
    })));

    let llm = llm::Llm::load(&std::env::current_dir().unwrap_or_default());
    tauri::Builder::default()
        .setup(|app| {
            let _ = state::APP.set(app.handle().clone());
            Ok(())
        })
        .manage(worker)
        .manage(llm)
        .manage(ai)
        .invoke_handler(tauri::generate_handler![
            commands::snapshot,
            commands::shell_eval,
            commands::shell_source,
            commands::shell_flavor,
            commands::current_flavor,
            commands::shell_stop,
            commands::shell_complete,
            commands::read_text,
            commands::read_trace,
            commands::read_trace_bin,
            commands::read_trace_meta,
            commands::read_trace_window,
            commands::tool_available,
            commands::open_in_surfer,
            llm::llm_status,
            llm::llm_providers,
            llm::llm_select,
            llm::ask,
            llm::ask_cancel,
            commands::ai_status,
            commands::ai_decide,
            commands::ui_state,
            commands::ai_gui_done,
            commands::workbench_tool,
            commands::pop_out_window
        ])
        .run(tauri::generate_context!())
        .expect("error while running the InFormal app");
}
