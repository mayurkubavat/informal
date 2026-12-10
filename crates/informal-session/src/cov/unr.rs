//! Core UNR obligation solver and branch/statement/toggle UNR measurement.

use super::btor_synth::{build_node_names, collect_rtl_nodes, session_clock_names, strip_targets};
use super::import::match_imported_hit;
use super::unr_models::{measure_condition_mcdc, measure_expression_fec, measure_fsm_unr};
use super::{classify_unr_kind, CovItem, CovModel, CovStatus, UnrKind};
use crate::app_runner::{run_app_target, AppRunOpts};
use crate::session::{only_target, target_name, Session};
use informal_engine::{EngineKind, LemmaHub, Verdict};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

static COV_TMP_SEQ: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static ACTIVE_UNR_HUB: RefCell<Option<Arc<LemmaHub>>> = const { RefCell::new(None) };
}

struct UnrHubGuard {
    prev: Option<Arc<LemmaHub>>,
}

impl UnrHubGuard {
    fn install(hub: Option<Arc<LemmaHub>>) -> Self {
        let prev = ACTIVE_UNR_HUB.with(|slot| slot.replace(hub));
        Self { prev }
    }
}

impl Drop for UnrHubGuard {
    fn drop(&mut self) {
        let prev = self.prev.take();
        ACTIVE_UNR_HUB.with(|slot| {
            *slot.borrow_mut() = prev;
        });
    }
}

#[derive(Clone, Copy)]
pub(super) struct UnrModelFlags {
    pub statement: bool,
    pub branch: bool,
    pub condition: bool,
    pub expression: bool,
    pub toggle: bool,
    pub fsm: bool,
}

pub(super) struct SolveVerdict {
    pub status: CovStatus,
    pub provenance: Option<String>,
    pub unr_kind: Option<UnrKind>,
    pub sim_hits: Option<u64>,
    pub assume_core: Vec<String>,
    pub abstractions_used: Vec<String>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn solve_single_obligation(
    s: &Session,
    safety_engines: &[Arc<dyn informal_engine::Engine>],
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
    let hub = ACTIVE_UNR_HUB.with(|slot| slot.borrow().clone());
    solve_target(
        s,
        safety_engines,
        isolated_btor,
        name,
        model_kind,
        file,
        line,
        active_assumes,
        abstractions,
        timeout,
        hub,
        formal_checks_run,
        sim_skipped,
    )
}

#[allow(clippy::too_many_arguments)]
fn solve_target(
    s: &Session,
    safety_engines: &[Arc<dyn informal_engine::Engine>],
    isolated_btor: &str,
    name: &str,
    model_kind: CovModel,
    file: Option<&str>,
    line: Option<u32>,
    active_assumes: &[String],
    abstractions: &[String],
    timeout: Duration,
    lemma_hub: Option<Arc<LemmaHub>>,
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
    let has_unbounded_prover = safety_engines.iter().any(|e| {
        let caps = e.capabilities();
        caps.proves && caps.kind != EngineKind::Bmc
    });
    let res = run_app_target(
        s,
        &model_path,
        isolated_btor,
        AppRunOpts {
            engines: safety_engines,
            explicit_filter: !s.engine_filter.is_empty(),
            timeout,
            effort: s.effort,
            max_depth: s.max_trace_length,
            lemma_hub,
            cache_tag: (s.prove_bound.is_none() && has_unbounded_prover).then_some("cov_unr"),
            cert_label: Some(name),
            require_cert: false,
        },
    );
    let _ = std::fs::remove_file(&model_path);

    let winner_engine = res.winner_engine;
    match res.verdict {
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
            let winner_is_prover = winner_engine.as_deref().is_some_and(|wname| {
                safety_engines.iter().any(|e| {
                    e.name() == wname && {
                        let caps = e.capabilities();
                        caps.proves && caps.kind != EngineKind::Bmc
                    }
                })
            });
            let unbounded_proof = s.prove_bound.is_none() && (res.cached || winner_is_prover);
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
pub(super) fn measure_task_unr(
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
    let lemma_hub = LemmaHub::is_enabled().then(|| Arc::new(LemmaHub::new()));
    let _hub_guard = UnrHubGuard::install(lemma_hub.clone());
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
        let v = solve_target(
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
            lemma_hub.clone(),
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
                solve_target(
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
                    lemma_hub.clone(),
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
