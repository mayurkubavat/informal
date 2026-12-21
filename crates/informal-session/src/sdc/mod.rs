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

/// Default SDC operating mode name (`"func"`).
pub const DEFAULT_SDC_MODE: &str = "func";

/// Primary clock definition parsed from SDC `create_clock`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SdcClock {
    /// Clock name (`-name` or first target pin/port).
    pub name: String,
    /// Clock period in nanoseconds.
    pub period_ns: f64,
    /// Rising and falling edge times `(rise_ns, fall_ns)`.
    pub waveform: (f64, f64),
    /// Target port or pin paths where the clock is defined.
    pub targets: Vec<String>,
    /// True when `-add` was specified to coexist with other clocks on the target.
    pub add: bool,
    /// SDC operating mode this clock belongs to.
    pub mode: String,
    /// Originating SDC file path, if loaded from disk.
    pub source_file: Option<String>,
    /// 1-based line number in the SDC file.
    pub line: usize,
}

/// Generated clock definition parsed from SDC `create_generated_clock`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SdcGeneratedClock {
    /// Generated clock name.
    pub name: String,
    /// Source pin or port (`-source`).
    pub source_pin: String,
    /// Optional explicit master clock name (`-master_clock`).
    pub master_clock: Option<String>,
    /// Optional integer frequency division factor (`-divide_by`).
    pub divide_by: Option<u32>,
    /// Optional integer frequency multiplication factor (`-multiply_by`).
    pub multiply_by: Option<u32>,
    /// True when `-invert` was specified.
    pub invert: bool,
    /// Target pin or port paths driven by this generated clock.
    pub targets: Vec<String>,
    /// SDC operating mode this clock belongs to.
    pub mode: String,
    /// Originating SDC file path, if loaded from disk.
    pub source_file: Option<String>,
    /// 1-based line number in the SDC file.
    pub line: usize,
}

/// Clock-domain relationship declared by SDC `set_clock_groups`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClockGroupKind {
    /// Clocks have no fixed phase relationship (`-asynchronous`).
    Asynchronous,
    /// Clocks are mutually exclusive logically (`-logically_exclusive`).
    LogicallyExclusive,
    /// Clocks are mutually exclusive physically (`-physically_exclusive`).
    PhysicallyExclusive,
}

/// Clock-group declaration parsed from SDC `set_clock_groups`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SdcClockGroup {
    /// Declared inter-group clock relationship.
    pub relation: ClockGroupKind,
    /// List of clock-name groups declared by `-group`.
    pub groups: Vec<Vec<String>>,
    /// SDC operating mode this declaration belongs to.
    pub mode: String,
    /// Originating SDC file path, if loaded from disk.
    pub source_file: Option<String>,
    /// 1-based line number in the SDC file.
    pub line: usize,
}

/// Boundary I/O delay parsed from SDC `set_input_delay` or `set_output_delay`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SdcIoDelay {
    /// True for `set_input_delay`, false for `set_output_delay`.
    pub is_input: bool,
    /// Reference clock name (`-clock`).
    pub clock: String,
    /// Delay value in nanoseconds.
    pub delay_ns: f64,
    /// True when `-max` applies.
    pub max: bool,
    /// True when `-min` applies.
    pub min: bool,
    /// Target port paths.
    pub targets: Vec<String>,
    /// SDC operating mode this delay belongs to.
    pub mode: String,
    /// Originating SDC file path, if loaded from disk.
    pub source_file: Option<String>,
    /// 1-based line number in the SDC file.
    pub line: usize,
}

/// Timing exception kind parsed from SDC `set_false_path` or `set_multicycle_path`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TimingExceptionKind {
    /// Paths ignored by timing analysis (`set_false_path`).
    FalsePath,
    /// Multi-cycle timing path exception (`set_multicycle_path`).
    MulticyclePath {
        /// Number of clock cycles allowed.
        cycles: u32,
        /// Applies to setup checks (`-setup`).
        setup: bool,
        /// Applies to hold checks (`-hold`).
        hold: bool,
        /// Measured relative to launch clock (`-start`).
        start: bool,
        /// Measured relative to capture clock (`-end`).
        end: bool,
    },
}

/// Timing exception record parsed from SDC `set_false_path` / `set_multicycle_path`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SdcTimingException {
    /// False-path or multicycle-path variant and parameters.
    pub kind: TimingExceptionKind,
    /// Launch points (`-from`).
    pub from: Vec<String>,
    /// Intermediate pins/nets (`-through`).
    pub through: Vec<String>,
    /// Capture points (`-to`).
    pub to: Vec<String>,
    /// SDC operating mode this exception belongs to.
    pub mode: String,
    /// Originating SDC file path, if loaded from disk.
    pub source_file: Option<String>,
    /// 1-based line number in the SDC file.
    pub line: usize,
}

/// Constant logic constraint parsed from SDC `set_case_analysis`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SdcCaseAnalysis {
    /// Forced constant bit value (`0` or `1`).
    pub value: u8,
    /// Target port or pin paths constrained to [`Self::value`].
    pub targets: Vec<String>,
    /// SDC operating mode this case analysis belongs to.
    pub mode: String,
    /// Originating SDC file path, if loaded from disk.
    pub source_file: Option<String>,
    /// 1-based line number in the SDC file.
    pub line: usize,
}

/// Complete set of SDC constraints collected for one operating mode (e.g. `func`, `scan`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SdcModeConstraints {
    /// Operating mode name.
    pub mode: String,
    /// SDC file paths loaded into this mode.
    pub files: Vec<String>,
    /// Primary clocks declared in this mode.
    pub clocks: Vec<SdcClock>,
    /// Generated clocks declared in this mode.
    pub generated_clocks: Vec<SdcGeneratedClock>,
    /// Clock group relationships declared in this mode.
    pub clock_groups: Vec<SdcClockGroup>,
    /// Input/output port delays declared in this mode.
    pub io_delays: Vec<SdcIoDelay>,
    /// False-path and multicycle-path exceptions declared in this mode.
    pub exceptions: Vec<SdcTimingException>,
    /// Case-analysis constant constraints declared in this mode.
    pub case_analyses: Vec<SdcCaseAnalysis>,
}

/// Multi-mode SDC constraint database stored on [`Session`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SdcState {
    /// Currently active SDC mode name.
    pub active_mode: String,
    /// Loaded constraints keyed by lowercase mode name.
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
    /// Returns the loaded constraints for `mode`, if present.
    pub fn mode_constraints(&self, mode: &str) -> Option<&SdcModeConstraints> {
        self.modes.get(mode)
    }

    /// Returns the loaded constraints for [`Self::active_mode`], if present.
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
