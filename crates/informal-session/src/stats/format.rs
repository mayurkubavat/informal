//! Human-readable formatting for [`DesignInfo`] and [`PropertyInfo`] tables.

use super::{Cone, DesignInfo, ProofStats};
use crate::session::Vacuity;
use informal_engine::portfolio::EngineRun;
use serde::Serialize;

/// `get_property_info`, as JSON and as the readable block of
/// `report -detail`.
#[derive(Debug, Clone, Serialize)]
pub struct PropertyInfo {
    /// Fully qualified property name.
    pub name: String,
    /// Property kind label (`"assert"`, `"assume"`, or `"cover"`).
    pub kind: &'static str,
    /// Owning task name.
    pub task: String,
    /// Whether the property is currently enabled.
    pub enabled: bool,
    /// Short lowercase status word.
    pub status: &'static str,
    /// Original SVA property expression text.
    pub expr: String,
    /// The vacuity checks' word, "not checked" for a proven assertion they
    /// did not look at, empty otherwise.
    pub vacuity: &'static str,
    /// Per-property proof measurements from the last run, if available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stats: Option<ProofStats>,
    /// Per-engine portfolio run records.
    pub engines: Vec<EngineRun>,
    /// Optional backward cone-of-influence statistics.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cone: Option<Cone>,
    /// Error message when cone measurement failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cone_error: Option<String>,
    /// Minimal proof core when computed via `prove -with_proof_core`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proof_core: Option<crate::proof_core::ProofCore>,
}

fn ms(v: u64) -> String {
    if v < 1000 {
        format!("{v} ms")
    } else {
        format!("{:.2} s", v as f64 / 1000.0)
    }
}

fn kib(v: u64) -> String {
    if v < 10 * 1024 {
        format!("{v} KiB")
    } else {
        format!("{:.1} MiB", v as f64 / 1024.0)
    }
}

const NOT: &str = "not measured";

impl PropertyInfo {
    /// The readable block (`report -detail`).
    pub fn text(&self) -> String {
        let mut rows: Vec<(&str, String)> = vec![
            ("property", self.name.clone()),
            ("type", self.kind.to_string()),
            ("task", self.task.clone()),
            (
                "status",
                if self.enabled {
                    self.status.to_string()
                } else {
                    format!("{} (disabled)", self.status)
                },
            ),
        ];
        match &self.stats {
            None => rows.push(("statistics", "none (not proved yet)".into())),
            Some(s) => {
                rows.push(("engine", s.engine.clone().unwrap_or_else(|| "-".into())));
                rows.push(("wall time", ms(s.wall_ms)));
                rows.push(("cpu time", s.cpu_ms.map_or(NOT.into(), ms)));
                rows.push((
                    "peak memory",
                    s.peak_rss_kb
                        .map_or("not measured (below an earlier peak)".into(), kib),
                ));
                rows.push((
                    "depth",
                    match (s.depth, s.depth_kind) {
                        (Some(d), Some(k)) => format!("{d} ({k})"),
                        _ => NOT.into(),
                    },
                ));
                rows.push((
                    "deepest bound",
                    s.max_bound.map_or(NOT.into(), |b| b.to_string()),
                ));
                rows.push((
                    "invariant clauses",
                    s.invariant_clauses
                        .map_or("none given".into(), |c| c.to_string()),
                ));
                rows.push((
                    "evidence",
                    s.evidence.clone().unwrap_or_else(|| "none given".into()),
                ));
                rows.push((
                    "certificate",
                    s.certificate
                        .clone()
                        .unwrap_or_else(|| "not asked for".into()),
                ));
            }
        }
        if !self.vacuity.is_empty() {
            rows.push(("vacuity", self.vacuity.to_string()));
        }
        match (&self.cone, &self.cone_error) {
            (Some(c), _) => rows.push((
                "cone of influence",
                format!(
                    "{} state(s), {} bits; {} input(s), {} bits",
                    c.states, c.state_bits, c.inputs, c.input_bits
                ),
            )),
            (None, Some(e)) => rows.push(("cone of influence", format!("not computed: {e}"))),
            _ => {}
        }
        if let Some(pc) = &self.proof_core {
            rows.push((
                "proof core states",
                if pc.states.is_empty() {
                    "none".into()
                } else {
                    pc.states.join(", ")
                },
            ));
            rows.push((
                "needed assumes",
                if pc.needed_assumptions.is_empty() {
                    "none".into()
                } else {
                    pc.needed_assumptions.join(", ")
                },
            ));
            if !pc.unused_assumptions.is_empty() {
                rows.push(("unused assumes", pc.unused_assumptions.join(", ")));
            }
        }
        let mut out = String::new();
        for (k, v) in rows {
            out += &format!("  {k:<18} {v}\n");
        }
        if !self.engines.is_empty() {
            out += "  engines:\n";
            for r in &self.engines {
                let outcome = serde_json::to_value(r.outcome)
                    .ok()
                    .and_then(|v| v.as_str().map(String::from))
                    .unwrap_or_default();
                out += &format!(
                    "    {:<22} {:<8} {:>10}  {}\n",
                    r.engine,
                    outcome,
                    ms(r.ms as u64),
                    r.depth.map_or(String::new(), |d| format!("depth {d}"))
                );
            }
        }
        out
    }
}

impl DesignInfo {
    /// The readable table (`report -design`).
    pub fn text(&self) -> String {
        let mut rows: Vec<(String, String)> = Vec::new();
        let mut row = |k: &str, v: String| rows.push((k.to_string(), v));
        row("top", self.top.clone().unwrap_or_else(|| "-".into()));
        row("design files", self.files.to_string());
        match &self.design {
            None if !self.elaborated => row("design", "not elaborated".into()),
            None => row("design", "not counted (the design does not lower)".into()),
            Some(d) => {
                row(
                    "instances",
                    format!("{} of {} module(s)", d.instances, d.modules),
                );
                row("inputs", format!("{} ({} bits)", d.inputs, d.input_bits));
                row("outputs", format!("{} ({} bits)", d.outputs, d.output_bits));
                row("flops", format!("{} ({} bits)", d.flops, d.flop_bits));
                row("latches", format!("{} ({} bits)", d.latches, d.latch_bits));
                let mems = d
                    .memories
                    .iter()
                    .map(|m| format!("{} {}x{}", m.name, m.words, m.width))
                    .collect::<Vec<_>>();
                row(
                    "memories",
                    match mems.len() {
                        0 => "0".into(),
                        n => format!("{n}: {}", mems.join(", ")),
                    },
                );
                let clocks = d
                    .clocks
                    .iter()
                    .map(|c| format!("{} ({}, {} reg)", c.signal, c.edges.join("/"), c.registers))
                    .collect::<Vec<_>>();
                row(
                    "clocks found",
                    if clocks.is_empty() {
                        "none".into()
                    } else {
                        clocks.join(", ")
                    },
                );
                let resets = d
                    .resets
                    .iter()
                    .map(|r| {
                        format!(
                            "{} (active {}, {} reg)",
                            r.signal,
                            if r.active_high { "high" } else { "low" },
                            r.registers
                        )
                    })
                    .collect::<Vec<_>>();
                row(
                    "async resets found",
                    if resets.is_empty() {
                        "none".into()
                    } else {
                        resets.join(", ")
                    },
                );
                row("undriven ranges", d.undriven.to_string());
            }
        }
        row(
            "clocks declared",
            if self.declared_clocks.is_empty() {
                "none".into()
            } else {
                self.declared_clocks.join(", ")
            },
        );
        row(
            "reset declared",
            self.declared_reset.clone().unwrap_or_else(|| "none".into()),
        );
        row(
            "black boxes",
            if self.black_boxes.is_empty() {
                "none".into()
            } else {
                self.black_boxes.join(", ")
            },
        );
        row("task", self.task.clone());
        row(
            "cut points",
            if self.cut_points.is_empty() {
                "none".into()
            } else {
                self.cut_points.join(", ")
            },
        );
        let p = &self.properties;
        row(
            "properties",
            format!(
                "{} assert, {} cover, {} assumption(s) in force, {} disabled",
                p.asserts, p.covers, p.assumptions, p.disabled
            ),
        );
        match (&self.model, &self.model_error) {
            (Some(m), _) => {
                row("model nodes", format!("{} (Btor2)", m.nodes));
                row(
                    "model states",
                    format!(
                        "{} ({} bits{})",
                        m.states,
                        m.state_bits,
                        if m.array_states > 0 {
                            format!(", {} arrays", m.array_states)
                        } else {
                            String::new()
                        }
                    ),
                );
                row(
                    "model inputs",
                    format!("{} ({} bits)", m.inputs, m.input_bits),
                );
                row(
                    "model targets",
                    format!(
                        "{} bad, {} justice, {} constraint(s)",
                        m.bad, m.justice, m.constraints
                    ),
                );
                row(
                    "AIG",
                    match (&m.aig, &m.aig_error) {
                        (Some(a), _) => format!(
                            "{} and(s), {} latch(es), {} input(s)",
                            a.ands, a.latches, a.inputs
                        ),
                        (None, Some(e)) => format!("not built: {e}"),
                        _ => "not built".into(),
                    },
                );
            }
            (None, Some(e)) => row("model", format!("not built: {e}")),
            _ => row("model", "not built (elaborate first)".into()),
        }
        let mut out = String::new();
        for (k, v) in rows {
            out += &format!("{k:<20} {v}\n");
        }
        out
    }
}

/// [`Vacuity`] as `report -detail` says it.
/// Maps an optional [`Vacuity`] result to its display word (`"not checked"` when `None`).
pub fn vacuity_word(v: Option<Vacuity>) -> &'static str {
    v.map_or("not checked", Vacuity::word)
}
