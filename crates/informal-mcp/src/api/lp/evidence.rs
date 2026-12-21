//! Low-power diagnostic evidence builders (PST witnesses, UPF/RTL source
//! snippets, `why_cex` JSON formatting, remediation hints, and hierarchical
//! signal-to-power-domain mapping) supporting [`super`].

use crate::diagnose;
use informal_fpv::lp::{self, LpStatus, LpViolation};
use informal_upf::{PowerDomainId, ResolvedPowerIntent};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

pub(super) fn build_pst_witness(
    v: &LpViolation,
    resolved: Option<&ResolvedPowerIntent>,
    pst_consistent: Option<bool>,
) -> Value {
    if let Some(ref w) = v.pst_witness {
        if let Ok(val) = serde_json::to_value(w) {
            return val;
        }
    }
    let mut supply_states = BTreeMap::new();
    if let Some(res) = resolved {
        for dom_name in [v.domain_src.as_deref(), v.domain_dst.as_deref()]
            .into_iter()
            .flatten()
        {
            if let Some(&pd_id) = res.domain_by_name.get(dom_name) {
                if let Some(ss_id) = res.primary_ss(pd_id) {
                    let ss_name = &res.intent.supply_sets[ss_id.0 as usize].name;
                    let state_names: Vec<&str> = res
                        .ss_states
                        .get(ss_id.0 as usize)
                        .map(|defs| defs.iter().map(|d| d.state_name.as_str()).collect())
                        .unwrap_or_default();
                    supply_states.insert(
                        ss_name.clone(),
                        if state_names.is_empty() {
                            "declared".to_string()
                        } else {
                            state_names.join("|")
                        },
                    );
                }
            }
        }
    }
    json!({
        "supply_states": supply_states,
        "pst_consistent": pst_consistent,
        "domain_src": v.domain_src,
        "domain_dst": v.domain_dst,
    })
}

pub(super) fn build_upf_evidence(
    v: &LpViolation,
    resolved: Option<&ResolvedPowerIntent>,
    upf_files: &[lp::LpLoadSpec],
    ctx_lines: usize,
) -> (Option<Value>, Option<Value>) {
    let loc_opt = v.upf_loc.clone().or_else(|| {
        let res = resolved?;
        for dom_name in [v.domain_src.as_deref(), v.domain_dst.as_deref()]
            .into_iter()
            .flatten()
        {
            if let Some(&pd_id) = res.domain_by_name.get(dom_name) {
                if let Some(ref l) = res.intent.domains[pd_id.0 as usize].loc {
                    return Some(l.clone());
                }
            }
        }
        upf_files.first().map(|f| informal_upf::UpfLoc {
            file: f.path.display().to_string(),
            line: 1,
        })
    });
    match loc_opt {
        Some(loc) => {
            let snippet = diagnose::read_snippet(&loc.file, loc.line as usize, ctx_lines);
            (Some(json!({"file": loc.file, "line": loc.line})), snippet)
        }
        None => (None, None),
    }
}

pub(super) fn build_rtl_crossing_path(v: &LpViolation) -> Value {
    let summary = match (&v.domain_src, &v.domain_dst) {
        (Some(src), Some(dst)) => format!(
            "{src} -> {dst} via `{}` ({}b, {} raw crossing(s))",
            v.signal, v.width_bits, v.raw_crossings
        ),
        (Some(src), None) => format!("{src}: `{}` ({}b)", v.signal, v.width_bits),
        _ => format!("`{}` ({}b)", v.signal, v.width_bits),
    };
    json!({
        "signal": v.signal,
        "domain_src": v.domain_src,
        "domain_dst": v.domain_dst,
        "width_bits": v.width_bits,
        "raw_crossings": v.raw_crossings,
        "rtl_loc": v.rtl_loc,
        "summary": summary,
    })
}

pub(super) fn build_driver_snippets(
    v: &LpViolation,
    sv_req: &informal_svlang::Request,
    ctx_lines: usize,
) -> Vec<Value> {
    let mut snippets = Vec::new();
    if let Some(ref rl) = v.rtl_loc {
        if let Some((file, line_str)) = rl.rsplit_once(':') {
            if let Ok(line) = line_str.parse::<usize>() {
                if let Some(sn) = diagnose::read_snippet(file, line, ctx_lines) {
                    snippets.push(json!({
                        "signal": v.signal,
                        "role": "crossing_location",
                        "file": file,
                        "line": line,
                        "snippet": sn["snippet"],
                    }));
                }
            }
        }
    }
    let clean_sig = v
        .signal
        .split('[')
        .next()
        .unwrap_or(&v.signal)
        .trim_start_matches('/')
        .replace('/', ".");
    if !clean_sig.is_empty() && !sv_req.files.is_empty() {
        if let Ok(nav) = informal_svlang::assist::navigate_signal(sv_req, &clean_sig) {
            let refs = if !nav.drivers.is_empty() {
                &nav.drivers
            } else {
                &nav.declarations
            };
            for r in refs.iter().take(2) {
                let sn = diagnose::read_snippet(&r.file, r.line as usize, ctx_lines)
                    .map(|val| val["snippet"].clone())
                    .unwrap_or_else(|| json!(r.snippet));
                snippets.push(json!({
                    "signal": clean_sig,
                    "role": r.role,
                    "kind": r.kind,
                    "file": r.file,
                    "line": r.line,
                    "snippet": sn,
                }));
            }
        }
    }
    snippets
}

pub(super) fn why_cex_to_json(rep: &informal_fpv::why_cex::WhyCexReport) -> Value {
    let events: Vec<Value> = rep
        .events
        .iter()
        .map(|ev| {
            let mut o = Map::new();
            o.insert("frame".into(), json!(ev.frame));
            o.insert("signal".into(), json!(ev.signal));
            o.insert("kind".into(), json!(ev.kind));
            o.insert("width".into(), json!(ev.width));
            o.insert("value".into(), json!(ev.value));
            if let Some(prev) = &ev.prev_value {
                o.insert("prev_value".into(), json!(prev));
            }
            if let Some(mc) = &ev.macro_call {
                o.insert("macro_call".into(), json!(mc));
            }
            o.insert("reason".into(), json!(ev.reason));
            Value::Object(o)
        })
        .collect();
    let mut out = json!({
        "property": rep.property,
        "status": rep.status,
        "failure_frame": rep.failure_frame,
        "total_frames": rep.total_frames,
        "static_cone_signals": rep.static_cone_signals,
        "active_slice_signals": rep.active_slice_signals,
        "active_signals": rep.active_signals,
        "events": events,
    });
    if let Some(src) = &rep.source {
        out["source"] = json!(src);
    }
    if let Some(sp) = &rep.span {
        out["span"] = json!(sp);
    }
    if let Some(mc) = &rep.macro_call {
        out["macro_call"] = json!(mc);
    }
    out
}

pub(super) fn build_lp_remediation_hint(v: &LpViolation) -> String {
    let crossing = match (&v.domain_src, &v.domain_dst) {
        (Some(s), Some(d)) => format!("{s} -> {d}"),
        (Some(s), None) => s.clone(),
        _ => "design".to_string(),
    };
    let base = if v.rule_id.starts_with("ISO_MISSING") {
        format!(
            "Add a UPF `set_isolation` strategy covering `{}` across `{crossing}` (with an always-on `-isolation_supply_set` and active clamp value), or run `check_lp(prove_waivers=true)` if downstream RTL provably masks corruption.",
            v.signal
        )
    } else if v.rule_id.starts_with("ISO_") {
        format!(
            "Check the UPF `set_isolation` supply, clamp value, control polarity, and `-location` on `{}` ({crossing}): {}",
            v.signal, v.message
        )
    } else if v.rule_id.starts_with("LS_") {
        format!(
            "Add or correct the UPF `set_level_shifter` strategy (direction/voltage range/supply) on `{}` ({crossing}).",
            v.signal
        )
    } else if v.rule_id.starts_with("RET_") {
        format!(
            "Verify UPF `set_retention` backup supply, save/restore control signals, and polarity on `{}` ({crossing}).",
            v.signal
        )
    } else if v.rule_id.starts_with("PG_") {
        format!(
            "Fix PG pin net hookup or switch-chain connectivity on `{}` ({crossing}): {}",
            v.signal, v.message
        )
    } else {
        format!(
            "Resolve {} ({}, {}) on `{}`: {}",
            v.rule_id,
            v.severity.word(),
            v.status.word(),
            v.signal,
            v.message
        )
    };
    match v.status {
        LpStatus::FormalCex => format!(
            "{base} Formal 2-copy corruption analysis produced a real counterexample (`why_cex` attached); a manual waiver is unsafe."
        ),
        LpStatus::FormallyWaived => format!(
            "{base} Note: formally certified as masked (`formally_waived`)."
        ),
        LpStatus::Waived => format!(
            "{base} Note: currently manually waived; verify whether `allow_manual_lp_waivers` permits this in signoff."
        ),
        LpStatus::Open => base,
    }
}

pub(super) fn resolve_top_domain_id(resolved: &ResolvedPowerIntent) -> Option<PowerDomainId> {
    let mut best: Option<(u8, PowerDomainId)> = None;
    for pd in &resolved.intent.domains {
        let excludes_root = pd
            .exclude_elements
            .iter()
            .any(|e| e == "/" || (pd.scope.is_empty() && e == "."));
        if excludes_root {
            continue;
        }
        let claims_root = (pd.scope.is_empty() && pd.elements.iter().any(|e| e == "."))
            || pd.elements.iter().any(|e| e == "/");
        let rank = if pd.is_top && !pd.include_scope {
            4
        } else if claims_root {
            3
        } else if pd.is_top || (pd.include_scope && pd.scope.is_empty()) {
            2
        } else if pd.scope.is_empty() && pd.elements.is_empty() {
            1
        } else {
            0
        };
        if rank > 0 && best.is_none_or(|(r, _)| rank > r) {
            best = Some((rank, pd.id));
        }
    }
    best.map(|(_, id)| id)
}

pub(super) fn domain_for_signal(
    sig: &str,
    top: Option<&str>,
    resolved: &ResolvedPowerIntent,
    top_dom: Option<PowerDomainId>,
) -> Option<String> {
    if sig.starts_with("lp.pd.") {
        return sig.split('.').nth(2).map(String::from);
    }
    if sig.starts_with("informal.") {
        return top_dom.map(|id| resolved.intent.domains[id.0 as usize].name.clone());
    }
    let rel = top
        .and_then(|t| sig.strip_prefix(&format!("{t}.")))
        .unwrap_or(sig);
    let parts: Vec<&str> = rel.split('.').collect();
    if parts.len() >= 2 {
        // Walk from deepest instance prefix up to top-level child instance.
        for end in (1..parts.len()).rev() {
            let inst_slash = parts[..end].join("/");
            if let Some(&pd_id) = resolved.instance_domain.get(&inst_slash) {
                return Some(resolved.intent.domains[pd_id.0 as usize].name.clone());
            }
            let inst_dot = parts[..end].join(".");
            if let Some(&pd_id) = resolved.instance_domain.get(&inst_dot) {
                return Some(resolved.intent.domains[pd_id.0 as usize].name.clone());
            }
            for pd in &resolved.intent.domains {
                if pd.elements.iter().any(|e| {
                    let norm = e.trim_start_matches('/');
                    norm == inst_slash || norm == inst_dot
                }) {
                    return Some(pd.name.clone());
                }
            }
        }
    }
    top_dom.map(|id| resolved.intent.domains[id.0 as usize].name.clone())
}
