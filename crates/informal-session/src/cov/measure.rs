//! Coverage measurement orchestration (`measure`) and Formal COI observability (`measure_task_coi`).

use super::btor_synth::{is_internal_sym, session_clock_names};
use super::import::match_imported_hit;
use super::unr::{measure_task_unr, UnrModelFlags};
use super::{
    active_abstractions, active_task_assumes, classify_unr_kind, CovItem, CovModel, CovStatus,
    UnrKind,
};
use crate::session::{Kind, Session, Status};
use informal_ir::Op;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

/// Measures formal coverage obligations across the selected `tasks` and `models`.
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
