//! Low-power IEEE 1801 UPF/CPF verification MCP tool handlers (`load_upf`,
//! `check_lp`, and read-only `lp_diagnose`) and schematic power-domain tagging.
//!
//! Mutating LP tools (`load_upf`, `check_lp`) require [`Mode::Auto`] and reject
//! both [`Mode::ReadOnly`] and [`Mode::Propose`] so power-intent mutations
//! never bypass review mode.

mod evidence;

use super::{
    err, opt_bool, opt_f64, opt_str, opt_u64, req_str, strings, wrong, Api, ApiError, Mode, Reply,
};
use crate::cone;
use evidence::{
    build_driver_snippets, build_lp_remediation_hint, build_pst_witness, build_rtl_crossing_path,
    build_upf_evidence, domain_for_signal, resolve_top_domain_id, why_cex_to_json,
};
use informal_fpv::lp::{self, CheckLpOpts, LpStage, LpStatus, LpViolation};
use informal_fpv::{Session, Status};
use informal_upf::{DiagSeverity, ResolvedPowerIntent, UpfVersion, DEFAULT_VOLTAGE_TOL_UV};
use serde_json::{json, Value};

impl Api {
    fn require_auto_lp(&self, tool: &str) -> Result<(), ApiError> {
        self.changing()?;
        if self.opts.mode == Mode::Propose {
            return Err(err(
                "mode",
                format!(
                    "in propose mode `{tool}` cannot mutate the session directly: propose it via `tcl_eval` with a rationale or run in `auto` mode"
                ),
            )
            .with_tool("tcl_eval")
            .with_hint(
                "Queue low-power commands through `tcl_eval` with a `rationale` in propose mode, or start the server in `auto` mode.",
            ));
        }
        Ok(())
    }

    pub(in crate::api) fn load_upf(&self, args: &Value, long: bool) -> Reply {
        self.require_auto_lp("load_upf")?;
        let file = req_str(args, "file")?;
        let path = self.below_root(&file)?;
        let scope = opt_str(args, "scope")?;
        let format = opt_str(args, "format")?;
        let cpf_flag = opt_bool(args, "cpf")?.unwrap_or(false);
        let is_cpf = match format.as_deref() {
            Some("cpf") => true,
            Some("upf") => false,
            Some(other) => return Err(wrong("format", &format!("upf or cpf (got {other})"))),
            None => {
                cpf_flag
                    || path
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("cpf"))
            }
        };
        let version = match opt_str(args, "version")? {
            Some(v) => {
                let parsed = if is_cpf {
                    UpfVersion::parse_cpf(&v)
                } else {
                    UpfVersion::parse_upf(&v)
                };
                Some(parsed.map_err(|e| err("arguments", e))?)
            }
            None => None,
        };
        let liberty_raw = strings(args, "liberty")?;
        let mut liberty_paths = Vec::with_capacity(liberty_raw.len());
        for lf in &liberty_raw {
            liberty_paths.push(self.below_root(lf)?);
        }

        self.on_shell(long, move |sh| {
            let mut s = sh.session.borrow_mut();
            if !liberty_paths.is_empty() {
                lp::read_liberty(&mut s, &liberty_paths).map_err(|e| err("rejected", e))?;
            }
            lp::load_upf(&mut s, &path, scope.as_deref(), version, is_cpf)
                .map_err(|e| err("rejected", e))?;

            let Some(ref resolved) = s.lp.resolved else {
                return Err(err(
                    "internal",
                    "load_upf succeeded without resolved intent",
                ));
            };
            Ok(build_upf_reply(&s, resolved, &path))
        })?
    }

    pub(in crate::api) fn check_lp(&self, args: &Value, long: bool) -> Reply {
        self.require_auto_lp("check_lp")?;
        let stage = match opt_str(args, "stage")? {
            Some(st) => LpStage::parse(&st).map_err(|e| err("arguments", e))?,
            None => LpStage::All,
        };
        let prove_corruption = opt_bool(args, "prove_corruption")?.unwrap_or(false);
        let prove_waivers = opt_bool(args, "prove_waivers")?.unwrap_or(false);
        let sec = opt_bool(args, "sec")?.unwrap_or(false);
        let lec = opt_bool(args, "lec")?.unwrap_or(false);
        let tol_uv = match opt_f64(args, "tol_mv")? {
            Some(mv) if mv.is_finite() && mv >= 0.0 => (mv * 1000.0).round() as i64,
            Some(_) => return Err(wrong("tol_mv", "a non-negative finite number")),
            None => DEFAULT_VOLTAGE_TOL_UV,
        };
        let opts = CheckLpOpts {
            stage,
            tol_uv,
            prove_corruption,
            prove_waivers,
            sec,
            lec,
        };

        self.on_shell(long, move |sh| {
            let mut s = sh.session.borrow_mut();
            lp::check_lp(&mut s, &opts).map_err(|e| err("rejected", e))?;
            let list = lp::report::filtered_violations(&s.lp, &lp::report::ReportFilter::default());
            let summary = lp::report::build_summary(&list);
            Ok(json!({
                "schema": "informal.lp/1",
                "stages_run": s.lp.stages_run,
                "pst_consistent": s.lp.pst_consistent,
                "summary": summary,
                "stats": s.lp.last_stats,
                "violations": s.lp.violations,
                "waivers": s.lp.waivers,
            }))
        })?
    }

    pub(in crate::api) fn lp_diagnose(&self, args: &Value) -> Reply {
        let id_selector = parse_id_selector(args)?;
        let violation_alias = opt_str(args, "violation")?;
        let rule_filter = opt_str(args, "rule")?;
        let signal_filter = opt_str(args, "signal")?;
        let ctx_lines = opt_u64(args, "source_context_lines")?.unwrap_or(4).min(12) as usize;
        let max_events = opt_u64(args, "max_events")?.unwrap_or(24).min(64) as usize;

        if id_selector.is_none()
            && violation_alias.is_none()
            && rule_filter.is_none()
            && signal_filter.is_none()
        {
            return Err(err(
                "arguments",
                "give `id` (or `violation` / `rule` / `signal`) to select a violation",
            )
            .with_tool("check_lp")
            .with_hint("Run `check_lp` first and pass one violation's `id` to `lp_diagnose`."));
        }

        let (v, resolved_opt, pst_consistent, upf_files, why_opt, sv_req) =
            self.on_shell(false, move |sh| {
                let s = sh.session.borrow();
                let found = select_violation(
                    &s.lp.violations,
                    id_selector.as_ref(),
                    violation_alias.as_deref(),
                    rule_filter.as_deref(),
                    signal_filter.as_deref(),
                )?;

                let why_prop = found.formal_prop.clone().or_else(|| {
                    if found.status == LpStatus::FormalCex {
                        s.props
                            .iter()
                            .find(|p| {
                                p.task == lp::formal::aag::LOW_POWER_TASK
                                    && matches!(p.status, Status::Cex { .. })
                                    && p.trace.is_some()
                            })
                            .map(|p| p.name.clone())
                    } else {
                        None
                    }
                });
                let why_opt = why_prop.and_then(|pname| {
                    informal_fpv::why_cex::slice_property_cex(&s, &pname, max_events).ok()
                });
                let sv_req = informal_svlang::Request {
                    files: s.design.files.clone(),
                    defines: s.design.defines.clone(),
                    incdirs: s.design.incdirs.clone(),
                    top: s.design.top.clone(),
                    params: s.design.params.clone(),
                    black_box_modules: s.design.bbox.clone(),
                    ..Default::default()
                };
                Ok((
                    found.clone(),
                    s.lp.resolved.clone(),
                    s.lp.pst_consistent,
                    s.lp.upf_files.clone(),
                    why_opt,
                    sv_req,
                ))
            })??;

        let pst_witness = build_pst_witness(&v, resolved_opt.as_ref(), pst_consistent);
        let (upf_loc, upf_snippet) =
            build_upf_evidence(&v, resolved_opt.as_ref(), &upf_files, ctx_lines);
        let rtl_crossing_path = build_rtl_crossing_path(&v);
        let driver_snippets = build_driver_snippets(&v, &sv_req, ctx_lines);
        let why_cex_val = why_opt.as_ref().map(why_cex_to_json);
        let hint = build_lp_remediation_hint(&v);

        Ok(json!({
            "schema": "informal.lp_diagnose/1",
            "violation": v,
            "pst_witness": pst_witness,
            "upf_loc": upf_loc,
            "upf_snippet": upf_snippet,
            "rtl_loc": v.rtl_loc,
            "rtl_crossing_path": rtl_crossing_path,
            "driver_snippets": driver_snippets,
            "why_cex": why_cex_val,
            "hint": hint,
        }))
    }
}

#[derive(Debug, Clone)]
enum IdSelector {
    Num(usize),
    Text(String),
}

fn parse_id_selector(args: &Value) -> Result<Option<IdSelector>, ApiError> {
    match args.get("id") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(num)) => num
            .as_u64()
            .map(|n| Some(IdSelector::Num(n as usize)))
            .ok_or_else(|| wrong("id", "a positive integer or string violation ID")),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Err(wrong("id", "a non-empty violation ID"));
            }
            if let Ok(n) = trimmed.parse::<usize>() {
                return Ok(Some(IdSelector::Num(n)));
            }
            if let Some(rest) = trimmed
                .strip_prefix("LP-")
                .or_else(|| trimmed.strip_prefix("lp-"))
            {
                if let Ok(n) = rest.parse::<usize>() {
                    return Ok(Some(IdSelector::Num(n)));
                }
            }
            Ok(Some(IdSelector::Text(trimmed.to_string())))
        }
        Some(_) => Err(wrong("id", "an integer or string violation ID")),
    }
}

fn select_violation<'a>(
    violations: &'a [LpViolation],
    id_sel: Option<&IdSelector>,
    alias: Option<&str>,
    rule: Option<&str>,
    signal: Option<&str>,
) -> Result<&'a LpViolation, ApiError> {
    if let Some(sel) = id_sel {
        match sel {
            IdSelector::Num(num) => {
                if let Some(v) = violations.iter().find(|v| v.id == *num) {
                    return Ok(v);
                }
                return Err(err(
                    "not_found",
                    format!("no low-power violation with id `{num}`"),
                )
                .with_tool("check_lp")
                .with_hint("Run `check_lp` to list active low-power violation IDs."));
            }
            IdSelector::Text(txt) => {
                if let Some(v) = violations.iter().find(|v| {
                    v.rule_id.eq_ignore_ascii_case(txt)
                        || v.formal_prop.as_deref() == Some(txt.as_str())
                        || v.signal == *txt
                }) {
                    return Ok(v);
                }
                return Err(err(
                    "not_found",
                    format!("no low-power violation matching `{txt}`"),
                )
                .with_tool("check_lp")
                .with_hint("Run `check_lp` to inspect available violation IDs."));
            }
        }
    }
    if let Some(a) = alias {
        let trimmed = a.trim();
        let parsed_num = trimmed.parse::<usize>().ok().or_else(|| {
            trimmed
                .strip_prefix("LP-")
                .or_else(|| trimmed.strip_prefix("lp-"))
                .and_then(|r| r.parse::<usize>().ok())
        });
        if let Some(num) = parsed_num {
            if let Some(v) = violations.iter().find(|v| v.id == num) {
                return Ok(v);
            }
        }
        if let Some(v) = violations.iter().find(|v| {
            v.rule_id.eq_ignore_ascii_case(trimmed)
                || v.formal_prop.as_deref() == Some(trimmed)
                || v.signal == trimmed
        }) {
            return Ok(v);
        }
        return Err(err(
            "not_found",
            format!("no low-power violation matching `{trimmed}`"),
        )
        .with_tool("check_lp"));
    }
    let found = violations.iter().find(|v| {
        let rule_ok =
            rule.is_none_or(|r| v.rule_id.eq_ignore_ascii_case(r) || v.rule_id.contains(r));
        let sig_ok = signal.is_none_or(|sig| v.signal.contains(sig));
        rule_ok && sig_ok
    });
    found.ok_or_else(|| {
        err(
            "not_found",
            "no low-power violation matched the given filter",
        )
        .with_tool("check_lp")
    })
}

fn build_upf_reply(s: &Session, resolved: &ResolvedPowerIntent, path: &std::path::Path) -> Value {
    let intent = &resolved.intent;
    let domains: Vec<Value> = intent
        .domains
        .iter()
        .map(|pd| {
            let primary_ss = resolved
                .primary_ss(pd.id)
                .map(|ssid| intent.supply_sets[ssid.0 as usize].name.clone())
                .or_else(|| pd.primary_supply_set.clone());
            let inst_count = resolved
                .domain_instances
                .get(pd.id.0 as usize)
                .map_or(0, |set| set.len());
            json!({
                "name": pd.name,
                "scope": pd.scope,
                "is_top": pd.is_top,
                "primary_supply_set": primary_ss,
                "elements": pd.elements,
                "instance_count": inst_count,
            })
        })
        .collect();
    let supply_sets: Vec<Value> = intent
        .supply_sets
        .iter()
        .map(|ss| {
            let states: Vec<&str> = resolved
                .ss_states
                .get(ss.id.0 as usize)
                .map(|defs| defs.iter().map(|d| d.state_name.as_str()).collect())
                .unwrap_or_default();
            json!({
                "name": ss.name,
                "power_net": ss.power,
                "ground_net": ss.ground,
                "states": states,
            })
        })
        .collect();
    let supply_nets: Vec<Value> = intent
        .supply_nets
        .iter()
        .map(|sn| {
            json!({
                "name": sn.name,
                "scope": sn.scope,
                "ports": sn.connected_ports,
            })
        })
        .collect();
    let diagnostics: Vec<Value> = intent
        .diagnostics
        .iter()
        .map(|d| {
            let sev = match d.severity {
                DiagSeverity::Error => "error",
                DiagSeverity::Warning => "warning",
                DiagSeverity::Note => "note",
            };
            json!({
                "code": d.rule_id,
                "severity": sev,
                "message": d.message,
                "file": d.loc.as_ref().map(|l| l.file.as_str()),
                "line": d.loc.as_ref().map(|l| l.line),
            })
        })
        .collect();

    json!({
        "schema": "informal.upf/1",
        "file": path.display().to_string(),
        "upf_version": intent.upf_version.map(|v| v.as_str()),
        "domains": domains,
        "supply_sets": supply_sets,
        "supply_nets": supply_nets,
        "pst": {
            "consistent": s.lp.pst_consistent,
            "tables": intent.pst_tables.len(),
            "power_states": intent.power_states.len(),
            "illegal_combinations": intent.illegal_combinations.len(),
        },
        "strategies": {
            "isolation": intent.isolation_strategies.len(),
            "level_shifter": intent.level_shifter_strategies.len(),
            "retention": intent.retention_strategies.len(),
            "power_switch": intent.power_switches.len(),
            "repeater": intent.repeater_strategies.len(),
        },
        "diagnostics": diagnostics,
    })
}

/// Annotate schematic nodes with owning UPF power domain names when UPF is loaded.
pub(in crate::api) fn annotate_schematic_domains(
    graph: &mut cone::SchematicGraph,
    top: Option<&str>,
    resolved: &ResolvedPowerIntent,
) {
    let top_dom = resolve_top_domain_id(resolved);
    for node in &mut graph.nodes {
        let Some(ref sig) = node.signal else {
            continue;
        };
        if let Some(dom) = domain_for_signal(sig, top, resolved, top_dom) {
            node.power_domain = Some(dom);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::Options;
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn load_upf_and_check_lp_reject_read_only_and_propose_modes() {
        let dir = std::env::temp_dir().join(format!("informal-mcp-lp-mode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("p.upf"),
            "create_power_domain PD_TOP -include_scope\n",
        )
        .unwrap();

        for mode in [Mode::ReadOnly, Mode::Propose] {
            let api = Arc::new(Api::spawn(
                Vec::new(),
                dir.join("work"),
                Options {
                    mode,
                    root: dir.clone(),
                    workdir: dir.join("work"),
                    max_time: Duration::from_secs(10),
                },
            ));

            let upf_err = api
                .call("load_upf", &json!({"file": "p.upf"}))
                .expect_err("load_upf must fail outside Auto mode");
            assert_eq!(upf_err.code, "mode", "mode={mode:?}: {upf_err:?}");

            let lp_err = api
                .call("check_lp", &json!({"stage": "upf"}))
                .expect_err("check_lp must fail outside Auto mode");
            assert_eq!(lp_err.code, "mode", "mode={mode:?}: {lp_err:?}");

            // Read-only `lp_diagnose` stays available in both ReadOnly and Propose modes.
            let diag_err = api
                .call("lp_diagnose", &json!({"id": 1}))
                .expect_err("empty session has no violation 1");
            assert_eq!(diag_err.code, "not_found", "mode={mode:?}: {diag_err:?}");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
