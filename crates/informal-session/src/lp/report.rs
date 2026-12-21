//! Summary, verbose text, and JSON signoff report formatting for `report_lp`.

use std::collections::BTreeMap;

use serde::Serialize;

use super::{LpBenchStats, LpSeverity, LpState, LpStatus, LpViolation, LpWaiver};

/// Filter criteria for selecting low-power violations in `report_lp`.
#[derive(Debug, Clone, Default)]
pub struct ReportFilter<'a> {
    /// Optional glob matched against violation rule IDs.
    pub rule_glob: Option<&'a str>,
    /// Optional exact violation status filter.
    pub status: Option<LpStatus>,
    /// Optional stage name filter (`"upf"`, `"rtl"`, `"netlist"`, `"pg"`, `"formal"`).
    pub stage: Option<&'a str>,
}

impl<'a> ReportFilter<'a> {
    /// Returns true if violation `v` satisfies every active filter criterion.
    pub fn matches(&self, v: &LpViolation) -> bool {
        if let Some(pat) = self.rule_glob {
            if !informal_upf::glob(pat, &v.rule_id) {
                return false;
            }
        }
        if let Some(st) = self.status {
            if v.status != st {
                return false;
            }
        }
        if let Some(stg) = self.stage {
            if v.stage != stg {
                return false;
            }
        }
        true
    }
}

/// Per-rule violation breakdown in [`LpReportSummary`].
#[derive(Debug, Serialize)]
pub struct LpRuleCount {
    /// Rule identifier.
    pub rule_id: String,
    /// Verification stage of the rule.
    pub stage: String,
    /// Rule severity.
    pub severity: LpSeverity,
    /// Count of open violations.
    pub open: usize,
    /// Count of manually waived violations.
    pub waived: usize,
    /// Count of formally certified auto-waived violations.
    pub formally_waived: usize,
    /// Count of formal counterexample violations.
    pub cex: usize,
}

/// Aggregate low-power signoff counts across filtered violations.
#[derive(Debug, Serialize)]
pub struct LpReportSummary {
    /// Total filtered violation count.
    pub total: usize,
    /// Count of error-severity violations.
    pub errors: usize,
    /// Count of warning-severity violations.
    pub warnings: usize,
    /// Count of note-severity findings.
    pub notes: usize,
    /// Count of open violations.
    pub open: usize,
    /// Count of manually waived violations.
    pub waived: usize,
    /// Count of formally waived violations.
    pub formally_waived: usize,
    /// Count of formal counterexample violations.
    pub cex: usize,
    /// Per-rule violation counts sorted by rule ID.
    pub by_rule: Vec<LpRuleCount>,
}

/// Serializable JSON payload emitted by [`format_json`].
#[derive(Debug, Serialize)]
pub struct LpReportJson<'a> {
    /// JSON schema identifier string.
    pub schema: &'static str,
    /// Verification stages that have run in the session.
    pub stages_run: &'a [String],
    /// Aggregate summary counts.
    pub summary: LpReportSummary,
    /// Optional performance benchmark statistics.
    pub stats: Option<&'a LpBenchStats>,
    /// Filtered violation records.
    pub violations: Vec<&'a LpViolation>,
    /// Active waiver entries.
    pub waivers: &'a [LpWaiver],
}

/// Returns all violations in `lp` matching `filter`.
pub fn filtered_violations<'a>(lp: &'a LpState, filter: &ReportFilter<'_>) -> Vec<&'a LpViolation> {
    lp.violations.iter().filter(|v| filter.matches(v)).collect()
}

/// Aggregates severity, status, and per-rule counts across `violations`.
pub fn build_summary(violations: &[&LpViolation]) -> LpReportSummary {
    let mut by_rule_map: BTreeMap<String, LpRuleCount> = BTreeMap::new();
    let (mut errors, mut warnings, mut notes) = (0, 0, 0);
    let (mut open, mut waived, mut formally_waived, mut cex) = (0, 0, 0, 0);

    for &v in violations {
        match v.severity {
            LpSeverity::Error => errors += 1,
            LpSeverity::Warning => warnings += 1,
            LpSeverity::Note => notes += 1,
        }
        match v.status {
            LpStatus::Open => open += 1,
            LpStatus::Waived => waived += 1,
            LpStatus::FormallyWaived => formally_waived += 1,
            LpStatus::FormalCex => cex += 1,
        }
        let entry = by_rule_map
            .entry(v.rule_id.clone())
            .or_insert_with(|| LpRuleCount {
                rule_id: v.rule_id.clone(),
                stage: v.stage.clone(),
                severity: v.severity,
                open: 0,
                waived: 0,
                formally_waived: 0,
                cex: 0,
            });
        match v.status {
            LpStatus::Open => entry.open += 1,
            LpStatus::Waived => entry.waived += 1,
            LpStatus::FormallyWaived => entry.formally_waived += 1,
            LpStatus::FormalCex => entry.cex += 1,
        }
    }

    LpReportSummary {
        total: violations.len(),
        errors,
        warnings,
        notes,
        open,
        waived,
        formally_waived,
        cex,
        by_rule: by_rule_map.into_values().collect(),
    }
}

/// Formats a concise per-rule summary table of low-power findings.
pub fn format_summary(lp: &LpState, filter: &ReportFilter<'_>) -> String {
    let list = filtered_violations(lp, filter);
    let sum = build_summary(&list);
    let mut out = String::new();
    out.push_str(&format!(
        "LP Signoff Summary (stages: {}): {} total ({} open, {} waived, {} formally_waived, {} cex; {} errors, {} warnings, {} notes)\n",
        if lp.stages_run.is_empty() {
            "none".to_string()
        } else {
            lp.stages_run.join(",")
        },
        sum.total,
        sum.open,
        sum.waived,
        sum.formally_waived,
        sum.cex,
        sum.errors,
        sum.warnings,
        sum.notes,
    ));
    if let Some(st) = &lp.last_stats {
        if st.raw_crossings > 0 || st.grouped_crossings > 0 {
            out.push_str(&format!(
                "  CrossingGroups: {} raw -> {} grouped ({:.2}x compression); Stage1 {:.2}ms, Stage2 {:.2}ms, StructGraph {:.2}ms, PstSat {:.2}ms ({} vars, {} clauses)\n",
                st.raw_crossings,
                st.grouped_crossings,
                st.compression_ratio,
                st.stage1_ms,
                st.stage2_ms,
                st.struct_graph_build_ms,
                st.pst_sat_build_ms,
                st.cnf_vars,
                st.cnf_clauses,
            ));
        }
    }
    if !sum.by_rule.is_empty() {
        out.push_str(
            "  Rule                        Stage    Severity  Open  Waived  FmlWaived  CEX\n",
        );
        out.push_str(
            "  --------------------------  -------  --------  ----  ------  ---------  ---\n",
        );
        for r in &sum.by_rule {
            out.push_str(&format!(
                "  {:<26}  {:<7}  {:<8}  {:>4}  {:>6}  {:>9}  {:>3}\n",
                r.rule_id,
                r.stage,
                r.severity.word(),
                r.open,
                r.waived,
                r.formally_waived,
                r.cex
            ));
        }
    }
    out
}

/// Formats a detailed per-violation report of low-power findings.
pub fn format_verbose(lp: &LpState, filter: &ReportFilter<'_>) -> String {
    let mut out = format_summary(lp, filter);
    let list = filtered_violations(lp, filter);
    if list.is_empty() {
        out.push_str("  (no violations matching filter)\n");
        return out;
    }
    out.push('\n');
    for v in list {
        let crossing = match (&v.domain_src, &v.domain_dst) {
            (Some(s), Some(d)) => format!("{s} -> {d}"),
            (Some(s), None) => s.clone(),
            _ => "-".to_string(),
        };
        out.push_str(&format!(
            "[{}] {} ({}, {}, {}) crossing={} signal={} ({}b, {} raw)\n    {}\n",
            v.id,
            v.rule_id,
            v.severity.word(),
            v.stage,
            v.status.word(),
            crossing,
            v.signal,
            v.width_bits,
            v.raw_crossings,
            v.message,
        ));
        if let Some(ref ul) = v.upf_loc {
            out.push_str(&format!("    upf_loc: {}:{}\n", ul.file, ul.line));
        }
        if let Some(ref rl) = v.rtl_loc {
            out.push_str(&format!("    rtl_loc: {rl}\n"));
        }
        if let Some(ref w) = v.pst_witness {
            let states: Vec<String> = w
                .supply_states
                .iter()
                .map(|(k, val)| format!("{k}={val}"))
                .collect();
            out.push_str(&format!("    pst_witness: {{{}}}\n", states.join(", ")));
        }
        if let Some(wid) = v.waiver_id {
            out.push_str(&format!("    waiver_id: {wid}\n"));
        }
    }
    out
}

/// Formats the filtered low-power report as pretty-printed JSON.
pub fn format_json(lp: &LpState, filter: &ReportFilter<'_>) -> Result<String, String> {
    let list = filtered_violations(lp, filter);
    let summary = build_summary(&list);
    let payload = LpReportJson {
        schema: "informal.lp/1",
        stages_run: &lp.stages_run,
        summary,
        stats: lp.last_stats.as_ref(),
        violations: list,
        waivers: &lp.waivers,
    };
    serde_json::to_string_pretty(&payload).map_err(|e| format!("report_lp: {e}"))
}
