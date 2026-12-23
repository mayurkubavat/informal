//! Formal X-Propagation App (`check_xprop`).
//!
//! Uses exact 2-copy self-composition (`crate::miter`) rather than approximate
//! 3-valued ternary X-simulation: Copy 0 and Copy 1 share all deterministic
//! primary inputs, reset, and environment `assume` constraints, while
//! uninitialized registers (no `init`), explicit `X`/`Z` literals
//! (`informal_x_*`), undriven nets (`*_undriven`), and user-specified
//! `-x_source` signals take independent realizations in Copy 0 vs Copy 1.
//! Any sink (`outputs`, `control`, `memories`, `assertions`, or `-to <sig>`)
//! where `sink_0 != sink_1` after reset is a true X-propagation bug (`cex`);
//! `proven` certifies zero X-leakage across all reachable post-reset cycles.

use crate::app_runner::{run_app_target, AppRunOpts};
use crate::miter::{
    build_miter_btor2, collect_xprop_sinks, parse_full_model, replay_miter_cex, resolve_signal,
    MiterSpec,
};
use crate::session::{glob, Session};
use informal_engine::{LemmaHub, Verdict};
use informal_ir::{Op, Sort};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

static XPROP_SEQ: AtomicUsize = AtomicUsize::new(0);

/// Verification status of one X-propagation sink item (`check_xprop`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum XpropStatus {
    /// Sink has not been checked yet.
    Unprocessed,
    /// Proven free of X-propagation across all reachable post-reset cycles.
    Proven,
    /// X-propagation counterexample found.
    Cex {
        /// Counterexample trace depth in clock cycles, if known.
        depth: Option<u32>,
    },
    /// Solver did not reach a definitive verdict.
    Undetermined,
    /// Sink matched an active [`XpropWaiver`].
    Waived,
}

impl XpropStatus {
    /// Returns the short lowercase status word for CLI tables and JSON.
    pub fn word(self) -> &'static str {
        match self {
            Self::Unprocessed => "unprocessed",
            Self::Proven => "proven",
            Self::Cex { .. } => "cex",
            Self::Undetermined => "undetermined",
            Self::Waived => "waived",
        }
    }
}

/// User-defined X-propagation waiver rule matching source or sink signals.
#[derive(Debug, Clone, Serialize)]
pub struct XpropWaiver {
    /// Sequential waiver identifier.
    pub id: usize,
    /// Glob or substring pattern matched against signal names.
    pub pattern: String,
    /// When true, suppresses uninitialized source flops rather than waiving sinks.
    pub source_only: bool,
    /// Optional human justification note.
    pub comment: Option<String>,
}

/// One checked X-propagation sink target and its latest verification result.
#[derive(Debug, Clone, Serialize)]
pub struct XpropItem {
    /// Sink signal or assertion name.
    pub name: String,
    /// Sink category (`outputs`, `control`, `memories`, `assertions`, or `target`).
    pub category: String,
    /// Latest verification status for this sink.
    pub status: XpropStatus,
    /// Winning solver engine name, if any.
    pub engine: Option<String>,
    /// Wall-clock runtime in milliseconds.
    pub ms: u128,
    /// Path to replayed counterexample VCD trace when `status` is [`XpropStatus::Cex`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace: Option<String>,
}

/// Persistent `check_xprop` configuration, waivers, and verification results on [`Session`].
#[derive(Debug, Clone, Default, Serialize)]
pub struct XpropState {
    /// True once `check_xprop -init` has been executed.
    pub initialized: bool,
    /// Enabled sink categories (`outputs`, `control`, `memories`, `assertions`).
    pub categories: Vec<String>,
    /// Additional user-declared X-source signal names (`-x_source`).
    pub x_sources: Vec<String>,
    /// Explicit sink targets requested via `-to`.
    pub explicit_targets: Vec<String>,
    /// Active source and sink waivers.
    pub waivers: Vec<XpropWaiver>,
    /// Checked sink items from the most recent `check_xprop -prove` run.
    pub items: Vec<XpropItem>,
}

impl XpropState {
    /// Re-applies all non-`source_only` waivers to non-proven items in [`Self::items`].
    pub fn reapply_sink_waivers(&mut self) {
        for it in &mut self.items {
            if it.status != XpropStatus::Proven
                && self
                    .waivers
                    .iter()
                    .filter(|w| !w.source_only)
                    .any(|w| glob(&w.pattern, &it.name) || it.name.contains(w.pattern.as_str()))
            {
                it.status = XpropStatus::Waived;
            }
        }
    }
}

/// Runs 2-copy exact X-propagation proofs for all configured sinks in `s`.
pub fn prove(
    s: &mut Session,
    task: Option<&str>,
    timeout_override: Option<Duration>,
) -> Result<(), String> {
    if !s.elaborated {
        s.elaborate(None)
            .map_err(|e| format!("check_xprop: {e:#}"))?;
    }
    let task_name = match task {
        Some(t) => s.task_name(t)?,
        None => s.current_task.clone(),
    };
    let lowered = s.lower_for_xprop(&task_name)?;
    let m = parse_full_model(&lowered.btor2)?;
    let top = s.design.top.clone();

    let x_in_syms: HashSet<&str> = lowered
        .x_sources
        .x_const_inputs
        .iter()
        .chain(&lowered.x_sources.undriven_inputs)
        .filter(|x| !x.symbol.is_empty())
        .map(|x| x.symbol.as_str())
        .collect();
    let uninit_syms: HashSet<&str> = lowered
        .x_sources
        .uninit_states
        .iter()
        .filter(|x| !x.symbol.is_empty())
        .map(|x| x.symbol.as_str())
        .collect();
    let anyconst_syms: HashSet<&str> = lowered
        .anyconst_states
        .iter()
        .filter(|x| !x.symbol.is_empty())
        .map(|x| x.symbol.as_str())
        .collect();

    // 1. Identify X-source inputs by symbol (immune to abstraction renumbering) + user `-x_source`.
    let mut diverging_inputs: HashSet<u32> = HashSet::new();
    let mut diverging_nodes: HashMap<u32, String> = HashMap::new();
    for l in m.lines().filter(|l| l.op == Op::Input) {
        let sym_match = l.symbol.as_deref().is_some_and(|sym| {
            x_in_syms.contains(sym) || sym.starts_with("informal_x_") || sym.ends_with("_undriven")
        });
        if sym_match {
            diverging_inputs.insert(l.id);
        }
    }
    for src_name in &s.xprop.x_sources {
        let resolved = resolve_signal(&m, top.as_deref(), src_name)
            .map_err(|e| format!("check_xprop -x_source: {e}"))?;
        match resolved.direct_line {
            Some((id, Op::Input)) => {
                diverging_inputs.insert(id);
            }
            _ => {
                diverging_nodes.insert(resolved.node_ref.unsigned_abs() as u32, resolved.name);
            }
        }
    }

    // 2. Tie non-X states (`(* anyconst *)`, internal helpers, 2-state) and waived sources.
    //    For SV designs, `lowered.x_sources.uninit_states` is authoritative for BitVec states
    //    (covering 4-state flops, latches, and computed-clock flops); uninitialized `Sort::Array`
    //    memories also diverge unless explicitly waived.
    let has_sv_files = s.design.files.iter().any(|p| {
        p.extension()
            .and_then(|e| e.to_str())
            .is_none_or(|e| !e.eq_ignore_ascii_case("btor") && !e.eq_ignore_ascii_case("btor2"))
    });
    let mut tied_uninit_states: HashSet<u32> = HashSet::new();
    for l in m.lines().filter(|l| l.op == Op::State) {
        let sym = l.symbol.as_deref();
        let is_anyconst = sym.is_some_and(|name| anyconst_syms.contains(name));
        let is_array = matches!(l.sort.and_then(|sid| m.sort(sid)), Some(Sort::Array { .. }));
        let is_uninit_x =
            !is_anyconst && (sym.is_some_and(|name| uninit_syms.contains(name)) || is_array);
        let waived_src = sym.is_some_and(|name| {
            s.xprop
                .waivers
                .iter()
                .filter(|w| w.source_only)
                .any(|w| glob(&w.pattern, name) || name.contains(w.pattern.as_str()))
        });
        let should_tie = if has_sv_files {
            !is_uninit_x || waived_src
        } else {
            is_anyconst || waived_src || (!is_uninit_x && sym.is_some_and(is_xprop_internal_helper))
        };
        if should_tie {
            tied_uninit_states.insert(l.id);
        }
    }

    // 3. Collect target sinks.
    let mut targets: Vec<(i64, u32, String, String)> = Vec::new();
    if !s.xprop.explicit_targets.is_empty() {
        for tname in &s.xprop.explicit_targets {
            let r = resolve_signal(&m, top.as_deref(), tname)
                .map_err(|e| format!("check_xprop -to: {e}"))?;
            targets.push((r.node_ref, r.width, r.name, "explicit".into()));
        }
    } else {
        let cats = if s.xprop.categories.is_empty() {
            vec![
                "outputs".to_string(),
                "control".to_string(),
                "memories".to_string(),
            ]
        } else {
            s.xprop.categories.clone()
        };
        let top_outputs: Vec<String> = s
            .design
            .hierarchy
            .iter()
            .find(|sc| Some(&sc.name) == top.as_ref() || Some(&sc.module) == top.as_ref())
            .or_else(|| s.design.hierarchy.first())
            .map(|sc| {
                sc.signals
                    .iter()
                    .filter(|sig| {
                        sig.kind == "port" && matches!(sig.dir.as_deref(), Some("output" | "inout"))
                    })
                    .map(|sig| sig.name.clone())
                    .collect()
            })
            .unwrap_or_default();
        for (nref, w, name, cat) in collect_xprop_sinks(&m, top.as_deref(), &top_outputs, &cats) {
            targets.push((nref, w, name, cat.to_string()));
        }
    }

    let skip_steps = if s.reset.is_some() {
        s.reset_step_count()
    } else {
        0
    };
    let timeout = timeout_override.unwrap_or(s.time_limit);
    let active_engines = s.active_engines();
    let explicit_filter = !s.engine_filter.is_empty();
    let lemma_hub = LemmaHub::is_enabled().then(|| Arc::new(LemmaHub::new()));
    std::fs::create_dir_all(&s.workdir).map_err(|e| format!("check_xprop: {e}"))?;

    let mut items = Vec::with_capacity(targets.len());
    for (nref, w, name, cat) in targets {
        let base_name = name
            .strip_suffix("$oe")
            .or_else(|| name.strip_suffix("$out"))
            .unwrap_or(&name);
        if s.xprop
            .waivers
            .iter()
            .filter(|wv| !wv.source_only)
            .any(|wv| {
                glob(&wv.pattern, &name)
                    || name.contains(wv.pattern.as_str())
                    || glob(&wv.pattern, base_name)
                    || base_name.contains(wv.pattern.as_str())
            })
        {
            items.push(XpropItem {
                name,
                category: cat,
                status: XpropStatus::Waived,
                engine: None,
                ms: 0,
                trace: None,
            });
            continue;
        }
        let spec = MiterSpec {
            diverging_inputs: diverging_inputs.clone(),
            diverging_nodes: diverging_nodes.clone(),
            conditional_diverging_nodes: Vec::new(),
            conditional_state_corruptions: Vec::new(),
            uninit_states_diverge: true,
            tied_uninit_states: tied_uninit_states.clone(),
            skip_steps,
            guard_ref: None,
            target: (nref, w, format!("xprop_{name}")),
            emit_trace_outputs: true,
        };
        let miter_btor = build_miter_btor2(&m, &spec)?;
        let (engine_btor, _) = informal_svlang::split_trace(&miter_btor);
        let seq = XPROP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = s
            .workdir
            .join(format!("xprop_{}_{seq}.btor2", std::process::id()));
        std::fs::write(&path, engine_btor).map_err(|e| format!("check_xprop: {e}"))?;
        let tag = format!("xprop_{name}");
        let run = run_app_target(
            s,
            &path,
            engine_btor,
            AppRunOpts {
                engines: &active_engines,
                explicit_filter,
                timeout,
                effort: s.effort,
                max_depth: s.max_trace_length,
                lemma_hub: lemma_hub.clone(),
                cache_tag: Some("xprop"),
                cert_label: Some(&tag),
                require_cert: false,
            },
        );
        let _ = std::fs::remove_file(&path);
        let eng = run.winner_engine;
        let (status, trace) = match run.verdict {
            Verdict::Safe => (XpropStatus::Proven, None),
            Verdict::Unsafe { mut depth } => {
                let witness = run.witness.as_deref();
                match replay_miter_cex(s, &tag, &miter_btor, witness, depth) {
                    Ok((vcd_path, d)) => {
                        depth.get_or_insert(d as u32);
                        (XpropStatus::Cex { depth }, Some(vcd_path))
                    }
                    Err(Some(why)) => {
                        s.log(&format!(
                            "check_xprop {name}: counterexample did not replay ({why}); marked undetermined"
                        ));
                        (XpropStatus::Undetermined, None)
                    }
                    Err(None) => (XpropStatus::Cex { depth }, None),
                }
            }
            Verdict::Unknown { .. } => (XpropStatus::Undetermined, None),
        };
        items.push(XpropItem {
            name,
            category: cat,
            status,
            engine: eng,
            ms: u128::from(run.wall_ms),
            trace,
        });
    }

    s.xprop.items = items;
    s.xprop.initialized = true;
    Ok(())
}

fn is_xprop_internal_helper(sym: &str) -> bool {
    let leaf = sym.rsplit('.').next().unwrap_or(sym);
    let has_prefixed = |s: &str| {
        ["informal_", "svlang_"].iter().any(|pfx| {
            s.strip_prefix(pfx).is_some_and(|rest| {
                rest.starts_with("sva_")
                    || rest.starts_with("past_")
                    || rest.starts_with("was_")
                    || rest.starts_with("clk_")
                    || rest.starts_with("clkdata_")
                    || rest.starts_with("meminit_")
                    || matches!(
                        rest,
                        "init_step" | "step" | "clock" | "clock_phase" | "reset" | "partial_init"
                    )
            })
        })
    };
    has_prefixed(sym)
        || has_prefixed(leaf)
        || sym.contains("._sva_")
        || sym.contains("._past_")
        || sym.contains("._was_")
        || sym.contains("._clk_")
        || sym.contains("._clkdata_")
}

/// Formats a tabular summary report of `check_xprop` items and verdicts.
pub fn format_report(state: &XpropState) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<32} {:<10} {:<14} {:<14} detail",
        "target", "category", "status", "engine"
    );
    let _ = writeln!(out, "{}", "-".repeat(78));
    for it in &state.items {
        let detail = match it.status {
            XpropStatus::Proven => format!("{:.2} s (X-clean)", it.ms as f64 / 1000.0),
            XpropStatus::Cex { depth } => {
                let tr = it
                    .trace
                    .as_deref()
                    .map(|p| format!(" [trace: {p}]"))
                    .unwrap_or_default();
                format!(
                    "X-leakage at depth {} in {:.2} s{tr}",
                    depth.map_or("?".into(), |d| d.to_string()),
                    it.ms as f64 / 1000.0
                )
            }
            XpropStatus::Waived => "waived".into(),
            _ => String::new(),
        };
        let _ = writeln!(
            out,
            "{:<32} {:<10} {:<14} {:<14} {}",
            it.name,
            it.category,
            it.status.word(),
            it.engine.as_deref().unwrap_or("-"),
            detail
        );
    }
    out
}
