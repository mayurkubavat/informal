//! Ask mode LLM provider state and streaming Tauri commands.
//!
//! Manages provider configuration from `config/llm.toml`, health checks,
//! active provider switching, and cancellable Ask streams (`ask`, `ask_cancel`).

use crate::state::{lock_or_recover, APP, FLAVOR, LAST_SESSION};
use crate::{ai, ask};
use informal_fpv::Flavor;
use serde::Serialize;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{Emitter, Manager, State};

/// Ask mode providers loaded from `config/llm.toml` and currently active tasks.
///
/// Switching providers with [`llm_select`] lasts for the lifetime of the app
/// process; the configuration file on disk is never modified.
pub(crate) struct Llm {
    /// Parsed provider configuration or the error message explaining why it could not be loaded.
    config: Result<informal_llm::LlmConfig, String>,
    /// Selected provider name and built client instance.
    current: Mutex<Option<(String, Arc<dyn informal_llm::LlmProvider>)>>,
    /// Reason the selected provider failed to construct, if any.
    build_error: Mutex<Option<String>>,
    /// Monotonic generation counter to distinguish superseded asks with the same id.
    next_gen: AtomicU64,
    /// Running ask tasks keyed by UI-chosen id, storing `(generation, handle)`.
    running: Mutex<HashMap<u64, (u64, tauri::async_runtime::JoinHandle<()>)>>,
}

impl Llm {
    /// Load `config/llm.toml` relative to `root` and select the default provider.
    pub(crate) fn load(root: &Path) -> Llm {
        let config = match informal_llm::find_config(root) {
            Some(p) => informal_llm::LlmConfig::load(&p).map_err(|e| format!("{e:#}")),
            None => Err("no config/llm.toml".into()),
        };
        let llm = Llm {
            config,
            current: Mutex::new(None),
            build_error: Mutex::new(None),
            next_gen: AtomicU64::new(1),
            running: Mutex::new(HashMap::new()),
        };
        let env = std::env::var(informal_llm::DEFAULT_PROVIDER_ENV).ok();
        match llm
            .config
            .as_ref()
            .map_err(String::clone)
            .and_then(|c| c.selected(env.as_deref()).map_err(|e| e.to_string()))
        {
            Ok(name) => {
                let _ = llm.select(&name);
            }
            Err(e) => *lock_or_recover(&llm.build_error) = Some(e),
        }
        llm
    }

    /// Build and select the named provider from `config/llm.toml`.
    pub(crate) fn select(&self, name: &str) -> Result<(), String> {
        let c = self.config.as_ref().map_err(String::clone)?;
        let p = c
            .providers
            .get(name)
            .ok_or_else(|| format!("no LLM provider {name}"))?;
        match informal_llm::build(name, p) {
            Ok(b) => {
                *lock_or_recover(&self.current) = Some((name.to_string(), Arc::from(b)));
                *lock_or_recover(&self.build_error) = None;
                Ok(())
            }
            Err(e) => {
                let e = format!("{e:#}");
                *lock_or_recover(&self.build_error) = Some(e.clone());
                Err(e)
            }
        }
    }

    /// Return the configured tool-calling mode for the active provider.
    fn tool_mode(&self) -> informal_llm::agent::ToolMode {
        let current = lock_or_recover(&self.current);
        let cfg = current
            .as_ref()
            .and_then(|(name, _)| self.config.as_ref().ok()?.providers.get(name));
        cfg.map_or(
            informal_llm::agent::ToolMode::Off,
            informal_llm::agent::ToolMode::of,
        )
    }

    /// Clone the currently selected provider, or return the last build error.
    fn provider(&self) -> Result<Arc<dyn informal_llm::LlmProvider>, String> {
        if let Some((_, p)) = lock_or_recover(&self.current).as_ref() {
            return Ok(p.clone());
        }
        Err(lock_or_recover(&self.build_error)
            .clone()
            .unwrap_or_else(|| "no LLM provider".into()))
    }
}

/// Health status for the currently selected LLM provider.
#[derive(Clone, Serialize)]
pub(crate) struct LlmStatus {
    /// Configured provider name.
    provider: String,
    /// Model identifier reported by the provider.
    model: String,
    /// Whether the provider passed its health probe.
    ok: bool,
    /// Diagnostic error message when `ok` is `false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

/// Check the active LLM provider and report whether its health endpoint responds.
#[tauri::command]
pub(crate) async fn llm_status(llm: State<'_, Llm>) -> Result<LlmStatus, String> {
    let p = match llm.provider() {
        Ok(p) => p,
        Err(e) => {
            return Ok(LlmStatus {
                provider: String::new(),
                model: String::new(),
                ok: false,
                error: Some(e),
            })
        }
    };
    let (provider, model) = (p.name().to_string(), p.model().to_string());
    let h = tokio::time::timeout(std::time::Duration::from_secs(8), p.health()).await;
    let error = match h {
        Ok(Ok(_)) => None,
        Ok(Err(e)) => Some(format!("{e:#}")),
        Err(_) => Some("health check timed out".into()),
    };
    Ok(LlmStatus {
        provider,
        model,
        ok: error.is_none(),
        error,
    })
}

/// Summary of one configured LLM provider entry for the status-bar picker.
#[derive(Clone, Serialize)]
pub(crate) struct ProviderEntry {
    /// Provider key in `config/llm.toml`.
    name: String,
    /// Provider backend kind (for example `"ollama"` or `"openai"`).
    kind: String,
    /// Model name configured for this provider.
    model: String,
    /// Base API URL.
    base_url: String,
    /// Whether this entry is currently selected.
    selected: bool,
}

/// List all configured LLM providers from `config/llm.toml`.
#[tauri::command]
pub(crate) fn llm_providers(llm: State<'_, Llm>) -> Result<Vec<ProviderEntry>, String> {
    let c = llm.config.as_ref().map_err(String::clone)?;
    let cur = lock_or_recover(&llm.current)
        .as_ref()
        .map(|(n, _)| n.clone());
    Ok(c.providers
        .iter()
        .map(|(n, p)| ProviderEntry {
            name: n.clone(),
            kind: p.kind.clone(),
            model: p.model.clone(),
            base_url: p.base_url.clone(),
            selected: cur.as_deref() == Some(n),
        })
        .collect())
}

/// Switch the active LLM provider for this session and probe its health.
#[tauri::command]
pub(crate) async fn llm_select(llm: State<'_, Llm>, name: String) -> Result<LlmStatus, String> {
    llm.select(&name)?;
    llm_status(llm).await
}

/// Streaming token or tool-step payload emitted on `"ask-delta"` and `"ask-step"`.
#[derive(Clone, Serialize)]
struct AskDelta<'a> {
    /// Request identifier chosen by the UI.
    id: u64,
    /// Text chunk or formatted tool step line.
    text: &'a str,
}

/// Terminal payload emitted once on `"ask-done"` when an ask finishes or is cancelled.
#[derive(Clone, Serialize)]
struct AskDone {
    /// Request identifier chosen by the UI.
    id: u64,
    /// Optional suggested Tcl command extracted from the model's answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    /// Prose explanation with the Tcl code fence removed.
    explanation: String,
    /// Error or `"cancelled"` string when the ask did not succeed.
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    /// Model identifier that produced the answer.
    model: String,
    /// Time to first token in milliseconds, when measured.
    first_token_ms: Option<u64>,
    /// Total elapsed wall-clock time in milliseconds.
    total_ms: u64,
}

/// Start an Ask mode query against the active LLM provider.
///
/// Returns `id` immediately; output streams as `"ask-delta"` and `"ask-step"`
/// events and finishes with at most one `"ask-done"` event. Reusing an active
/// `id` aborts the prior task before starting the new one. Suggested commands
/// are never executed automatically.
#[tauri::command]
pub(crate) fn ask(
    llm: State<'_, Llm>,
    id: u64,
    prompt: String,
    context: Option<String>,
) -> Result<u64, String> {
    let p = llm.provider()?;
    let flavor = *lock_or_recover(&FLAVOR);
    let session = lock_or_recover(&LAST_SESSION).clone();
    let flavor_word = if flavor == Flavor::Vcf { "vcf" } else { "jg" };
    let system = ask::system_prompt(
        flavor_word,
        &informal_fpv::compat::command_names(flavor),
        &session,
    );
    let user = match context.filter(|c| !c.trim().is_empty()) {
        Some(c) => format!("{prompt}\n\n(Context from the UI: {c})"),
        None => prompt,
    };
    let mode = llm.tool_mode();
    let tools = match (mode, APP.get().and_then(|a| a.try_state::<ai::Ai>())) {
        (informal_llm::agent::ToolMode::Off, _) | (_, None) => None,
        (_, Some(ai)) => Some(ask::Host(ai.api.clone())),
    };
    let system = match tools {
        Some(_) => format!("{system}\n\n{}", ask::TOOLS_NOTE),
        None => system,
    };
    let messages = vec![
        informal_llm::Message::system(system),
        informal_llm::Message::user(user),
    ];
    let generation = llm.next_gen.fetch_add(1, Ordering::Relaxed);
    // Held across spawn so a fast completion cannot race its own registration.
    let mut running = lock_or_recover(&llm.running);
    let task = tauri::async_runtime::spawn(async move {
        let mut on_event = |e: informal_llm::agent::Event| {
            let Some(app) = APP.get() else { return };
            match e {
                informal_llm::agent::Event::Text(text) => {
                    let _ = app.emit("ask-delta", AskDelta { id, text });
                }
                informal_llm::agent::Event::Call { name, arguments } => {
                    let text = &ask::step_text(name, arguments);
                    let _ = app.emit("ask-step", AskDelta { id, text });
                }
                informal_llm::agent::Event::Result { .. } => {}
            }
        };
        let (specs, host): (_, &dyn informal_llm::agent::ToolHost) = match &tools {
            Some(h) => (ask::tool_specs(), h),
            None => (Vec::new(), &ask::NoTools),
        };
        let limits = match mode {
            informal_llm::agent::ToolMode::Native => informal_llm::agent::Limits {
                max_steps: 12,
                max_result_chars: 20_000,
            },
            _ => informal_llm::agent::Limits::default(),
        };
        let run = informal_llm::agent::run(
            p.as_ref(),
            mode,
            &specs,
            host,
            messages,
            limits,
            &mut on_event,
        );
        let done = match run.await {
            Ok(r) => {
                let (explanation, command) = ask::split_answer(&r.text);
                AskDone {
                    id,
                    command,
                    explanation,
                    error: None,
                    model: r.model,
                    first_token_ms: r.first_token_ms,
                    total_ms: r.total_ms,
                }
            }
            Err(e) => AskDone {
                id,
                command: None,
                explanation: String::new(),
                error: Some(format!("{e:#}")),
                model: p.model().to_string(),
                first_token_ms: None,
                total_ms: 0,
            },
        };
        if let Some(app) = APP.get() {
            // Claim ownership of `id` before emitting `"ask-done"` so a
            // concurrent `ask_cancel` or duplicate `ask` never produces a
            // second terminal event.
            let should_emit = if let Some(llm) = app.try_state::<Llm>() {
                let mut map = lock_or_recover(&llm.running);
                if map.get(&id).is_some_and(|(g, _)| *g == generation) {
                    map.remove(&id);
                    true
                } else {
                    false
                }
            } else {
                true
            };
            if should_emit {
                let _ = app.emit("ask-done", done);
            }
        }
    });
    if let Some((_, prev)) = running.insert(id, (generation, task)) {
        prev.abort();
    }
    Ok(id)
}

/// Abort a running Ask query and emit a single `"ask-done"` event with
/// `error: "cancelled"`.
#[tauri::command]
pub(crate) fn ask_cancel(llm: State<'_, Llm>, id: u64) -> bool {
    let removed = lock_or_recover(&llm.running).remove(&id);
    let Some((_, handle)) = removed else {
        return false;
    };
    handle.abort();
    if let Some(app) = APP.get() {
        let _ = app.emit(
            "ask-done",
            AskDone {
                id,
                command: None,
                explanation: String::new(),
                error: Some("cancelled".into()),
                model: String::new(),
                first_token_ms: None,
                total_ms: 0,
            },
        );
    }
    true
}
