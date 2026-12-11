//! Native Synopsys Design Constraints (SDC 2.1) parser and multi-mode
//! (`func` / `scan` / `mbist` / custom) constraint overlay engine (`SDC-01`, `SDC-02`).
//!
//! Supports `create_clock`, `create_generated_clock`, `set_clock_groups`,
//! `set_input_delay`, `set_output_delay`, `set_false_path`, `set_multicycle_path`,
//! and `set_case_analysis`, feeding formal clock-ratio setup, mode-scoped case-analysis
//! assumptions, and CDC/exception reporting directly into [`Session`].

mod parser;
pub use parser::parse_sdc_str;

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::session::{Clock, Kind, Session};

pub const DEFAULT_SDC_MODE: &str = "func";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SdcClock {
    pub name: String,
    pub period_ns: f64,
    pub waveform: (f64, f64),
    pub targets: Vec<String>,
    pub add: bool,
    pub mode: String,
    pub source_file: Option<String>,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SdcGeneratedClock {
    pub name: String,
    pub source_pin: String,
    pub master_clock: Option<String>,
    pub divide_by: Option<u32>,
    pub multiply_by: Option<u32>,
    pub invert: bool,
    pub targets: Vec<String>,
    pub mode: String,
    pub source_file: Option<String>,
    pub line: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClockGroupKind {
    Asynchronous,
    LogicallyExclusive,
    PhysicallyExclusive,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SdcClockGroup {
    pub relation: ClockGroupKind,
    pub groups: Vec<Vec<String>>,
    pub mode: String,
    pub source_file: Option<String>,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SdcIoDelay {
    pub is_input: bool,
    pub clock: String,
    pub delay_ns: f64,
    pub max: bool,
    pub min: bool,
    pub targets: Vec<String>,
    pub mode: String,
    pub source_file: Option<String>,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TimingExceptionKind {
    FalsePath,
    MulticyclePath {
        cycles: u32,
        setup: bool,
        hold: bool,
        start: bool,
        end: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SdcTimingException {
    pub kind: TimingExceptionKind,
    pub from: Vec<String>,
    pub through: Vec<String>,
    pub to: Vec<String>,
    pub mode: String,
    pub source_file: Option<String>,
    pub line: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SdcCaseAnalysis {
    pub value: u8,
    pub targets: Vec<String>,
    pub mode: String,
    pub source_file: Option<String>,
    pub line: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SdcModeConstraints {
    pub mode: String,
    pub files: Vec<String>,
    pub clocks: Vec<SdcClock>,
    pub generated_clocks: Vec<SdcGeneratedClock>,
    pub clock_groups: Vec<SdcClockGroup>,
    pub io_delays: Vec<SdcIoDelay>,
    pub exceptions: Vec<SdcTimingException>,
    pub case_analyses: Vec<SdcCaseAnalysis>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SdcState {
    pub active_mode: String,
    pub modes: BTreeMap<String, SdcModeConstraints>,
}

impl Default for SdcState {
    fn default() -> Self {
        Self {
            active_mode: DEFAULT_SDC_MODE.to_string(),
            modes: BTreeMap::new(),
        }
    }
}

impl SdcState {
    pub fn mode_constraints(&self, mode: &str) -> Option<&SdcModeConstraints> {
        self.modes.get(mode)
    }

    pub fn active_constraints(&self) -> Option<&SdcModeConstraints> {
        self.modes.get(&self.active_mode)
    }

    /// Returns all pairs `(clk_a, clk_b, relation)` declared asynchronous or
    /// exclusive in `mode` (useful for CDC verification).
    pub fn cdc_clock_pairs(&self, mode: &str) -> Vec<(String, String, ClockGroupKind)> {
        let Some(mc) = self.modes.get(mode) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for cg in &mc.clock_groups {
            for i in 0..cg.groups.len() {
                for j in (i + 1)..cg.groups.len() {
                    for a in &cg.groups[i] {
                        for b in &cg.groups[j] {
                            out.push((a.clone(), b.clone(), cg.relation));
                        }
                    }
                }
            }
        }
        out
    }
}

/// Loads an SDC 2.1 file into `s.sdc` under `mode` (default `"func"`),
/// optionally applying its clocks and `set_case_analysis` assumptions to `s`.
pub fn load_sdc_file(
    s: &mut Session,
    path: &Path,
    mode: Option<&str>,
    apply: bool,
) -> Result<SdcModeConstraints, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("read_sdc: {}: {e}", path.display()))?;
    let canon = std::fs::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .display()
        .to_string();
    let mode_name = mode
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .unwrap_or(DEFAULT_SDC_MODE)
        .to_ascii_lowercase();
    let parsed = parse_sdc_str(&text, &mode_name, Some(&canon))?;
    let entry = s
        .sdc
        .modes
        .entry(mode_name.clone())
        .or_insert_with(|| SdcModeConstraints {
            mode: mode_name.clone(),
            ..Default::default()
        });
    entry.files.extend(parsed.files.clone());
    entry.clocks.extend(parsed.clocks.clone());
    entry
        .generated_clocks
        .extend(parsed.generated_clocks.clone());
    entry.clock_groups.extend(parsed.clock_groups.clone());
    entry.io_delays.extend(parsed.io_delays.clone());
    entry.exceptions.extend(parsed.exceptions.clone());
    entry.case_analyses.extend(parsed.case_analyses.clone());
    s.sdc.active_mode = mode_name.clone();
    if apply {
        apply_sdc_mode_to_session(s, &mode_name)?;
    }
    Ok(parsed)
}

/// Activates `mode` on `s.sdc` and applies its resolved clock period ratios
/// (`create_clock` / `create_generated_clock`) and `set_case_analysis` mode
/// constraints as formal assumptions in `s`.
pub fn apply_sdc_mode_to_session(s: &mut Session, mode: &str) -> Result<(), String> {
    let mode_norm = mode.trim().to_ascii_lowercase();
    let Some(mc) = s.sdc.modes.get(&mode_norm).cloned() else {
        return Err(format!("set_sdc_mode: unknown SDC mode `{mode_norm}`"));
    };
    s.sdc.active_mode = mode_norm.clone();

    let top = s.design.top.clone().unwrap_or_default();
    let top_prefix = format!("{top}.");
    let known_signals: BTreeSet<String> = s
        .elab
        .as_ref()
        .map(|d| {
            d.signals
                .iter()
                .filter_map(|sig| {
                    sig.path
                        .strip_prefix(&top_prefix)
                        .map(str::to_string)
                        .or_else(|| Some(sig.path.clone()))
                })
                .collect()
        })
        .unwrap_or_default();

    // 1. Apply clocks from `create_clock` (normalized to smallest base period -> factor 1).
    let base_period = mc
        .clocks
        .iter()
        .map(|c| c.period_ns)
        .filter(|p| *p > 0.0)
        .fold(f64::INFINITY, f64::min);
    if base_period.is_finite() {
        let mut new_clocks = Vec::new();
        let mut seen = BTreeSet::new();
        for c in &mc.clocks {
            let factor = (c.period_ns / base_period).round().max(1.0) as u32;
            let targets: Vec<String> = if c.targets.is_empty() {
                vec![c.name.clone()]
            } else {
                c.targets.clone()
            };
            for tgt in targets {
                let sig = tgt.trim_start_matches('/').replace('/', ".");
                if !known_signals.is_empty() && !known_signals.contains(&sig) {
                    continue;
                }
                if seen.insert(sig.clone()) {
                    new_clocks.push(Clock {
                        signal: sig,
                        edge: "posedge",
                        factor,
                        phase: 0,
                    });
                }
            }
        }
        for gc in &mc.generated_clocks {
            let master_factor = gc
                .master_clock
                .as_deref()
                .and_then(|mc_name| mc.clocks.iter().find(|c| c.name == mc_name))
                .or_else(|| {
                    mc.clocks
                        .iter()
                        .find(|c| c.targets.iter().any(|t| t == &gc.source_pin))
                })
                .map(|c| (c.period_ns / base_period).round().max(1.0) as u32)
                .unwrap_or(1);
            let factor = match (gc.divide_by, gc.multiply_by) {
                (Some(d), _) => master_factor.saturating_mul(d.max(1)),
                (None, Some(m)) => (master_factor / m.max(1)).max(1),
                (None, None) => master_factor,
            };
            for tgt in &gc.targets {
                let sig = tgt.trim_start_matches('/').replace('/', ".");
                if !known_signals.is_empty() && !known_signals.contains(&sig) {
                    continue;
                }
                if seen.insert(sig.clone()) {
                    new_clocks.push(Clock {
                        signal: sig,
                        edge: if gc.invert { "negedge" } else { "posedge" },
                        factor,
                        phase: 0,
                    });
                }
            }
        }
        if !new_clocks.is_empty() {
            s.clocks = new_clocks;
        }
    }

    // 2. Replace any prior SDC mode case-analysis assumptions with the active mode's constraints.
    s.props.retain(|p| !p.name.starts_with("sdc_mode_case_"));
    for ca in &mc.case_analyses {
        for tgt in &ca.targets {
            let sig = tgt.trim_start_matches('/').replace('/', ".");
            if !known_signals.is_empty() && !known_signals.contains(&sig) {
                continue;
            }
            let pname = format!(
                "sdc_mode_case_{}_{}",
                mode_norm,
                sig.replace(['.', '[', ']', '/'], "_")
            );
            let expr = format!("({sig} == 1'b{})", ca.value);
            s.add_property(Kind::Assume, Some(pname), &expr)?;
        }
    }
    Ok(())
}
