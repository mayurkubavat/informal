//! Simulation coverage importers (`svfault.cov_mask/1`, LCOV `.info`, Verilator `.dat`, hit lists).

use super::{CovModel, ImportedCovHit};
use crate::session::{glob, Session};
use std::path::Path;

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

pub(super) fn match_imported_hit(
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
