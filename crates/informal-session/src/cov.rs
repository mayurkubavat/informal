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

use crate::session::{glob, only_target, target_name, Kind, Session, Status};
use informal_engine::{portfolio, CheckRequest, EngineKind, ModelFormat, Verdict};
use informal_ir::{Entry, Model, Op, Sort};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

static COV_TMP_SEQ: AtomicUsize = AtomicUsize::new(0);

/// Schema version tag emitted and consumed by `-export_unr` / `-import_coverage`.
pub const COV_MASK_SCHEMA_VERSION: &str = "svfault.cov_mask/1";

/// Maximum recursion depth when expanding 1-bit Boolean DAGs for MC/DC and FEC.
const MAX_BOOL_DAG_DEPTH: usize = 12;
/// Maximum atomic condition leaves per Boolean root.
const MAX_BOOL_LEAVES: usize = 16;
/// Maximum FSM transition checks per state register.
const MAX_FSM_TRANSITIONS_PER_REG: usize = 32;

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

/// Import simulation coverage hits from a `svfault.cov_mask/1` JSON file,
/// LCOV `.info` file, Verilator `.dat` file, or plain key-value target list.
pub fn import_coverage_file(s: &mut Session, path: &Path) -> Result<usize, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("check_cov -import_coverage: {}: {e}", path.display()))?;
    let parsed = import_coverage_str(&text, Some(path))?;
    let count = parsed.len();
    s.cov.imported_hits.extend(parsed);
    Ok(count)
}

/// Parse imported simulation coverage text in any supported format.
pub fn import_coverage_str(
    text: &str,
    path_hint: Option<&Path>,
) -> Result<Vec<ImportedCovHit>, String> {
    let trimmed = text.trim_start();
    let ext = path_hint
        .and_then(|p| p.extension())
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());

    if trimmed.starts_with('{') || ext.as_deref() == Some("json") {
        return parse_cov_mask_json(text);
    }

    let has_lcov = text.lines().any(|l| {
        let t = l.trim();
        t.starts_with("SF:")
            || t.starts_with("DA:")
            || t.starts_with("BRDA:")
            || t == "end_of_record"
    });
    if has_lcov || matches!(ext.as_deref(), Some("info" | "lcov")) {
        return parse_lcov(text);
    }

    let has_verilator = text.lines().any(|l| {
        let t = l.trim();
        t.starts_with("# SystemC::Coverage") || t.starts_with("C '")
    });
    if has_verilator || ext.as_deref() == Some("dat") {
        return parse_verilator_dat(text);
    }

    parse_simple_hit_list(text)
}

fn parse_cov_mask_json(text: &str) -> Result<Vec<ImportedCovHit>, String> {
    let val: serde_json::Value = serde_json::from_str(text)
        .map_err(|e| format!("check_cov -import_coverage: invalid JSON: {e}"))?;
    let entries = val
        .get("entries")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "check_cov -import_coverage: JSON missing `entries` array".to_string())?;
    let mut out = Vec::with_capacity(entries.len());
    for e in entries {
        let sim_hits = e
            .get("sim_hits")
            .or_else(|| e.get("hits"))
            .and_then(|v| v.as_u64())
            .unwrap_or(0);
        out.push(ImportedCovHit {
            canonical_path: e
                .get("canonical_path")
                .or_else(|| e.get("name"))
                .and_then(|v| v.as_str())
                .map(String::from),
            file: e.get("file").and_then(|v| v.as_str()).map(String::from),
            line: e
                .get("line")
                .and_then(|v| v.as_u64())
                .and_then(|n| u32::try_from(n).ok()),
            metric: e.get("metric").and_then(|v| v.as_str()).map(String::from),
            branch: e.get("branch").and_then(|v| v.as_str()).map(String::from),
            sim_hits,
        });
    }
    Ok(out)
}

fn parse_lcov(text: &str) -> Result<Vec<ImportedCovHit>, String> {
    let mut out = Vec::new();
    let mut current_file: Option<String> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if let Some(sf) = line.strip_prefix("SF:") {
            current_file = Some(sf.trim().to_string());
        } else if line == "end_of_record" {
            current_file = None;
        } else if let Some(rest) = line.strip_prefix("DA:") {
            let parts: Vec<&str> = rest.split(',').collect();
            if parts.len() >= 2 {
                if let (Ok(lno), Ok(hits)) = (
                    parts[0].trim().parse::<u32>(),
                    parts[1].trim().parse::<u64>(),
                ) {
                    out.push(ImportedCovHit {
                        canonical_path: None,
                        file: current_file.clone(),
                        line: Some(lno),
                        metric: Some("statement".to_string()),
                        branch: None,
                        sim_hits: hits,
                    });
                }
            }
        } else if let Some(rest) = line.strip_prefix("BRDA:") {
            let parts: Vec<&str> = rest.split(',').collect();
            if parts.len() >= 4 {
                if let Ok(lno) = parts[0].trim().parse::<u32>() {
                    let br = parts[2].trim().to_string();
                    let hits = if parts[3].trim() == "-" {
                        0
                    } else {
                        parts[3].trim().parse::<u64>().unwrap_or(0)
                    };
                    out.push(ImportedCovHit {
                        canonical_path: None,
                        file: current_file.clone(),
                        line: Some(lno),
                        metric: Some("branch".to_string()),
                        branch: Some(br),
                        sim_hits: hits,
                    });
                }
            }
        }
    }
    Ok(out)
}

fn parse_verilator_dat(text: &str) -> Result<Vec<ImportedCovHit>, String> {
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(rest) = line.strip_prefix("C '") else {
            continue;
        };
        let Some(end_q) = rest.rfind('\'') else {
            continue;
        };
        let meta = &rest[..end_q];
        let count_str = rest[end_q + 1..].trim();
        let sim_hits = count_str.parse::<u64>().unwrap_or(0);

        let mut file: Option<String> = None;
        let mut line_no: Option<u32> = None;
        let mut metric: Option<String> = None;
        let mut hier: Option<String> = None;
        let mut obj: Option<String> = None;
        let mut canonical_path: Option<String> = None;

        if meta.contains('\x01') && meta.contains('\x02') {
            for field in meta.split('\x01').filter(|f| !f.is_empty()) {
                if let Some((k, v)) = field.split_once('\x02') {
                    match k {
                        "f" => file = Some(v.to_string()),
                        "l" => line_no = v.parse::<u32>().ok(),
                        "t" => {
                            let lower = v.to_ascii_lowercase();
                            let mapped = match lower.as_str() {
                                "line" | "stmt" => "statement",
                                "branch" => "branch",
                                "toggle" => "toggle",
                                "expr" | "expression" => "expression",
                                "cond" | "condition" => "condition",
                                "fsm" => "fsm",
                                "user" | "cover" => "functional",
                                other => other,
                            };
                            metric = Some(mapped.to_string());
                        }
                        "h" => hier = Some(v.to_string()),
                        "o" => obj = Some(v.to_string()),
                        _ => {}
                    }
                }
            }
            canonical_path = match (hier, obj) {
                (Some(h), Some(o)) if !h.is_empty() && !o.is_empty() => Some(format!("{h}.{o}")),
                (Some(h), _) if !h.is_empty() => Some(h),
                (_, Some(o)) if !o.is_empty() => Some(o),
                _ => None,
            };
        } else if let Some((f, l)) = meta.rsplit_once(':') {
            if let Ok(lno) = l.parse::<u32>() {
                file = Some(f.to_string());
                line_no = Some(lno);
            } else {
                canonical_path = Some(meta.to_string());
            }
        } else if !meta.is_empty() {
            canonical_path = Some(meta.to_string());
        }

        out.push(ImportedCovHit {
            canonical_path,
            file,
            line: line_no,
            metric,
            branch: None,
            sim_hits,
        });
    }
    Ok(out)
}

fn parse_simple_hit_list(text: &str) -> Result<Vec<ImportedCovHit>, String> {
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // Key=value structured line: e.g. `path=dut.x metric=toggle hits=3` or `file=dut.sv line=12 hits=1`
        let tokens: Vec<&str> = line.split_whitespace().collect();
        if tokens.len() >= 2 && tokens.iter().all(|t| t.contains('=')) {
            let mut hit = ImportedCovHit {
                sim_hits: 1,
                ..Default::default()
            };
            for tok in tokens {
                if let Some((k, v)) = tok.split_once('=') {
                    match k.to_ascii_lowercase().as_str() {
                        "path" | "canonical_path" | "target" | "name" => {
                            hit.canonical_path = Some(v.to_string());
                        }
                        "file" => hit.file = Some(v.to_string()),
                        "line" => hit.line = v.parse::<u32>().ok(),
                        "metric" | "model" | "type" => hit.metric = Some(v.to_string()),
                        "branch" => hit.branch = Some(v.to_string()),
                        "hits" | "sim_hits" | "count" => {
                            hit.sim_hits = v.parse::<u64>().unwrap_or(0);
                        }
                        _ => {}
                    }
                }
            }
            out.push(hit);
            continue;
        }

        // Single target=hits or target: hits or target hits or bare target
        let (target_str, sim_hits) = if let Some((lhs, rhs)) = line.rsplit_once('=') {
            if let Ok(h) = rhs.trim().parse::<u64>() {
                (lhs.trim(), h)
            } else {
                (line, 1)
            }
        } else if tokens.len() >= 2 {
            if let Ok(h) = tokens.last().unwrap().parse::<u64>() {
                (tokens[0].trim_end_matches(':'), h)
            } else {
                (tokens[0], 1)
            }
        } else {
            (line, 1)
        };

        // Check if target_str is `file.sv:42`
        if let Some((f, l)) = target_str.rsplit_once(':') {
            if let Ok(lno) = l.parse::<u32>() {
                out.push(ImportedCovHit {
                    canonical_path: None,
                    file: Some(f.to_string()),
                    line: Some(lno),
                    metric: None,
                    branch: None,
                    sim_hits,
                });
                continue;
            }
        }

        out.push(ImportedCovHit {
            canonical_path: Some(target_str.to_string()),
            file: None,
            line: None,
            metric: None,
            branch: None,
            sim_hits,
        });
    }
    Ok(out)
}

fn metric_matches_model(metric: &str, model: CovModel) -> bool {
    match metric.to_ascii_lowercase().as_str() {
        "coi" | "observability" => model == CovModel::Coi,
        "statement" | "stmt" | "line" => model == CovModel::Statement,
        "branch" => model == CovModel::Branch,
        "cond" | "condition" | "mcdc" => model == CovModel::Condition,
        "expr" | "expression" | "fec" => model == CovModel::Expression,
        "toggle" => model == CovModel::Toggle,
        "fsm" | "state" => model == CovModel::Fsm,
        "functional" | "cover" => model == CovModel::Functional,
        "all" | "*" => true,
        _ => false,
    }
}

fn match_imported_hit(
    hits: &[ImportedCovHit],
    name: &str,
    model: CovModel,
    file: Option<&str>,
    line: Option<u32>,
) -> Option<u64> {
    let mut best: Option<u64> = None;
    for h in hits {
        if h.sim_hits == 0 {
            continue;
        }
        if let Some(m) = &h.metric {
            if !metric_matches_model(m, model) {
                continue;
            }
        }
        let mut matched = false;
        if let Some(cp) = &h.canonical_path {
            if cp == name
                || ((cp.contains('*') || cp.contains('?')) && glob(cp, name))
                || name.ends_with(&format!(".{cp}"))
            {
                matched = true;
            } else if let (Some((_, a_tail)), Some((_, b_tail))) =
                (cp.split_once('.'), name.split_once('.'))
            {
                if a_tail == b_tail {
                    matched = true;
                }
            }
        }
        if !matched && h.canonical_path.is_none() {
            if let (Some(hf), Some(hl), Some(it_f), Some(it_l)) = (&h.file, h.line, file, line) {
                let file_ok = it_f == hf.as_str()
                    || it_f.ends_with(hf.as_str())
                    || hf.ends_with(it_f)
                    || Path::new(it_f).file_name() == Path::new(hf).file_name();
                if file_ok && hl == it_l {
                    if let Some(br) = &h.branch {
                        if model == CovModel::Branch {
                            matched = match br.to_ascii_lowercase().as_str() {
                                "0" | "true" | "t" | "then" => name.ends_with("_true"),
                                "1" | "false" | "f" | "else" => name.ends_with("_false"),
                                other => name.contains(other),
                            };
                        } else {
                            matched = true;
                        }
                    } else {
                        matched = true;
                    }
                }
            }
        }
        if matched {
            best = Some(best.map_or(h.sim_hits, |prev| prev.max(h.sim_hits)));
        }
    }
    best
}

fn active_task_assumes(s: &Session, task: &str) -> Vec<String> {
    s.props
        .iter()
        .filter(|p| p.task == task && p.kind == Kind::Assume && p.enabled)
        .map(|p| p.name.clone())
        .collect()
}

fn active_abstractions(s: &Session, task: &str) -> Vec<String> {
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

fn classify_unr_kind(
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

/// Export a structured `svfault.cov_mask/1` JSON document from the measured session.
pub fn export_unr_doc(
    s: &Session,
    models: Option<&[CovModel]>,
    tasks: Option<&[String]>,
    excludes: &[String],
) -> UnrExportDoc {
    let shown = filter_items(&s.cov, models, tasks, excludes);
    let mut entries = Vec::with_capacity(shown.len());
    let mut fec_prune_hints = Vec::new();

    for it in shown {
        let unr_status = match it.unr_kind {
            Some(k) => k.as_str().to_string(),
            None => match it.status {
                CovStatus::Covered => "reachable".to_string(),
                CovStatus::Uncovered => "uncovered".to_string(),
                CovStatus::Unreachable => UnrKind::UnrStrict.as_str().to_string(),
                CovStatus::Undetermined => UnrKind::Undetermined.as_str().to_string(),
                CovStatus::Waived => "waived".to_string(),
            },
        };
        if it.status == CovStatus::Unreachable {
            if let Some(mut hint) = it.fec_hint.clone() {
                hint.unr_status = unr_status.clone();
                fec_prune_hints.push(hint);
            }
        }
        entries.push(UnrExportEntry {
            id: it.id.clone(),
            canonical_path: it.name.clone(),
            metric: it.model.as_str().to_string(),
            file: it.file.clone(),
            line: it.line,
            sim_hits: it.sim_hits.unwrap_or(0),
            status: it.status.json_word().to_string(),
            unr_status,
            provenance: it.provenance.clone(),
            abstractions_used: it.abstractions_used.clone(),
            assume_core: it.assume_core.clone(),
        });
    }

    UnrExportDoc {
        schema_version: COV_MASK_SCHEMA_VERSION.to_string(),
        top_module: s.design.top.clone().unwrap_or_default(),
        unr_source: "informal".to_string(),
        entries,
        fec_prune_hints,
    }
}

/// Serialize `export_unr_doc` to pretty-printed JSON.
pub fn export_unr_json(
    s: &Session,
    models: Option<&[CovModel]>,
    tasks: Option<&[String]>,
    excludes: &[String],
) -> Result<String, String> {
    let doc = export_unr_doc(s, models, tasks, excludes);
    serde_json::to_string_pretty(&doc).map_err(|e| format!("check_cov -export_unr: {e}"))
}

pub fn measure(
    s: &mut Session,
    tasks: &[String],
    models: &[CovModel],
    timeout_override: Option<Duration>,
) -> Result<(), String> {
    if !s.elaborated {
        s.elaborate(None).map_err(|e| format!("check_cov: {e:#}"))?;
    }
    let tasks: Vec<String> = if tasks.is_empty() {
        vec![s.current_task.clone()]
    } else {
        let mut out = Vec::with_capacity(tasks.len());
        for t in tasks {
            out.push(s.task_name(t)?);
        }
        out
    };
    let models = if models.is_empty() {
        s.cov.active_models()
    } else {
        models.to_vec()
    };

    let want_coi = models.contains(&CovModel::Coi);
    let want_stmt = models.contains(&CovModel::Statement);
    let want_branch = models.contains(&CovModel::Branch);
    let want_cond = models.contains(&CovModel::Condition);
    let want_expr = models.contains(&CovModel::Expression);
    let want_toggle = models.contains(&CovModel::Toggle);
    let want_fsm = models.contains(&CovModel::Fsm);
    let want_func = models.contains(&CovModel::Functional);
    let per_item_timeout =
        timeout_override.unwrap_or_else(|| s.time_limit.min(Duration::from_secs(5)));

    let mut items: Vec<CovItem> = Vec::new();
    let mut seq = 1usize;
    let mut formal_checks_run = 0usize;
    let mut sim_skipped = 0usize;

    for task in &tasks {
        let active_assumes = active_task_assumes(s, task);
        let abstractions = active_abstractions(s, task);

        if want_coi {
            let coi_items = measure_task_coi(s, task, s.cov.prove_based, &mut seq)?;
            items.extend(coi_items);
        }
        if want_stmt || want_branch || want_cond || want_expr || want_toggle || want_fsm {
            let req_models = UnrModelFlags {
                statement: want_stmt,
                branch: want_branch,
                condition: want_cond,
                expression: want_expr,
                toggle: want_toggle,
                fsm: want_fsm,
            };
            let unr_items = measure_task_unr(
                s,
                task,
                req_models,
                &active_assumes,
                &abstractions,
                per_item_timeout,
                &mut seq,
                &mut formal_checks_run,
                &mut sim_skipped,
            )?;
            items.extend(unr_items);
        }
        if want_func {
            for p in s
                .props
                .iter()
                .filter(|p| &p.task == task && p.kind == Kind::Cover && p.enabled)
            {
                let file = p.source.as_ref().map(|l| l.file.clone());
                let line = p.source.as_ref().map(|l| l.line);
                if let Some(hits) = match_imported_hit(
                    &s.cov.imported_hits,
                    &p.name,
                    CovModel::Functional,
                    file.as_deref(),
                    line,
                ) {
                    sim_skipped += 1;
                    items.push(CovItem {
                        id: format!("COV_{seq:04}"),
                        task: task.clone(),
                        model: CovModel::Functional,
                        name: p.name.clone(),
                        status: CovStatus::Covered,
                        file,
                        line,
                        detail: p.expr.clone(),
                        provenance: Some("sim_imported".to_string()),
                        unr_kind: None,
                        sim_hits: Some(hits),
                        assume_core: Vec::new(),
                        abstractions_used: Vec::new(),
                        fec_hint: None,
                    });
                    seq += 1;
                    continue;
                }
                let (status, unr_kind, provenance) = match &p.status {
                    Status::Covered { engine, .. } => {
                        (CovStatus::Covered, None, Some(format!("formal({engine})")))
                    }
                    Status::Unreachable { engine, .. } => {
                        let k =
                            classify_unr_kind(&s.cov, &p.name, file.as_deref(), &active_assumes);
                        (
                            CovStatus::Unreachable,
                            Some(k),
                            Some(format!("formal({engine})")),
                        )
                    }
                    _ => (CovStatus::Undetermined, Some(UnrKind::Undetermined), None),
                };
                items.push(CovItem {
                    id: format!("COV_{seq:04}"),
                    task: task.clone(),
                    model: CovModel::Functional,
                    name: p.name.clone(),
                    status,
                    file,
                    line,
                    detail: p.expr.clone(),
                    provenance,
                    unr_kind,
                    sim_hits: None,
                    assume_core: if status == CovStatus::Unreachable {
                        active_assumes.clone()
                    } else {
                        Vec::new()
                    },
                    abstractions_used: if status == CovStatus::Unreachable {
                        abstractions.clone()
                    } else {
                        Vec::new()
                    },
                    fec_hint: None,
                });
                seq += 1;
            }
        }
    }

    s.cov.items = items;
    s.cov.measured = true;
    s.cov.formal_checks_run = formal_checks_run;
    s.cov.sim_skipped = sim_skipped;
    s.cov.reapply_security_tags();
    s.cov.reapply_waivers();
    Ok(())
}

fn measure_task_coi(
    s: &Session,
    task: &str,
    prove_based_only: bool,
    seq: &mut usize,
) -> Result<Vec<CovItem>, String> {
    let btor = s.task_model(task)?;
    let m = informal_ir::parse(&btor).map_err(|e| format!("check_cov: {e}"))?;

    let has_proven = s.props.iter().any(|p| {
        p.task == task
            && p.kind == Kind::Assert
            && p.enabled
            && matches!(p.status, Status::Proven { .. })
    });
    let use_proven_only = prove_based_only || has_proven;

    let mut active_targets: HashSet<String> = HashSet::new();
    for (idx, p) in s.props.iter().enumerate() {
        if p.task != task || p.kind != Kind::Assert || !p.enabled {
            continue;
        }
        if use_proven_only && !matches!(p.status, Status::Proven { .. }) {
            continue;
        }
        active_targets.insert(s.check_name(idx));
    }

    let mut next_deps: HashMap<u32, Vec<u32>> = HashMap::new();
    for l in m.lines().filter(|l| matches!(l.op, Op::Next | Op::Init)) {
        if let [state, rest @ ..] = l.args.as_slice() {
            next_deps
                .entry(state.unsigned_abs() as u32)
                .or_default()
                .extend(rest.iter().map(|a| a.unsigned_abs() as u32));
        }
    }

    let mut todo: Vec<u32> = Vec::new();
    for l in m.lines() {
        if matches!(l.op, Op::Bad | Op::Justice) {
            if let Some(sym) = l.symbol.as_deref() {
                if active_targets.contains(sym) {
                    todo.extend(l.args.iter().map(|a| a.unsigned_abs() as u32));
                }
            }
        }
    }

    let mut seen: HashSet<u32> = HashSet::new();
    let mut covered_syms: HashSet<String> = HashSet::new();
    let all_have_proof_cores = prove_based_only
        && has_proven
        && s.props
            .iter()
            .filter(|p| {
                p.task == task
                    && p.kind == Kind::Assert
                    && p.enabled
                    && matches!(p.status, Status::Proven { .. })
            })
            .all(|p| p.proof_core.is_some());
    if all_have_proof_cores {
        for p in s.props.iter().filter(|p| {
            p.task == task
                && p.kind == Kind::Assert
                && p.enabled
                && matches!(p.status, Status::Proven { .. })
        }) {
            if let Some(pc) = &p.proof_core {
                covered_syms.extend(pc.states.iter().cloned());
                covered_syms.extend(pc.inputs.iter().cloned());
            }
        }
        todo.clear();
    }
    while let Some(id) = todo.pop() {
        if !seen.insert(id) {
            continue;
        }
        let Some(l) = m.line(id) else { continue };
        match l.op {
            Op::State => {
                if let Some(sym) = &l.symbol {
                    covered_syms.insert(sym.clone());
                }
                todo.extend(next_deps.get(&id).into_iter().flatten().copied());
            }
            Op::Input => {
                if let Some(sym) = &l.symbol {
                    covered_syms.insert(sym.clone());
                }
            }
            _ => todo.extend(l.args.iter().map(|a| a.unsigned_abs() as u32)),
        }
    }

    let clock_names = session_clock_names(s);

    let mut out = Vec::new();
    for l in m.lines() {
        if !matches!(l.op, Op::State | Op::Input) {
            continue;
        }
        let Some(sym) = l.symbol.as_deref() else {
            continue;
        };
        if is_internal_sym(sym, &clock_names) {
            continue;
        }
        let kind_word = if l.op == Op::State {
            "register"
        } else {
            "input"
        };
        let status = if covered_syms.contains(sym) {
            CovStatus::Covered
        } else {
            CovStatus::Uncovered
        };
        out.push(CovItem {
            id: format!("COV_{seq:04}"),
            task: task.to_string(),
            model: CovModel::Coi,
            name: sym.to_string(),
            status,
            file: None,
            line: None,
            detail: format!("COI {kind_word}"),
            provenance: Some("formal(coi)".to_string()),
            unr_kind: None,
            sim_hits: None,
            assume_core: Vec::new(),
            abstractions_used: Vec::new(),
            fec_hint: None,
        });
        *seq += 1;
    }
    Ok(out)
}

#[derive(Clone, Copy)]
struct UnrModelFlags {
    statement: bool,
    branch: bool,
    condition: bool,
    expression: bool,
    toggle: bool,
    fsm: bool,
}

struct SolveVerdict {
    status: CovStatus,
    provenance: Option<String>,
    unr_kind: Option<UnrKind>,
    sim_hits: Option<u64>,
    assume_core: Vec<String>,
    abstractions_used: Vec<String>,
}

#[allow(clippy::too_many_arguments)]
fn solve_single_obligation(
    s: &Session,
    safety_engines: &[std::sync::Arc<dyn informal_engine::Engine>],
    isolated_btor: &str,
    name: &str,
    model_kind: CovModel,
    file: Option<&str>,
    line: Option<u32>,
    active_assumes: &[String],
    abstractions: &[String],
    timeout: Duration,
    formal_checks_run: &mut usize,
    sim_skipped: &mut usize,
) -> Result<SolveVerdict, String> {
    if let Some(hits) = match_imported_hit(&s.cov.imported_hits, name, model_kind, file, line) {
        *sim_skipped += 1;
        return Ok(SolveVerdict {
            status: CovStatus::Covered,
            provenance: Some("sim_imported".to_string()),
            unr_kind: None,
            sim_hits: Some(hits),
            assume_core: Vec::new(),
            abstractions_used: Vec::new(),
        });
    }

    *formal_checks_run += 1;
    let has_bad = isolated_btor
        .lines()
        .any(|l| l.split_whitespace().nth(1) == Some("bad"));
    if !has_bad {
        let k = classify_unr_kind(&s.cov, name, file, active_assumes);
        return Ok(SolveVerdict {
            status: CovStatus::Unreachable,
            provenance: Some("formal(structural)".to_string()),
            unr_kind: Some(k),
            sim_hits: None,
            assume_core: active_assumes.to_vec(),
            abstractions_used: abstractions.to_vec(),
        });
    }

    let tmp_id = COV_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let model_path = s
        .workdir
        .join(format!("cov_{}_{tmp_id}.btor2", std::process::id()));
    std::fs::write(&model_path, isolated_btor).map_err(|e| format!("check_cov: {e}"))?;
    let req = CheckRequest {
        model: model_path.clone(),
        format: ModelFormat::Btor2,
        timeout,
        effort: s.effort,
        max_depth: s.max_trace_length,
    };
    let selected = informal_engine::selector::select_for_btor(
        safety_engines,
        isolated_btor,
        !s.engine_filter.is_empty(),
    );
    let run = portfolio::run_until(&selected, &req, None, Some(s.stop.as_ref()));
    let _ = std::fs::remove_file(&model_path);

    let winner_engine = run.winner.as_ref().map(|w| w.engine.clone());
    match portfolio::verdict(&run) {
        Verdict::Unsafe { .. } => Ok(SolveVerdict {
            status: CovStatus::Covered,
            provenance: Some(format!(
                "formal({})",
                winner_engine.as_deref().unwrap_or("portfolio")
            )),
            unr_kind: None,
            sim_hits: None,
            assume_core: Vec::new(),
            abstractions_used: Vec::new(),
        }),
        Verdict::Safe => {
            // Soundness guardrail: never classify a bounded or BMC-only result as UNR.
            let unbounded_proof = s.prove_bound.is_none()
                && winner_engine.as_deref().is_some_and(|wname| {
                    selected.iter().any(|e| {
                        e.name() == wname && {
                            let caps = e.capabilities();
                            caps.proves && caps.kind != EngineKind::Bmc
                        }
                    })
                });
            if !unbounded_proof {
                return Ok(SolveVerdict {
                    status: CovStatus::Undetermined,
                    provenance: Some(format!(
                        "formal_bounded({})",
                        winner_engine.as_deref().unwrap_or("bmc")
                    )),
                    unr_kind: Some(UnrKind::Undetermined),
                    sim_hits: None,
                    assume_core: Vec::new(),
                    abstractions_used: Vec::new(),
                });
            }
            let k = classify_unr_kind(&s.cov, name, file, active_assumes);
            Ok(SolveVerdict {
                status: CovStatus::Unreachable,
                provenance: Some(format!(
                    "formal({})",
                    winner_engine.as_deref().unwrap_or("prover")
                )),
                unr_kind: Some(k),
                sim_hits: None,
                assume_core: active_assumes.to_vec(),
                abstractions_used: abstractions.to_vec(),
            })
        }
        Verdict::Unknown { .. } => Ok(SolveVerdict {
            status: CovStatus::Undetermined,
            provenance: winner_engine.map(|e| format!("formal({e})")),
            unr_kind: Some(UnrKind::Undetermined),
            sim_hits: None,
            assume_core: Vec::new(),
            abstractions_used: Vec::new(),
        }),
    }
}

#[allow(clippy::too_many_arguments)]
fn measure_task_unr(
    s: &Session,
    task: &str,
    flags: UnrModelFlags,
    active_assumes: &[String],
    abstractions: &[String],
    timeout: Duration,
    seq: &mut usize,
    formal_checks_run: &mut usize,
    sim_skipped: &mut usize,
) -> Result<Vec<CovItem>, String> {
    let need_branch_lower = flags.branch || flags.statement;
    let (btor, props) = s.lower_for_coverage(task, need_branch_lower, flags.toggle)?;
    let (engine_btor, _) = informal_svlang::split_trace(&btor);
    let safety_engines: Vec<_> = s
        .active_engines()
        .into_iter()
        .filter(|e| e.capabilities().kind != EngineKind::Liveness)
        .collect();
    std::fs::create_dir_all(&s.workdir).map_err(|e| format!("check_cov: {e}"))?;

    let mut out = Vec::new();
    let mut branch_verdict_cache: HashMap<String, (CovStatus, Option<String>, Option<UnrKind>)> =
        HashMap::new();

    // 1. Branch & Toggle covers lowered by informal-svlang.
    for p in &props {
        let model_kind = if p.name.contains("._cov_branch_") {
            if !flags.branch {
                continue;
            }
            CovModel::Branch
        } else if p.name.contains("._cov_toggle") {
            if !flags.toggle {
                continue;
            }
            CovModel::Toggle
        } else {
            continue;
        };
        let keep = target_name(&p.name);
        let isolated = only_target(engine_btor, &keep);
        let v = solve_single_obligation(
            s,
            &safety_engines,
            &isolated,
            &p.name,
            model_kind,
            p.file.as_deref(),
            p.line,
            active_assumes,
            abstractions,
            timeout,
            formal_checks_run,
            sim_skipped,
        )?;
        if model_kind == CovModel::Branch && v.provenance.as_deref() != Some("sim_imported") {
            branch_verdict_cache
                .insert(p.name.clone(), (v.status, v.provenance.clone(), v.unr_kind));
        }
        let detail = match model_kind {
            CovModel::Branch => {
                if p.name.ends_with("_true") {
                    "branch true arm".into()
                } else {
                    "branch false arm".into()
                }
            }
            CovModel::Toggle => {
                if p.name.ends_with("_rise") {
                    "toggle 0->1".into()
                } else if p.name.ends_with("_fall") {
                    "toggle 1->0".into()
                } else {
                    "toggle change".into()
                }
            }
            _ => String::new(),
        };
        out.push(CovItem {
            id: format!("COV_{seq:04}"),
            task: task.to_string(),
            model: model_kind,
            name: p.name.clone(),
            status: v.status,
            file: p.file.clone(),
            line: p.line,
            detail,
            provenance: v.provenance,
            unr_kind: v.unr_kind,
            sim_hits: v.sim_hits,
            assume_core: v.assume_core,
            abstractions_used: v.abstractions_used,
            fec_hint: None,
        });
        *seq += 1;
    }

    // 2. Statement reachability (reuses branch-arm reachability obligations with file/line).
    if flags.statement {
        for p in props.iter().filter(|p| p.name.contains("._cov_branch_")) {
            let stmt_name = p.name.replace("._cov_branch_", "._cov_stmt_");
            let v = if let Some(hits) = match_imported_hit(
                &s.cov.imported_hits,
                &stmt_name,
                CovModel::Statement,
                p.file.as_deref(),
                p.line,
            ) {
                *sim_skipped += 1;
                SolveVerdict {
                    status: CovStatus::Covered,
                    provenance: Some("sim_imported".to_string()),
                    unr_kind: None,
                    sim_hits: Some(hits),
                    assume_core: Vec::new(),
                    abstractions_used: Vec::new(),
                }
            } else if let Some((status, prov, kind)) = branch_verdict_cache.get(&p.name) {
                SolveVerdict {
                    status: *status,
                    provenance: prov.clone(),
                    unr_kind: if *status == CovStatus::Unreachable {
                        Some(classify_unr_kind(
                            &s.cov,
                            &stmt_name,
                            p.file.as_deref(),
                            active_assumes,
                        ))
                    } else {
                        *kind
                    },
                    sim_hits: None,
                    assume_core: if *status == CovStatus::Unreachable {
                        active_assumes.to_vec()
                    } else {
                        Vec::new()
                    },
                    abstractions_used: if *status == CovStatus::Unreachable {
                        abstractions.to_vec()
                    } else {
                        Vec::new()
                    },
                }
            } else {
                let keep = target_name(&p.name);
                let isolated = only_target(engine_btor, &keep);
                solve_single_obligation(
                    s,
                    &safety_engines,
                    &isolated,
                    &stmt_name,
                    CovModel::Statement,
                    p.file.as_deref(),
                    p.line,
                    active_assumes,
                    abstractions,
                    timeout,
                    formal_checks_run,
                    sim_skipped,
                )?
            };
            out.push(CovItem {
                id: format!("COV_{seq:04}"),
                task: task.to_string(),
                model: CovModel::Statement,
                name: stmt_name,
                status: v.status,
                file: p.file.clone(),
                line: p.line,
                detail: if p.name.ends_with("_true") {
                    "statement (then arm)".into()
                } else {
                    "statement (else arm)".into()
                },
                provenance: v.provenance,
                unr_kind: v.unr_kind,
                sim_hits: v.sim_hits,
                assume_core: v.assume_core,
                abstractions_used: v.abstractions_used,
                fec_hint: None,
            });
            *seq += 1;
        }
    }

    // 3. IR-synthesized Condition (MC/DC), Expression (FEC), and FSM UNR models.
    if flags.condition || flags.expression || flags.fsm {
        let engine_m = informal_ir::parse(engine_btor).map_err(|e| format!("check_cov: {e}"))?;
        let full_m = informal_ir::parse(&btor).map_err(|e| format!("check_cov: {e}"))?;
        let base_btor = strip_targets(engine_btor);
        let clock_names = session_clock_names(s);
        let node_names = build_node_names(&engine_m, &full_m);
        let rtl_nodes = collect_rtl_nodes(&engine_m, &full_m, &clock_names);
        let skip_steps = if s.reset.is_some() {
            s.reset_step_count()
        } else {
            0
        };

        if flags.condition {
            let cond_items = measure_condition_mcdc(
                s,
                task,
                &safety_engines,
                &base_btor,
                &engine_m,
                &node_names,
                &rtl_nodes,
                skip_steps,
                active_assumes,
                abstractions,
                timeout,
                seq,
                formal_checks_run,
                sim_skipped,
            )?;
            out.extend(cond_items);
        }

        if flags.expression {
            let expr_items = measure_expression_fec(
                s,
                task,
                &safety_engines,
                &base_btor,
                &engine_m,
                &node_names,
                &rtl_nodes,
                skip_steps,
                active_assumes,
                abstractions,
                timeout,
                seq,
                formal_checks_run,
                sim_skipped,
            )?;
            out.extend(expr_items);
        }

        if flags.fsm {
            let fsm_items = measure_fsm_unr(
                s,
                task,
                &safety_engines,
                &base_btor,
                &engine_m,
                &clock_names,
                skip_steps,
                active_assumes,
                abstractions,
                timeout,
                seq,
                formal_checks_run,
                sim_skipped,
            )?;
            out.extend(fsm_items);
        }
    }

    Ok(out)
}

fn session_clock_names(s: &Session) -> HashSet<String> {
    let top_prefix = s
        .design
        .top
        .as_deref()
        .map(|t| format!("{t}."))
        .unwrap_or_default();
    s.clocks
        .iter()
        .flat_map(|c| [c.signal.clone(), format!("{top_prefix}{}", c.signal)])
        .collect()
}

fn is_internal_sym(sym: &str, clock_names: &HashSet<String>) -> bool {
    sym.starts_with("informal_")
        || sym.contains("_sva_")
        || sym.contains("_past_")
        || sym.contains("_was_")
        || sym.contains("_clk_")
        || sym.contains("_cov_")
        || clock_names.contains(sym)
}

fn strip_targets(btor: &str) -> String {
    btor.lines()
        .filter(|l| {
            !matches!(
                l.split_whitespace().nth(1),
                Some("bad" | "fair" | "justice")
            )
        })
        .flat_map(|l| [l, "\n"])
        .collect()
}

fn sanitize_sym(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '$') {
            out.push(c);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "n".to_string()
    } else {
        out
    }
}

fn build_node_names(engine_m: &Model, full_m: &Model) -> HashMap<u32, String> {
    let mut names: HashMap<u32, String> = HashMap::new();
    for l in engine_m.lines() {
        if let Some(sym) = &l.symbol {
            names.entry(l.id).or_insert_with(|| sym.clone());
        }
    }
    for l in full_m.lines() {
        if l.op == Op::Output {
            if let (Some(&arg), Some(sym)) = (l.args.first(), &l.symbol) {
                let nid = arg.unsigned_abs() as u32;
                if engine_m.line(nid).is_some() {
                    names.entry(nid).or_insert_with(|| sym.clone());
                }
            }
        }
    }
    names
}

fn describe_node(m: &Model, names: &HashMap<u32, String>, id: u32) -> String {
    if let Some(sym) = names.get(&id) {
        return sym.clone();
    }
    if let Some(l) = m.line(id) {
        if matches!(l.op, Op::Eq | Op::Neq) && l.args.len() == 2 {
            let a0 = l.args[0].unsigned_abs() as u32;
            let a1 = l.args[1].unsigned_abs() as u32;
            let op_s = if l.op == Op::Eq { "eq" } else { "neq" };
            if let (Some(lhs), Some(val)) = (names.get(&a0), const_u64(m, a1)) {
                return format!("{lhs}_{op_s}_{val}");
            }
            if let (Some(val), Some(rhs)) = (const_u64(m, a0), names.get(&a1)) {
                return format!("{rhs}_{op_s}_{val}");
            }
        }
    }
    format!("n{id}")
}

fn const_u64(m: &Model, id: u32) -> Option<u64> {
    let l = m.line(id)?;
    let w = l.sort.and_then(|s| m.width(s)).unwrap_or(1);
    match l.op {
        Op::Zero => Some(0),
        Op::One => Some(1),
        Op::Ones => Some(if w >= 64 { u64::MAX } else { (1u64 << w) - 1 }),
        Op::Const => u64::from_str_radix(l.nums.first()?, 2).ok(),
        Op::Constd => l.nums.first()?.parse::<u64>().ok(),
        Op::Consth => u64::from_str_radix(l.nums.first()?, 16).ok(),
        _ => None,
    }
}

fn is_const_op(op: Op) -> bool {
    matches!(
        op,
        Op::Zero | Op::One | Op::Ones | Op::Const | Op::Constd | Op::Consth
    )
}

fn is_bool_gate(m: &Model, id: u32) -> bool {
    let Some(l) = m.line(id) else { return false };
    let Some(srt) = l.sort else { return false };
    if m.width(srt) != Some(1) {
        return false;
    }
    matches!(
        l.op,
        Op::And
            | Op::Or
            | Op::Xor
            | Op::Nand
            | Op::Nor
            | Op::Xnor
            | Op::Not
            | Op::Iff
            | Op::Implies
            | Op::Ite
    )
}

fn collect_rtl_nodes(
    engine_m: &Model,
    full_m: &Model,
    clock_names: &HashSet<String>,
) -> HashSet<u32> {
    let mut internal_ids: HashSet<u32> = HashSet::new();
    for l in engine_m.lines() {
        if matches!(l.op, Op::State | Op::Input) {
            if let Some(sym) = l.symbol.as_deref() {
                if is_internal_sym(sym, clock_names) {
                    internal_ids.insert(l.id);
                }
            }
        }
    }

    let mut todo: Vec<u32> = Vec::new();
    for l in engine_m.lines() {
        if l.op == Op::Next && l.args.len() >= 2 {
            let st_id = l.args[0].unsigned_abs() as u32;
            if !internal_ids.contains(&st_id) {
                todo.push(l.args[1].unsigned_abs() as u32);
            }
        }
    }
    for l in full_m.lines() {
        if l.op == Op::Output {
            let skip = l
                .symbol
                .as_deref()
                .is_some_and(|sym| is_internal_sym(sym, clock_names));
            if !skip {
                if let Some(&arg) = l.args.first() {
                    let nid = arg.unsigned_abs() as u32;
                    if engine_m.line(nid).is_some() {
                        todo.push(nid);
                    }
                }
            }
        }
    }

    let mut visited: HashSet<u32> = HashSet::new();
    while let Some(id) = todo.pop() {
        if !visited.insert(id) {
            continue;
        }
        let Some(l) = engine_m.line(id) else { continue };
        if matches!(l.op, Op::State | Op::Input) {
            continue;
        }
        for &arg in &l.args {
            todo.push(arg.unsigned_abs() as u32);
        }
    }
    visited
}

fn find_bv1_sort(m: &Model) -> Option<u32> {
    m.entries().iter().find_map(|e| match e {
        Entry::Sort {
            id,
            sort: Sort::BitVec(1),
            ..
        } => Some(*id),
        _ => None,
    })
}

fn emit_post_rst_gate(
    out: &mut String,
    next_id: &mut u32,
    sort1: u32,
    z1: u32,
    o1: u32,
    skip_steps: u32,
) -> Option<u32> {
    if skip_steps == 0 {
        return None;
    }
    let mut cur = o1;
    for step in 0..skip_steps {
        let st = *next_id;
        *next_id += 1;
        let ini = *next_id;
        *next_id += 1;
        let nxt = *next_id;
        *next_id += 1;
        let _ = writeln!(out, "{st} state {sort1} _cov_post_rst_{step}");
        let _ = writeln!(out, "{ini} init {sort1} {st} {z1}");
        let _ = writeln!(out, "{nxt} next {sort1} {st} {cur}");
        cur = st;
    }
    Some(cur)
}

fn collect_bool_leaves(
    m: &Model,
    r: i64,
    depth: usize,
    visited: &mut HashSet<u32>,
    leaves: &mut Vec<u32>,
) {
    if leaves.len() >= MAX_BOOL_LEAVES {
        return;
    }
    let nid = r.unsigned_abs() as u32;
    if !visited.insert(nid) {
        return;
    }
    let Some(l) = m.line(nid) else { return };
    if is_const_op(l.op) {
        return;
    }
    if depth > 0 && is_bool_gate(m, nid) {
        for &arg in &l.args {
            collect_bool_leaves(m, arg, depth - 1, visited, leaves);
        }
    } else if l.sort.and_then(|s| m.width(s)) == Some(1) {
        leaves.push(nid);
    }
}

#[allow(clippy::too_many_arguments)]
fn subst_bool_dag(
    m: &Model,
    r: i64,
    target_leaf: u32,
    target_val: bool,
    sort1: u32,
    z1: u32,
    o1: u32,
    depth: usize,
    next_id: &mut u32,
    extra: &mut String,
    memo: &mut HashMap<u32, i64>,
) -> i64 {
    let nid = r.unsigned_abs() as u32;
    let neg = r < 0;
    if nid == target_leaf {
        return if target_val ^ neg {
            o1 as i64
        } else {
            z1 as i64
        };
    }
    if let Some(&cached) = memo.get(&nid) {
        return if neg { -cached } else { cached };
    }
    if depth == 0 || !is_bool_gate(m, nid) {
        return r;
    }
    let Some(line) = m.line(nid) else { return r };
    let mut new_args = Vec::with_capacity(line.args.len());
    for &arg in &line.args {
        let sub = subst_bool_dag(
            m,
            arg,
            target_leaf,
            target_val,
            sort1,
            z1,
            o1,
            depth - 1,
            next_id,
            extra,
            memo,
        );
        new_args.push(sub);
    }
    if new_args == line.args {
        memo.insert(nid, nid as i64);
        return r;
    }
    let new_id = *next_id;
    *next_id += 1;
    let _ = write!(extra, "{new_id} {} {sort1}", line.op.name());
    for a in &new_args {
        let _ = write!(extra, " {a}");
    }
    extra.push('\n');
    memo.insert(nid, new_id as i64);
    if neg {
        -(new_id as i64)
    } else {
        new_id as i64
    }
}

/// Build an isolated Btor2 model checking `(a_i == polarity) && (F|_{a_i=1} != F|_{a_i=0})`.
#[allow(clippy::too_many_arguments)]
fn build_cofactor_btor(
    base_btor: &str,
    m: &Model,
    root_ref: i64,
    leaf_id: u32,
    polarity: bool,
    skip_steps: u32,
    target_sym: &str,
) -> String {
    let mut next_id = m.last_id().unwrap_or(0) + 1;
    let mut extra = String::new();
    let sort1 = match find_bv1_sort(m) {
        Some(s) => s,
        None => {
            let s = next_id;
            next_id += 1;
            let _ = writeln!(extra, "{s} sort bitvec 1");
            s
        }
    };
    let z1 = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{z1} zero {sort1}");
    let o1 = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{o1} one {sort1}");

    let mut memo1 = HashMap::new();
    let cof1 = subst_bool_dag(
        m,
        root_ref,
        leaf_id,
        true,
        sort1,
        z1,
        o1,
        MAX_BOOL_DAG_DEPTH,
        &mut next_id,
        &mut extra,
        &mut memo1,
    );
    let mut memo0 = HashMap::new();
    let cof0 = subst_bool_dag(
        m,
        root_ref,
        leaf_id,
        false,
        sort1,
        z1,
        o1,
        MAX_BOOL_DAG_DEPTH,
        &mut next_id,
        &mut extra,
        &mut memo0,
    );

    let diff = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{diff} xor {sort1} {cof1} {cof0}");

    let lit = if polarity {
        leaf_id as i64
    } else {
        -(leaf_id as i64)
    };
    let cond = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{cond} and {sort1} {lit} {diff}");

    let final_cond = if let Some(post_rst) =
        emit_post_rst_gate(&mut extra, &mut next_id, sort1, z1, o1, skip_steps)
    {
        let g = next_id;
        next_id += 1;
        let _ = writeln!(extra, "{g} and {sort1} {post_rst} {cond}");
        g
    } else {
        cond
    };
    let bad = next_id;
    let _ = writeln!(extra, "{bad} bad {final_cond} {}", sanitize_sym(target_sym));

    let mut full = String::with_capacity(base_btor.len() + extra.len());
    full.push_str(base_btor);
    full.push_str(&extra);
    full
}

/// Build an isolated Btor2 model checking `(sel == polarity) && (t != e)` for a mux `ite(sel, t, e)`.
#[allow(clippy::too_many_arguments)]
fn build_mux_cond_btor(
    base_btor: &str,
    m: &Model,
    sel_ref: i64,
    then_ref: i64,
    else_ref: i64,
    polarity: bool,
    skip_steps: u32,
    target_sym: &str,
) -> String {
    let mut next_id = m.last_id().unwrap_or(0) + 1;
    let mut extra = String::new();
    let sort1 = match find_bv1_sort(m) {
        Some(s) => s,
        None => {
            let s = next_id;
            next_id += 1;
            let _ = writeln!(extra, "{s} sort bitvec 1");
            s
        }
    };
    let z1 = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{z1} zero {sort1}");
    let o1 = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{o1} one {sort1}");

    let diff = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{diff} neq {sort1} {then_ref} {else_ref}");

    let lit = if polarity { sel_ref } else { -sel_ref };
    let cond = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{cond} and {sort1} {lit} {diff}");

    let final_cond = if let Some(post_rst) =
        emit_post_rst_gate(&mut extra, &mut next_id, sort1, z1, o1, skip_steps)
    {
        let g = next_id;
        next_id += 1;
        let _ = writeln!(extra, "{g} and {sort1} {post_rst} {cond}");
        g
    } else {
        cond
    };
    let bad = next_id;
    let _ = writeln!(extra, "{bad} bad {final_cond} {}", sanitize_sym(target_sym));

    let mut full = String::with_capacity(base_btor.len() + extra.len());
    full.push_str(base_btor);
    full.push_str(&extra);
    full
}

#[allow(clippy::too_many_arguments)]
fn measure_condition_mcdc(
    s: &Session,
    task: &str,
    safety_engines: &[std::sync::Arc<dyn informal_engine::Engine>],
    base_btor: &str,
    m: &Model,
    node_names: &HashMap<u32, String>,
    rtl_nodes: &HashSet<u32>,
    skip_steps: u32,
    active_assumes: &[String],
    abstractions: &[String],
    timeout: Duration,
    seq: &mut usize,
    formal_checks_run: &mut usize,
    sim_skipped: &mut usize,
) -> Result<Vec<CovItem>, String> {
    let mut out = Vec::new();
    let mut seen_names: HashSet<String> = HashSet::new();

    for l in m.lines() {
        if l.op != Op::Ite || !rtl_nodes.contains(&l.id) || l.args.len() < 3 {
            continue;
        }
        let sel = l.args[0];
        let sel_id = sel.unsigned_abs() as u32;
        if m.line(sel_id).is_some_and(|sl| is_const_op(sl.op)) {
            continue;
        }
        let expr_name = describe_node(m, node_names, l.id);

        if is_bool_gate(m, sel_id) {
            let mut visited = HashSet::new();
            let mut leaves = Vec::new();
            collect_bool_leaves(m, sel, MAX_BOOL_DAG_DEPTH, &mut visited, &mut leaves);
            for leaf in leaves {
                let leaf_name = describe_node(m, node_names, leaf);
                for polarity in [true, false] {
                    let pol_tag = if polarity { "t" } else { "f" };
                    let item_name = format!(
                        "{}._cov_cond_{}_{}",
                        sanitize_sym(&expr_name),
                        sanitize_sym(&leaf_name),
                        pol_tag
                    );
                    if !seen_names.insert(item_name.clone()) {
                        continue;
                    }
                    let isolated = build_cofactor_btor(
                        base_btor, m, sel, leaf, polarity, skip_steps, &item_name,
                    );
                    let v = solve_single_obligation(
                        s,
                        safety_engines,
                        &isolated,
                        &item_name,
                        CovModel::Condition,
                        None,
                        None,
                        active_assumes,
                        abstractions,
                        timeout,
                        formal_checks_run,
                        sim_skipped,
                    )?;
                    let fec_hint = Some(FecPruneHint {
                        expression: expr_name.clone(),
                        term: leaf_name.clone(),
                        polarity,
                        canonical_path: item_name.clone(),
                        metric: CovModel::Condition.as_str().to_string(),
                        unr_status: v
                            .unr_kind
                            .map(|k| k.as_str().to_string())
                            .unwrap_or_else(|| "reachable".to_string()),
                        reason: format!(
                            "MC/DC condition cofactor ({leaf_name}=={}) cannot independently affect {expr_name}",
                            u8::from(polarity)
                        ),
                    });
                    out.push(CovItem {
                        id: format!("COV_{seq:04}"),
                        task: task.to_string(),
                        model: CovModel::Condition,
                        name: item_name,
                        status: v.status,
                        file: None,
                        line: None,
                        detail: format!(
                            "MC/DC condition {leaf_name}=={} on {expr_name}",
                            u8::from(polarity)
                        ),
                        provenance: v.provenance,
                        unr_kind: v.unr_kind,
                        sim_hits: v.sim_hits,
                        assume_core: v.assume_core,
                        abstractions_used: v.abstractions_used,
                        fec_hint,
                    });
                    *seq += 1;
                }
            }
        } else {
            let sel_name = describe_node(m, node_names, sel_id);
            for polarity in [true, false] {
                let pol_tag = if polarity { "t" } else { "f" };
                let item_name = format!(
                    "{}._cov_cond_{}_{}",
                    sanitize_sym(&expr_name),
                    sanitize_sym(&sel_name),
                    pol_tag
                );
                if !seen_names.insert(item_name.clone()) {
                    continue;
                }
                let isolated = build_mux_cond_btor(
                    base_btor, m, sel, l.args[1], l.args[2], polarity, skip_steps, &item_name,
                );
                let v = solve_single_obligation(
                    s,
                    safety_engines,
                    &isolated,
                    &item_name,
                    CovModel::Condition,
                    None,
                    None,
                    active_assumes,
                    abstractions,
                    timeout,
                    formal_checks_run,
                    sim_skipped,
                )?;
                let fec_hint = Some(FecPruneHint {
                    expression: expr_name.clone(),
                    term: sel_name.clone(),
                    polarity,
                    canonical_path: item_name.clone(),
                    metric: CovModel::Condition.as_str().to_string(),
                    unr_status: v
                        .unr_kind
                        .map(|k| k.as_str().to_string())
                        .unwrap_or_else(|| "reachable".to_string()),
                    reason: format!(
                        "mux condition ({sel_name}=={}) cannot alter output of {expr_name}",
                        u8::from(polarity)
                    ),
                });
                out.push(CovItem {
                    id: format!("COV_{seq:04}"),
                    task: task.to_string(),
                    model: CovModel::Condition,
                    name: item_name,
                    status: v.status,
                    file: None,
                    line: None,
                    detail: format!(
                        "MC/DC mux condition {sel_name}=={} on {expr_name}",
                        u8::from(polarity)
                    ),
                    provenance: v.provenance,
                    unr_kind: v.unr_kind,
                    sim_hits: v.sim_hits,
                    assume_core: v.assume_core,
                    abstractions_used: v.abstractions_used,
                    fec_hint,
                });
                *seq += 1;
            }
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn measure_expression_fec(
    s: &Session,
    task: &str,
    safety_engines: &[std::sync::Arc<dyn informal_engine::Engine>],
    base_btor: &str,
    m: &Model,
    node_names: &HashMap<u32, String>,
    rtl_nodes: &HashSet<u32>,
    skip_steps: u32,
    active_assumes: &[String],
    abstractions: &[String],
    timeout: Duration,
    seq: &mut usize,
    formal_checks_run: &mut usize,
    sim_skipped: &mut usize,
) -> Result<Vec<CovItem>, String> {
    let mut consumed_by_bool: HashSet<u32> = HashSet::new();
    for l in m.lines() {
        if rtl_nodes.contains(&l.id) && is_bool_gate(m, l.id) {
            for &arg in &l.args {
                consumed_by_bool.insert(arg.unsigned_abs() as u32);
            }
        }
    }

    let mut out = Vec::new();
    let mut seen_names: HashSet<String> = HashSet::new();

    for l in m.lines() {
        if !rtl_nodes.contains(&l.id) || !is_bool_gate(m, l.id) || consumed_by_bool.contains(&l.id)
        {
            continue;
        }
        let mut visited = HashSet::new();
        let mut leaves = Vec::new();
        collect_bool_leaves(
            m,
            l.id as i64,
            MAX_BOOL_DAG_DEPTH,
            &mut visited,
            &mut leaves,
        );
        if leaves.is_empty() {
            continue;
        }
        if leaves.len() < 2 && l.op != Op::Not && !node_names.contains_key(&l.id) {
            continue;
        }
        let expr_name = describe_node(m, node_names, l.id);

        for leaf in leaves {
            let leaf_name = describe_node(m, node_names, leaf);
            for polarity in [true, false] {
                let pol_tag = if polarity { "t" } else { "f" };
                let item_name = format!(
                    "{}._cov_fec_{}_{}",
                    sanitize_sym(&expr_name),
                    sanitize_sym(&leaf_name),
                    pol_tag
                );
                if !seen_names.insert(item_name.clone()) {
                    continue;
                }
                let isolated = build_cofactor_btor(
                    base_btor,
                    m,
                    l.id as i64,
                    leaf,
                    polarity,
                    skip_steps,
                    &item_name,
                );
                let v = solve_single_obligation(
                    s,
                    safety_engines,
                    &isolated,
                    &item_name,
                    CovModel::Expression,
                    None,
                    None,
                    active_assumes,
                    abstractions,
                    timeout,
                    formal_checks_run,
                    sim_skipped,
                )?;
                let fec_hint = Some(FecPruneHint {
                    expression: expr_name.clone(),
                    term: leaf_name.clone(),
                    polarity,
                    canonical_path: item_name.clone(),
                    metric: CovModel::Expression.as_str().to_string(),
                    unr_status: v
                        .unr_kind
                        .map(|k| k.as_str().to_string())
                        .unwrap_or_else(|| "reachable".to_string()),
                    reason: format!(
                        "FEC cofactor ({leaf_name}=={}) is non-controlling in {expr_name}",
                        u8::from(polarity)
                    ),
                });
                out.push(CovItem {
                    id: format!("COV_{seq:04}"),
                    task: task.to_string(),
                    model: CovModel::Expression,
                    name: item_name,
                    status: v.status,
                    file: None,
                    line: None,
                    detail: format!(
                        "FEC cofactor {leaf_name}=={} on {expr_name}",
                        u8::from(polarity)
                    ),
                    provenance: v.provenance,
                    unr_kind: v.unr_kind,
                    sim_hits: v.sim_hits,
                    assume_core: v.assume_core,
                    abstractions_used: v.abstractions_used,
                    fec_hint,
                });
                *seq += 1;
            }
        }
    }
    Ok(out)
}

fn build_fsm_state_btor(
    base_btor: &str,
    m: &Model,
    state_id: u32,
    state_sort: u32,
    state_val: u64,
    skip_steps: u32,
    target_sym: &str,
) -> String {
    let mut next_id = m.last_id().unwrap_or(0) + 1;
    let mut extra = String::new();
    let sort1 = match find_bv1_sort(m) {
        Some(s) => s,
        None => {
            let s = next_id;
            next_id += 1;
            let _ = writeln!(extra, "{s} sort bitvec 1");
            s
        }
    };
    let z1 = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{z1} zero {sort1}");
    let o1 = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{o1} one {sort1}");

    let cval = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{cval} constd {state_sort} {state_val}");
    let eq = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{eq} eq {sort1} {state_id} {cval}");

    let final_cond = if let Some(post_rst) =
        emit_post_rst_gate(&mut extra, &mut next_id, sort1, z1, o1, skip_steps)
    {
        let g = next_id;
        next_id += 1;
        let _ = writeln!(extra, "{g} and {sort1} {post_rst} {eq}");
        g
    } else {
        eq
    };
    let bad = next_id;
    let _ = writeln!(extra, "{bad} bad {final_cond} {}", sanitize_sym(target_sym));

    let mut full = String::with_capacity(base_btor.len() + extra.len());
    full.push_str(base_btor);
    full.push_str(&extra);
    full
}

#[allow(clippy::too_many_arguments)]
fn build_fsm_trans_btor(
    base_btor: &str,
    m: &Model,
    state_id: u32,
    state_sort: u32,
    from_val: u64,
    to_val: u64,
    skip_steps: u32,
    target_sym: &str,
) -> String {
    let mut next_id = m.last_id().unwrap_or(0) + 1;
    let mut extra = String::new();
    let sort1 = match find_bv1_sort(m) {
        Some(s) => s,
        None => {
            let s = next_id;
            next_id += 1;
            let _ = writeln!(extra, "{s} sort bitvec 1");
            s
        }
    };
    let z1 = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{z1} zero {sort1}");
    let o1 = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{o1} one {sort1}");

    let post_rst =
        emit_post_rst_gate(&mut extra, &mut next_id, sort1, z1, o1, skip_steps).unwrap_or(o1);

    // Track 1-cycle previous state and post-reset validity so constraints hold at both cycles.
    let z_st = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{z_st} zero {state_sort}");
    let prev_st = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{prev_st} state {state_sort} _cov_fsm_prev_st");
    let prev_st_ini = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{prev_st_ini} init {state_sort} {prev_st} {z_st}");
    let prev_st_nxt = next_id;
    next_id += 1;
    let _ = writeln!(
        extra,
        "{prev_st_nxt} next {state_sort} {prev_st} {state_id}"
    );

    let prev_v = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{prev_v} state {sort1} _cov_fsm_prev_valid");
    let prev_v_ini = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{prev_v_ini} init {sort1} {prev_v} {z1}");
    let prev_v_nxt = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{prev_v_nxt} next {sort1} {prev_v} {post_rst}");

    let c_from = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{c_from} constd {state_sort} {from_val}");
    let c_to = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{c_to} constd {state_sort} {to_val}");

    let eq_from = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{eq_from} eq {sort1} {prev_st} {c_from}");
    let eq_to = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{eq_to} eq {sort1} {state_id} {c_to}");
    let arc = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{arc} and {sort1} {eq_from} {eq_to}");
    let valid = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{valid} and {sort1} {prev_v} {post_rst}");
    let final_cond = next_id;
    next_id += 1;
    let _ = writeln!(extra, "{final_cond} and {sort1} {valid} {arc}");
    let bad = next_id;
    let _ = writeln!(extra, "{bad} bad {final_cond} {}", sanitize_sym(target_sym));

    let mut full = String::with_capacity(base_btor.len() + extra.len());
    full.push_str(base_btor);
    full.push_str(&extra);
    full
}

fn collect_fsm_constants(m: &Model, state_id: u32, width: u32) -> (BTreeSet<u64>, bool) {
    let mut vals = BTreeSet::new();
    let mut compared_to_const = false;
    let max_val = if width >= 64 {
        u64::MAX
    } else {
        (1u64 << width) - 1
    };
    for l in m.lines() {
        match l.op {
            Op::Init if l.args.first().map(|a| a.unsigned_abs() as u32) == Some(state_id) => {
                if let Some(&arg) = l.args.get(1) {
                    if let Some(v) = const_u64(m, arg.unsigned_abs() as u32) {
                        vals.insert(v & max_val);
                    }
                }
            }
            Op::Eq | Op::Neq if l.args.len() == 2 => {
                let a0 = l.args[0].unsigned_abs() as u32;
                let a1 = l.args[1].unsigned_abs() as u32;
                if a0 == state_id {
                    if let Some(v) = const_u64(m, a1) {
                        vals.insert(v & max_val);
                        compared_to_const = true;
                    }
                } else if a1 == state_id {
                    if let Some(v) = const_u64(m, a0) {
                        vals.insert(v & max_val);
                        compared_to_const = true;
                    }
                }
            }
            _ => {}
        }
    }
    // Also collect constant leaves inside `Next(state_id, ...)` cone of the same width.
    let mut todo: Vec<u32> = m
        .lines()
        .filter(|l| {
            l.op == Op::Next && l.args.first().map(|a| a.unsigned_abs() as u32) == Some(state_id)
        })
        .filter_map(|l| l.args.get(1).map(|a| a.unsigned_abs() as u32))
        .collect();
    let mut seen = HashSet::new();
    while let Some(nid) = todo.pop() {
        if !seen.insert(nid) {
            continue;
        }
        let Some(l) = m.line(nid) else { continue };
        if l.sort.and_then(|s| m.width(s)) == Some(width) {
            if let Some(v) = const_u64(m, nid) {
                vals.insert(v & max_val);
                continue;
            }
        }
        if matches!(l.op, Op::Ite) && l.args.len() == 3 {
            todo.push(l.args[1].unsigned_abs() as u32);
            todo.push(l.args[2].unsigned_abs() as u32);
        }
    }
    (vals, compared_to_const)
}

#[allow(clippy::too_many_arguments)]
fn measure_fsm_unr(
    s: &Session,
    task: &str,
    safety_engines: &[std::sync::Arc<dyn informal_engine::Engine>],
    base_btor: &str,
    m: &Model,
    clock_names: &HashSet<String>,
    skip_steps: u32,
    active_assumes: &[String],
    abstractions: &[String],
    timeout: Duration,
    seq: &mut usize,
    formal_checks_run: &mut usize,
    sim_skipped: &mut usize,
) -> Result<Vec<CovItem>, String> {
    let mut out = Vec::new();

    for l in m.lines() {
        if l.op != Op::State {
            continue;
        }
        let Some(sym) = l.symbol.as_deref() else {
            continue;
        };
        if is_internal_sym(sym, clock_names) {
            continue;
        }
        let Some(srt) = l.sort else { continue };
        let Some(w) = m.width(srt) else { continue };

        let lower = sym.to_ascii_lowercase();
        let named_fsm = lower.contains("state") || lower.contains("fsm");
        let (const_vals, compared_to_const) = collect_fsm_constants(m, l.id, w);

        let is_candidate =
            (named_fsm && (1..=8).contains(&w)) || ((2..=4).contains(&w) && compared_to_const);
        if !is_candidate {
            continue;
        }

        let candidate_states: Vec<u64> = if w <= 4 {
            (0..(1u64 << w)).collect()
        } else {
            let mut set = const_vals.clone();
            set.insert(0);
            set.into_iter().take(16).collect()
        };

        let mut reachable_states: Vec<u64> = Vec::new();
        for &val in &candidate_states {
            let item_name = format!("{}._cov_fsm_state_{val}", sanitize_sym(sym));
            let isolated =
                build_fsm_state_btor(base_btor, m, l.id, srt, val, skip_steps, &item_name);
            let v = solve_single_obligation(
                s,
                safety_engines,
                &isolated,
                &item_name,
                CovModel::Fsm,
                None,
                None,
                active_assumes,
                abstractions,
                timeout,
                formal_checks_run,
                sim_skipped,
            )?;
            if v.status == CovStatus::Covered {
                reachable_states.push(val);
            }
            out.push(CovItem {
                id: format!("COV_{seq:04}"),
                task: task.to_string(),
                model: CovModel::Fsm,
                name: item_name,
                status: v.status,
                file: None,
                line: None,
                detail: format!("FSM state {sym} == {val}"),
                provenance: v.provenance,
                unr_kind: v.unr_kind,
                sim_hits: v.sim_hits,
                assume_core: v.assume_core,
                abstractions_used: v.abstractions_used,
                fec_hint: None,
            });
            *seq += 1;
        }

        // Check transition arcs among reachable states (and referenced targets for small FSMs).
        let to_targets: Vec<u64> = if candidate_states.len() <= 4 {
            candidate_states.clone()
        } else {
            let mut ts: BTreeSet<u64> = reachable_states.iter().copied().collect();
            ts.extend(const_vals.iter().copied());
            ts.into_iter().collect()
        };
        let mut trans_checked = 0usize;
        'trans: for &from_val in &reachable_states {
            for &to_val in &to_targets {
                if trans_checked >= MAX_FSM_TRANSITIONS_PER_REG {
                    break 'trans;
                }
                trans_checked += 1;
                let item_name = format!(
                    "{}._cov_fsm_trans_{from_val}_to_{to_val}",
                    sanitize_sym(sym)
                );
                let isolated = build_fsm_trans_btor(
                    base_btor, m, l.id, srt, from_val, to_val, skip_steps, &item_name,
                );
                let v = solve_single_obligation(
                    s,
                    safety_engines,
                    &isolated,
                    &item_name,
                    CovModel::Fsm,
                    None,
                    None,
                    active_assumes,
                    abstractions,
                    timeout,
                    formal_checks_run,
                    sim_skipped,
                )?;
                out.push(CovItem {
                    id: format!("COV_{seq:04}"),
                    task: task.to_string(),
                    model: CovModel::Fsm,
                    name: item_name,
                    status: v.status,
                    file: None,
                    line: None,
                    detail: format!("FSM transition {sym}: {from_val} -> {to_val}"),
                    provenance: v.provenance,
                    unr_kind: v.unr_kind,
                    sim_hits: v.sim_hits,
                    assume_core: v.assume_core,
                    abstractions_used: v.abstractions_used,
                    fec_hint: None,
                });
                *seq += 1;
            }
        }
    }

    Ok(out)
}

pub fn filter_items<'a>(
    cov: &'a CovState,
    models: Option<&[CovModel]>,
    tasks: Option<&[String]>,
    excludes: &[String],
) -> Vec<&'a CovItem> {
    cov.items
        .iter()
        .filter(|it| models.is_none_or(|ms| ms.contains(&it.model)))
        .filter(|it| tasks.is_none_or(|ts| ts.is_empty() || ts.contains(&it.task)))
        .filter(|it| !excludes.iter().any(|ex| it.status.matches_exclude(ex)))
        .collect()
}

pub fn format_report(
    cov: &CovState,
    models: Option<&[CovModel]>,
    tasks: Option<&[String]>,
    excludes: &[String],
    html: bool,
) -> String {
    let shown = filter_items(cov, models, tasks, excludes);
    if html {
        return format_html_report(&shown, &cov.waivers);
    }

    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<12} {:<8} {:<8} {:<10} {:<8} {:<8} {:<8}",
        "model", "total", "covered", "uncov/UNR", "waived", "undet", "score"
    );
    let _ = writeln!(out, "{}", "-".repeat(68));
    for &m in CovModel::ALL {
        if models.is_some_and(|ms| !ms.contains(&m)) {
            continue;
        }
        let group: Vec<&&CovItem> = shown.iter().filter(|it| it.model == m).collect();
        if group.is_empty() {
            continue;
        }
        let total = group.len();
        let covered = group
            .iter()
            .filter(|it| it.status == CovStatus::Covered)
            .count();
        let waived = group
            .iter()
            .filter(|it| it.status == CovStatus::Waived)
            .count();
        let bad = group
            .iter()
            .filter(|it| matches!(it.status, CovStatus::Uncovered | CovStatus::Unreachable))
            .count();
        let undet = group
            .iter()
            .filter(|it| it.status == CovStatus::Undetermined)
            .count();
        let denom = total.saturating_sub(waived);
        let pct = if denom == 0 {
            100.0
        } else {
            (covered as f64) * 100.0 / (denom as f64)
        };
        let _ = writeln!(
            out,
            "{:<12} {:<8} {:<8} {:<10} {:<8} {:<8} {:>6.1}%",
            m.as_str(),
            total,
            covered,
            bad,
            waived,
            undet,
            pct
        );
    }

    if !shown.is_empty() {
        let _ = writeln!(
            out,
            "\n{:<10} {:<11} {:<18} {:<32} detail",
            "id", "model", "status", "item"
        );
        for it in &shown {
            let loc = match (&it.file, it.line) {
                (Some(f), Some(l)) => {
                    let short = Path::new(f)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(f);
                    format!(" ({short}:{l})")
                }
                _ => String::new(),
            };
            let tag = match (it.unr_kind, it.provenance.as_deref()) {
                (Some(k), _) => format!(" [{}]", k.as_str()),
                (None, Some("sim_imported")) => " [sim_imported]".to_string(),
                _ => String::new(),
            };
            let _ = writeln!(
                out,
                "{:<10} {:<11} {:<18} {:<32} {}{}{}",
                it.id,
                it.model.as_str(),
                it.status.word(),
                it.name,
                it.detail,
                tag,
                loc
            );
        }
    }
    out
}

fn format_html_report(items: &[&CovItem], waivers: &[CovWaiver]) -> String {
    let mut html = String::from(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>InFormal Coverage Report</title>\
         <style>body{font-family:sans-serif;margin:24px}table{border-collapse:collapse;width:100%}\
         th,td{border:1px solid #ccc;padding:6px 10px;text-align:left}</style></head><body>\
         <h1>InFormal Formal Coverage &amp; UNR Report</h1><table>\
         <tr><th>ID</th><th>Task</th><th>Model</th><th>Status</th><th>UNR/Provenance</th><th>Item</th><th>Detail</th></tr>\n",
    );
    for it in items {
        let prov = it
            .unr_kind
            .map(|k| k.as_str())
            .or(it.provenance.as_deref())
            .unwrap_or("");
        let _ = writeln!(
            html,
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
            it.id,
            it.task,
            it.model.as_str(),
            it.status.word(),
            prov,
            it.name,
            it.detail
        );
    }
    let _ = writeln!(
        html,
        "</table><p>Active waivers: {}</p></body></html>",
        waivers.len()
    );
    html
}
