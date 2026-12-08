//! Formal Coverage & UNR App (`check_cov`).
//!
//! Provides formal coverage and unreachable (UNR) analysis over the lowered design:
//! - **Formal COI Observability (`coi`)**: exact backward cone-of-influence
//!   traversal over `informal_ir::Model` from enabled (or `Proven`, with
//!   `-enable_prove_based_proof_core`) assertion targets to registers (`state`)
//!   and inputs (`input`), flagging RTL logic no assertion observes.
//! - **Statement, Branch, Condition (MC/DC), Expression (FEC), Toggle, and FSM UNR**:
//!   compiler- and IR-synthesized formal reachability obligations checked under
//!   the task's reset and assumptions, with simulation-coverage-guided skipping
//!   (`-import_coverage`), strict soundness guardrails (`UnrKind`), OpenTitan
//!   security-instance protection (`-security`), and structured
//!   `svfault.cov_mask/1` JSON export (`-export_unr`).
//! - **Functional Covers (`functional`)**: status summary of user and RTL
//!   `cover` properties, unified with structured `check_cov -waiver` waivers.

mod btor_synth;
mod export;
mod import;
mod measure;
mod unr;
mod unr_models;

pub use export::{export_unr_doc, export_unr_json, filter_items, format_report};
pub use import::{import_coverage_file, import_coverage_str};
pub use measure::measure;

use crate::session::{glob, Kind, Session};
use serde::{Deserialize, Serialize};

/// Schema version tag emitted and consumed by `-export_unr` / `-import_coverage`.
pub const COV_MASK_SCHEMA_VERSION: &str = "svfault.cov_mask/1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CovModel {
    Coi,
    Statement,
    Branch,
    Condition,
    Expression,
    Toggle,
    Fsm,
    Functional,
}

impl CovModel {
    pub const ALL: &'static [Self] = &[
        Self::Coi,
        Self::Statement,
        Self::Branch,
        Self::Condition,
        Self::Expression,
        Self::Toggle,
        Self::Fsm,
        Self::Functional,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Coi => "coi",
            Self::Statement => "statement",
            Self::Branch => "branch",
            Self::Condition => "condition",
            Self::Expression => "expression",
            Self::Toggle => "toggle",
            Self::Fsm => "fsm",
            Self::Functional => "functional",
        }
    }

    pub fn parse_list(spec: &str) -> Result<Vec<Self>, String> {
        let mut out = Vec::new();
        for tok in spec.split(|c: char| c.is_whitespace() || c == ',') {
            if tok.is_empty() {
                continue;
            }
            let mapped: &[Self] = match tok.to_ascii_lowercase().as_str() {
                "all" => Self::ALL,
                "coi" | "observability" | "stimuli" | "checker" => &[Self::Coi],
                "statement" | "stmt" | "line" => &[Self::Statement],
                "branch" => &[Self::Branch],
                "cond" | "condition" | "mcdc" => &[Self::Condition],
                "expression" | "expr" | "fec" => &[Self::Expression],
                "toggle" => &[Self::Toggle],
                "fsm" | "state" => &[Self::Fsm],
                "functional" | "cover" => &[Self::Functional],
                other => {
                    return Err(format!(
                        "check_cov: unknown coverage type `{other}` (expected coi, statement, branch, condition, expression, toggle, fsm, functional, or all)"
                    ))
                }
            };
            for &m in mapped {
                if !out.contains(&m) {
                    out.push(m);
                }
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CovStatus {
    Covered,
    Uncovered,
    Unreachable,
    Undetermined,
    Waived,
}

impl CovStatus {
    pub fn word(self) -> &'static str {
        match self {
            Self::Covered => "covered",
            Self::Uncovered => "uncovered",
            Self::Unreachable => "unreachable (UNR)",
            Self::Undetermined => "undetermined",
            Self::Waived => "waived",
        }
    }

    pub fn json_word(self) -> &'static str {
        match self {
            Self::Covered => "covered",
            Self::Uncovered => "uncovered",
            Self::Unreachable => "unreachable",
            Self::Undetermined => "undetermined",
            Self::Waived => "waived",
        }
    }

    pub fn matches_exclude(self, ex: &str) -> bool {
        match ex.to_ascii_lowercase().as_str() {
            "covered" => self == Self::Covered,
            "uncovered" => self == Self::Uncovered,
            "unreachable" | "unr" => self == Self::Unreachable,
            "undetermined" | "unprocessed" => self == Self::Undetermined,
            "waived" => self == Self::Waived,
            _ => false,
        }
    }
}

/// Soundness & security provenance classification for UNR / undetermined items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnrKind {
    /// Proven unreachable with zero active assumptions and an unbounded proof.
    UnrStrict,
    /// Proven unreachable under recorded environment assumptions (`assume_core`).
    UnrEnv,
    /// Proven unreachable inside a security / FI-countermeasure instance; never auto-waived.
    UnrExpectedSecurity,
    /// Solver timed out, was bounded/BMC-only, or could not produce an unbounded proof.
    Undetermined,
}

impl UnrKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnrStrict => "unr_strict",
            Self::UnrEnv => "unr_env",
            Self::UnrExpectedSecurity => "unr_expected_security",
            Self::Undetermined => "undetermined",
        }
    }
}

/// One imported simulation coverage hit record (`-import_coverage`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImportedCovHit {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metric: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub sim_hits: u64,
}

/// Hint exported when a Condition (MC/DC) or Expression (FEC) cofactor check is proven UNR.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FecPruneHint {
    pub expression: String,
    pub term: String,
    pub polarity: bool,
    pub canonical_path: String,
    pub metric: String,
    pub unr_status: String,
    pub reason: String,
}

/// One entry in the `svfault.cov_mask/1` JSON export (`check_cov -export_unr`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnrExportEntry {
    pub id: String,
    pub canonical_path: String,
    pub metric: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    pub sim_hits: u64,
    pub status: String,
    pub unr_status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<String>,
    pub abstractions_used: Vec<String>,
    pub assume_core: Vec<String>,
}

/// Top-level `svfault.cov_mask/1` document exported by `check_cov -export_unr`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnrExportDoc {
    pub schema_version: String,
    pub top_module: String,
    pub unr_source: String,
    pub entries: Vec<UnrExportEntry>,
    pub fec_prune_hints: Vec<FecPruneHint>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct CovWaiver {
    pub id: usize,
    pub models: Vec<CovModel>,
    pub instance: Option<String>,
    pub source_file: Option<String>,
    pub start_line: Option<u32>,
    pub end_line: Option<u32>,
    pub expression: Option<String>,
    pub cover_item_id: Option<String>,
    pub comment: Option<String>,
}

impl CovWaiver {
    pub fn matches(&self, item: &CovItem) -> bool {
        if !self.models.is_empty() && !self.models.contains(&item.model) {
            return false;
        }
        if let Some(cid) = &self.cover_item_id {
            if !glob(cid, &item.id) && !glob(cid, &item.name) {
                return false;
            }
        }
        if let Some(inst) = &self.instance {
            let pat = if inst.contains('*') || inst.contains('?') {
                inst.clone()
            } else {
                format!("*{inst}*")
            };
            if !glob(&pat, &item.name) {
                return false;
            }
        }
        if let Some(expr) = &self.expression {
            let pat = if expr.contains('*') || expr.contains('?') {
                expr.clone()
            } else {
                format!("*{expr}*")
            };
            if !glob(&pat, &item.detail) && !glob(&pat, &item.name) {
                return false;
            }
        }
        if let Some(sf) = &self.source_file {
            let Some(item_file) = &item.file else {
                return false;
            };
            if !item_file.ends_with(sf.as_str()) && !glob(sf, item_file) {
                return false;
            }
        }
        if self.start_line.is_some() || self.end_line.is_some() {
            let Some(line) = item.line else {
                return false;
            };
            let lo = self.start_line.unwrap_or(0);
            let hi = self.end_line.unwrap_or(u32::MAX);
            if line < lo || line > hi {
                return false;
            }
        }
        true
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CovItem {
    pub id: String,
    pub task: String,
    pub model: CovModel,
    pub name: String,
    pub status: CovStatus,
    pub file: Option<String>,
    pub line: Option<u32>,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unr_kind: Option<UnrKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sim_hits: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assume_core: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub abstractions_used: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fec_hint: Option<FecPruneHint>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct CovState {
    pub initialized: bool,
    pub models: Vec<CovModel>,
    pub prove_based: bool,
    pub waivers: Vec<CovWaiver>,
    pub items: Vec<CovItem>,
    pub measured: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub imported_hits: Vec<ImportedCovHit>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub security_patterns: Vec<String>,
    #[serde(default)]
    pub formal_checks_run: usize,
    #[serde(default)]
    pub sim_skipped: usize,
}

impl CovState {
    pub fn active_models(&self) -> Vec<CovModel> {
        if self.models.is_empty() {
            vec![
                CovModel::Coi,
                CovModel::Branch,
                CovModel::Toggle,
                CovModel::Functional,
            ]
        } else {
            self.models.clone()
        }
    }

    /// Returns true if `name` or `file` matches any registered security / FI-countermeasure glob.
    pub fn matches_security(&self, name: &str, file: Option<&str>) -> bool {
        self.security_patterns.iter().any(|raw| {
            let pat = if raw.contains('*') || raw.contains('?') {
                raw.clone()
            } else {
                format!("*{raw}*")
            };
            glob(&pat, name) || file.is_some_and(|f| glob(&pat, f) || f.ends_with(raw.as_str()))
        })
    }

    pub fn reapply_security_tags(&mut self) {
        let patterns = self.security_patterns.clone();
        if patterns.is_empty() {
            return;
        }
        for item in &mut self.items {
            let is_sec = patterns.iter().any(|raw| {
                let pat = if raw.contains('*') || raw.contains('?') {
                    raw.clone()
                } else {
                    format!("*{raw}*")
                };
                glob(&pat, &item.name)
                    || item
                        .file
                        .as_deref()
                        .is_some_and(|f| glob(&pat, f) || f.ends_with(raw.as_str()))
            });
            if is_sec
                && (item.status == CovStatus::Unreachable
                    || matches!(
                        item.unr_kind,
                        Some(UnrKind::UnrStrict | UnrKind::UnrEnv | UnrKind::UnrExpectedSecurity)
                    ))
            {
                item.status = CovStatus::Unreachable;
                item.unr_kind = Some(UnrKind::UnrExpectedSecurity);
                if let Some(hint) = &mut item.fec_hint {
                    hint.unr_status = UnrKind::UnrExpectedSecurity.as_str().to_string();
                }
            }
        }
    }

    pub fn reapply_waivers(&mut self) {
        for item in &mut self.items {
            // Security/FI-countermeasure UNR items must never be auto-waived.
            if item.unr_kind == Some(UnrKind::UnrExpectedSecurity) {
                continue;
            }
            if item.status != CovStatus::Covered && self.waivers.iter().any(|w| w.matches(item)) {
                item.status = CovStatus::Waived;
            }
        }
    }
}

pub(super) fn active_task_assumes(s: &Session, task: &str) -> Vec<String> {
    s.props
        .iter()
        .filter(|p| p.task == task && p.kind == Kind::Assume && p.enabled)
        .map(|p| p.name.clone())
        .collect()
}

pub(super) fn active_abstractions(s: &Session, task: &str) -> Vec<String> {
    let mut out = Vec::new();
    for m in &s.design.bbox {
        out.push(format!("bbox_m:{m}"));
    }
    for inst in &s.design.bbox_instances {
        out.push(format!("bbox_i:{inst}"));
    }
    if let Some(w) = s.design.bbox_mul {
        out.push(format!("bbox_mul:{w}"));
    }
    if let Some(n) = s.design.bbox_a {
        out.push(format!("bbox_a:{n}"));
    }
    for cp in s.stopats_of(task) {
        out.push(format!("stopat:{cp}"));
    }
    for ca in &s.counter_abstractions {
        out.push(format!("abstract_counter:{}", ca.signal));
    }
    out
}

pub(super) fn classify_unr_kind(
    cov: &CovState,
    name: &str,
    file: Option<&str>,
    active_assumes: &[String],
) -> UnrKind {
    if cov.matches_security(name, file) {
        UnrKind::UnrExpectedSecurity
    } else if !active_assumes.is_empty() {
        UnrKind::UnrEnv
    } else {
        UnrKind::UnrStrict
    }
}
