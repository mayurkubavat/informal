//! Zero-side-effect scratch-task soundness oracle (`proposal_validate`):
//! tests a candidate `assume`, helper `assert`, `cover`, or `cut_point` in an
//! isolated temporary task for environment consistency, 2QBF dead-end freedom,
//! cover non-regression, vacuity, and target impact before `proposal_add`.

use super::parse_positive_duration;
use super::proposals::check;
use crate::api::{
    err, find, opt_bool, opt_f64, opt_str, opt_u64, prop_view, req_str, strings, Api, Proposal,
    Reply,
};
use crate::diagnose;
use informal_fpv::{Kind, Status};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

impl Api {
    /// Zero-side-effect scratch-task soundness oracle: tests a candidate
    /// `assume`, `assert` (helper lemma), `cover`, or `cut_point` in an
    /// isolated temporary task before calling `proposal_add`.
    pub(in crate::api) fn proposal_validate(&self, args: &Value) -> Reply {
        static VALIDATE_SEQ: AtomicU64 = AtomicU64::new(1);
        let kind = req_str(args, "kind")?;
        let name = opt_str(args, "name")?;
        let text = match kind.as_str() {
            "assume" | "assert" | "cover" => req_str(args, "expr")?,
            "cut_point" => req_str(args, "signal")?,
            _ => {
                return Err(err(
                    "arguments",
                    "kind must be assume, assert, cover or cut_point",
                )
                .with_hint("Pass `expr` for assume/assert/cover, or `signal` for cut_point."))
            }
        };
        let explicit_targets = args.get("targets").is_some() && !args["targets"].is_null();
        let req_targets = strings(args, "targets")?;
        let check_covers = opt_bool(args, "check_covers")?
            .unwrap_or(matches!(kind.as_str(), "assume" | "cut_point"));
        let check_dead_end = opt_bool(args, "check_dead_end")?.unwrap_or(kind == "assume");
        let depth = opt_u64(args, "depth")?.unwrap_or(20).clamp(1, 100) as u32;
        let max_s = self.opts.max_time.as_secs_f64().max(1.0);
        let limit = match opt_f64(args, "time_limit_s")? {
            Some(t) => {
                let d = parse_positive_duration("time_limit_s", t)?;
                let clamped = d.as_secs_f64().clamp(1.0, max_s);
                Duration::try_from_secs_f64(clamped)
                    .map_err(|_| err("arguments", "time_limit_s is out of range"))?
            }
            None => Duration::from_secs_f64(15.0_f64.clamp(1.0, max_s)),
        };
        let seq = VALIDATE_SEQ.fetch_add(1, Ordering::Relaxed);
        let scratch = format!("__validate_{seq}");

        self.on_shell(true, move |sh| {
            let mut s = sh.session.borrow_mut();
            if !s.elaborated {
                return Err(err("rejected", "no design is elaborated")
                    .with_tool("session_open")
                    .with_hint("Open and elaborate a design with session_open first."));
            }
            let probe = Proposal {
                id: 0,
                kind: kind.clone(),
                name: name.clone(),
                text: text.clone(),
                rationale: String::new(),
                state: "pending".into(),
                error: None,
            };
            check(&s, &probe)?;

            let overconstraint_warnings = if kind == "assume" {
                diagnose::assume_overconstraint_warnings(&text, &s.design.hierarchy)
            } else {
                Vec::new()
            };

            let prev_task = s.current_task.clone();
            let prev_limit = s.time_limit;
            let prev_env = s.environment.clone();
            let prev_sink = s.sink.take();
            let prev_assumed_len = s.assumed_from_assert.len();
            s.stop.store(false, Ordering::SeqCst);

            let outcome = (|| -> Reply {
                // Resolve targets & covers in the active task before creating scratch.
                let mut target_indices = Vec::new();
                if explicit_targets {
                    for tname in &req_targets {
                        let idx = find(&s, tname)?;
                        if s.props[idx].kind == Kind::Assume {
                            return Err(err(
                                "rejected",
                                format!("target `{tname}` is an assumption, not an assert/cover"),
                            )
                            .with_tool("property_list"));
                        }
                        target_indices.push(idx);
                    }
                } else {
                    target_indices = s
                        .props
                        .iter()
                        .enumerate()
                        .filter(|(_, p)| {
                            p.enabled
                                && p.task == prev_task
                                && p.kind == Kind::Assert
                                && matches!(
                                    p.status,
                                    Status::Cex { .. } | Status::Undetermined { .. }
                                )
                        })
                        .map(|(i, _)| i)
                        .take(6)
                        .collect();
                }

                let cover_indices: Vec<usize> = if check_covers {
                    s.props
                        .iter()
                        .enumerate()
                        .filter(|(i, p)| {
                            p.enabled
                                && p.task == prev_task
                                && p.kind == Kind::Cover
                                && !target_indices.contains(i)
                        })
                        .map(|(i, _)| i)
                        .take(8)
                        .collect()
                } else {
                    Vec::new()
                };

                let assume_indices: Vec<usize> = s
                    .props
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| p.enabled && p.task == prev_task && p.kind == Kind::Assume)
                    .map(|(i, _)| i)
                    .collect();

                let target_meta: Vec<(String, String)> = target_indices
                    .iter()
                    .map(|&i| (s.props[i].name.clone(), s.props[i].status.word().to_string()))
                    .collect();
                let cover_meta: Vec<(String, String)> = cover_indices
                    .iter()
                    .map(|&i| (s.props[i].name.clone(), s.props[i].status.word().to_string()))
                    .collect();

                s.create_task(&scratch).map_err(|e| err("internal", e))?;
                s.copy_stopats(&prev_task, &scratch)
                    .map_err(|e| err("internal", e))?;
                if !assume_indices.is_empty() {
                    s.copy_into(&scratch, &assume_indices)
                        .map_err(|e| err("internal", e))?;
                }
                let scratch_targets = if !target_indices.is_empty() {
                    s.copy_into(&scratch, &target_indices)
                        .map_err(|e| err("internal", e))?
                } else {
                    Vec::new()
                };
                let scratch_covers = if !cover_indices.is_empty() {
                    s.copy_into(&scratch, &cover_indices)
                        .map_err(|e| err("internal", e))?
                } else {
                    Vec::new()
                };

                s.set_task(&scratch).map_err(|e| err("internal", e))?;
                s.time_limit = limit;

                // Apply candidate in scratch task only.
                let cand_name: Option<String> = match kind.as_str() {
                    "cut_point" => {
                        s.add_ai_cut_point(&text).map_err(|e| err("rejected", e))?;
                        None
                    }
                    "assume" => Some(
                        s.add_property_in(&scratch, Kind::Assume, name.clone(), &text)
                            .map_err(|e| err("rejected", e))?,
                    ),
                    "cover" => Some(
                        s.add_property_in(&scratch, Kind::Cover, name.clone(), &text)
                            .map_err(|e| err("rejected", e))?,
                    ),
                    _ => Some(
                        s.add_property_in(&scratch, Kind::Assert, name.clone(), &text)
                            .map_err(|e| err("rejected", e))?,
                    ),
                };

                // 1. Environment consistency + 2QBF dead-end check for assumptions.
                let mut env_conflict = false;
                let mut env_allowed: Option<u32> = None;
                let mut conflict_set: Vec<String> = Vec::new();
                let mut env_error: Option<String> = None;
                let mut dead_end_val = json!({"checked": false, "found": false});
                if kind == "assume" {
                    match s.environment_now(depth) {
                        Ok(env) => {
                            env_conflict = env.conflict();
                            env_allowed = env.allowed;
                            conflict_set = env.conflict_set;
                        }
                        Err(e) => {
                            env_error = Some(e.to_string());
                        }
                    }
                    if !env_conflict && env_error.is_none() && check_dead_end {
                        match s.dead_end_now(depth.min(10)) {
                            Ok(Some(de)) => {
                                dead_end_val = json!({
                                    "checked": true,
                                    "found": true,
                                    "depth": de.depth,
                                    "trap_state": de.trap_state.iter().take(16).map(|(sig, val)| json!({"signal": sig, "value": val})).collect::<Vec<_>>(),
                                });
                            }
                            Ok(None) => {
                                dead_end_val = json!({"checked": true, "found": false});
                            }
                            Err(e) => {
                                dead_end_val = json!({"checked": false, "found": false, "error": e.to_string()});
                            }
                        }
                    }
                }
                let dead_end_found = dead_end_val["found"].as_bool().unwrap_or(false);

                // 2. If candidate is an assert or cover, prove it directly first.
                let mut candidate_result = Value::Null;
                let mut cand_ok = true;
                let mut cand_vacuous = false;
                let mut cand_promoted = false;
                if let Some(ref cname) = cand_name {
                    if matches!(kind.as_str(), "assert" | "cover") {
                        if let Some(cidx) = s.props.iter().position(|p| p.name == *cname) {
                            let _ = s.prove(&[cidx]);
                            let cp = &s.props[cidx];
                            cand_vacuous = cp.vacuity.is_some_and(|v| v.is_vacuous());
                            cand_ok = match kind.as_str() {
                                "assert" => {
                                    matches!(cp.status, Status::Proven { .. }) && !cand_vacuous
                                }
                                "cover" => matches!(cp.status, Status::Covered { .. }),
                                _ => true,
                            };
                            candidate_result = prop_view(cp, false);
                            // For a proven non-vacuous helper assertion, test promoting it to
                            // see if it closes the requested/failing target assertions.
                            if kind == "assert"
                                && cand_ok
                                && !scratch_targets.is_empty()
                                && s.assume_from_assert(&scratch, &[cidx], None).is_ok()
                            {
                                cand_promoted = true;
                            }
                        }
                    }
                }

                // 3. Prove targets & cover regression in the scratch task.
                let should_check_impact = !env_conflict
                    && env_error.is_none()
                    && !dead_end_found
                    && (matches!(kind.as_str(), "assume" | "cut_point")
                        || (kind == "assert" && cand_promoted));

                let mut newly_proven = Vec::new();
                let mut vacuous_assertions = Vec::new();
                let mut still_failing = Vec::new();
                let mut target_results = Vec::new();
                let mut lost_covers = Vec::new();
                let mut cover_results = Vec::new();

                if should_check_impact {
                    let mut prove_idxs = Vec::new();
                    for sn in &scratch_targets {
                        if let Some(i) = s.props.iter().position(|p| p.name == *sn) {
                            prove_idxs.push(i);
                        }
                    }
                    if matches!(kind.as_str(), "assume" | "cut_point") {
                        for sn in &scratch_covers {
                            if let Some(i) = s.props.iter().position(|p| p.name == *sn) {
                                prove_idxs.push(i);
                            }
                        }
                    }
                    if !prove_idxs.is_empty() {
                        let _ = s.prove(&prove_idxs);
                    }
                    for ((orig_name, orig_status), sn) in
                        target_meta.iter().zip(scratch_targets.iter())
                    {
                        if let Some(p) = s.props.iter().find(|p| p.name == *sn) {
                            let new_status = p.status.word().to_string();
                            let vac = p.vacuity.is_some_and(|v| v.is_vacuous());
                            if matches!(p.status, Status::Proven { .. }) {
                                if vac {
                                    vacuous_assertions.push(orig_name.clone());
                                } else if orig_status != "proven" {
                                    newly_proven.push(orig_name.clone());
                                }
                            } else if matches!(
                                p.status,
                                Status::Cex { .. } | Status::Undetermined { .. } | Status::Error { .. }
                            ) {
                                still_failing.push(orig_name.clone());
                            }
                            target_results.push(json!({
                                "name": orig_name,
                                "before": orig_status,
                                "after": new_status,
                                "vacuity": p.vacuity.map(|v| v.word()).unwrap_or("not checked"),
                            }));
                        }
                    }
                    if matches!(kind.as_str(), "assume" | "cut_point") {
                        for ((orig_name, orig_status), sn) in
                            cover_meta.iter().zip(scratch_covers.iter())
                        {
                            if let Some(p) = s.props.iter().find(|p| p.name == *sn) {
                                let new_status = p.status.word().to_string();
                                if matches!(p.status, Status::Unreachable { .. })
                                    && orig_status != "unreachable"
                                {
                                    lost_covers.push(orig_name.clone());
                                }
                                cover_results.push(json!({
                                    "name": orig_name,
                                    "before": orig_status,
                                    "after": new_status,
                                }));
                            }
                        }
                    }
                }

                // 4. Score verdict + Poka-Yoke next_step guidance.
                let cand_hard_fail = match kind.as_str() {
                    "assert" => {
                        !cand_ok
                            && matches!(
                                candidate_result["status"].as_str(),
                                Some("cex" | "error")
                            )
                            || cand_vacuous
                    }
                    "cover" => matches!(
                        candidate_result["status"].as_str(),
                        Some("unreachable" | "error")
                    ),
                    _ => false,
                };
                let verdict = if env_conflict
                    || env_error.is_some()
                    || dead_end_found
                    || !vacuous_assertions.is_empty()
                    || !lost_covers.is_empty()
                    || cand_hard_fail
                {
                    "reject"
                } else if !overconstraint_warnings.is_empty()
                    || (kind == "assert" && !cand_ok)
                    || (!target_meta.is_empty() && newly_proven.is_empty() && kind != "cover")
                {
                    "warn"
                } else {
                    "pass"
                };

                let ready_to_propose = verdict != "reject";
                let next_step = if let Some(ref e) = env_error {
                    format!(
                        "REJECTED: environment check failed ({e}). Fix the assumption syntax or signal references — do NOT call proposal_add."
                    )
                } else if env_conflict {
                    format!(
                        "REJECTED: assumption conflicts with the environment (allowed {:?}/{depth} steps; conflict_set: {:?}). Weaken or discard this assumption — do NOT call proposal_add.",
                        env_allowed, conflict_set
                    )
                } else if dead_end_found {
                    "REJECTED: 2QBF dead-end check found a trap state where no legal next input satisfies the assumption. Rewrite as a state-free or protocol-legal primary-input constraint.".into()
                } else if !lost_covers.is_empty() {
                    format!(
                        "REJECTED: assumption over-constrains the design and makes cover(s) [{}] unreachable. Weaken the assumption before proposing.",
                        lost_covers.join(", ")
                    )
                } else if !vacuous_assertions.is_empty() || cand_vacuous {
                    format!(
                        "REJECTED: vacuous proof detected (vacuous assertions: {:?}). Check antecedent reachability and environment constraints.",
                        vacuous_assertions
                    )
                } else if cand_hard_fail {
                    format!(
                        "REJECTED: candidate `{kind}` ended as `{}` (not valid on the RTL). Refine the expression using `cex_diagnose` or `design_source`.",
                        candidate_result["status"].as_str().unwrap_or("failed")
                    )
                } else if verdict == "warn" {
                    if !overconstraint_warnings.is_empty() {
                        "WARNING: candidate passed solver checks, but static hygiene flagged DUT output/internal signal usage in `assume`. Prefer constraining primary inputs only, or justify clearly in `proposal_add` rationale.".into()
                    } else {
                        "WARNING: candidate did not fail, but did not yet close the target assertions. Refine or combine with another helper lemma / abstraction before calling proposal_add.".into()
                    }
                } else {
                    format!(
                        "VALID: passed environment, dead-end, vacuity, and cover regression checks (newly_proven: {:?}). Safe to call proposal_add.",
                        newly_proven
                    )
                };

                let mut env_obj = json!({
                    "checked": kind == "assume" && env_error.is_none(),
                    "asked_depth": depth,
                    "allowed_steps": env_allowed,
                    "conflict": env_conflict,
                    "conflict_set": conflict_set,
                });
                if let Some(ref e) = env_error {
                    env_obj["error"] = json!(e);
                }

                Ok(json!({
                    "schema": "informal.validate/1",
                    "verdict": verdict,
                    "ready_to_propose": ready_to_propose,
                    "kind": kind,
                    "text": text,
                    "environment": env_obj,
                    "dead_end": dead_end_val,
                    "overconstraint_warnings": overconstraint_warnings,
                    "candidate_result": candidate_result,
                    "newly_proven": newly_proven,
                    "vacuous_assertions": vacuous_assertions,
                    "lost_covers": lost_covers,
                    "still_failing": still_failing,
                    "target_results": target_results,
                    "cover_results": cover_results,
                    "next_step": next_step,
                }))
            })();

            // Unconditionally clean up scratch task & restore session state.
            let _ = s.set_task(&prev_task);
            let _ = s.delete_task(&scratch);
            s.time_limit = prev_limit;
            s.environment = prev_env;
            s.sink = prev_sink;
            s.assumed_from_assert.truncate(prev_assumed_len);
            outcome
        })?
    }
}
