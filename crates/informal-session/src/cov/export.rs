//! UNR JSON export (`svfault.cov_mask/1`) and text/HTML coverage report formatting.

use super::{
    CovItem, CovModel, CovState, CovStatus, CovWaiver, UnrExportDoc, UnrExportEntry, UnrKind,
    COV_MASK_SCHEMA_VERSION,
};
use crate::session::Session;
use std::fmt::Write as _;
use std::path::Path;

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

/// Filters coverage items by optional model list, task list, and status exclusion keywords.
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

/// Formats a plain-text or HTML coverage report for the filtered items in `cov`.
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
