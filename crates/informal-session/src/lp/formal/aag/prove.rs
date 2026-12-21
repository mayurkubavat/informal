//! Retention preservation miter proving and `LowPower` miter-backed property registration.

use std::collections::HashSet;
use std::sync::Arc;

use informal_engine::{LemmaHub, Verdict};

use super::super::iso_ret_models::PaModel;
use super::{push_formal_violation, reset_low_power_task, LOW_POWER_TASK};
use crate::app_runner::{run_app_target, AppRunOpts};
use crate::miter::{build_miter_btor2, parse_full_model, MiterSpec};
use crate::session::{Kind, Property, Session, Status};

pub(super) fn prove_retention_preservation(s: &mut Session, pa: &PaModel) -> Result<(), String> {
    if pa.retained_regs.is_empty() {
        return Ok(());
    }
    let pa_model = parse_full_model(&pa.btor2)?;
    let skip_steps = if s.reset.is_some() {
        s.reset_step_count()
    } else {
        0
    };
    let active_engines = s.active_engines();
    let explicit_filter = !s.engine_filter.is_empty();
    let lemma_hub = LemmaHub::is_enabled().then(|| Arc::new(LemmaHub::new()));
    std::fs::create_dir_all(&s.workdir).map_err(|e| format!("check_lp -stage formal: {e}"))?;

    for reg in &pa.retained_regs {
        // Guard: domain is ON and isolation is NOT active (normal post-wakeup operation).
        let (guard_btor, guard_ref) = {
            let mut em = super::super::pa_instrument::BtorEmitter::new(&pa_model);
            let not_iso = em.not1(reg.domain_iso);
            let g = em.and1(reg.domain_on, not_iso);
            let b = em.finish(
                &std::collections::HashMap::new(),
                &std::collections::HashMap::new(),
                false,
            );
            (b, g)
        };
        let gm = parse_full_model(&guard_btor)?;
        let clean_reg: String = reg
            .short_name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let short = format!("lp_ret_value_preserved_{clean_reg}");
        let full_name = format!("{LOW_POWER_TASK}::{short}");

        let spec = MiterSpec {
            diverging_inputs: HashSet::new(),
            diverging_nodes: std::collections::HashMap::new(),
            conditional_diverging_nodes: pa.cond_divergences.clone(),
            conditional_state_corruptions: pa.cond_state_corruptions.clone(),
            uninit_states_diverge: false,
            tied_uninit_states: HashSet::new(),
            skip_steps,
            guard_ref: Some(guard_ref),
            target: (reg.state_id as i64, reg.width, short.clone()),
            emit_trace_outputs: true,
        };
        let full_miter = build_miter_btor2(&gm, &spec)?;
        let prop_idx = register_and_prove_miter_prop_with_hub(
            s,
            &full_name,
            format!("2-copy retention value preservation on {}", reg.reg_path),
            &full_miter,
            &active_engines,
            explicit_filter,
            lemma_hub.clone(),
        )?;

        if matches!(s.props[prop_idx].status, Status::Cex { .. }) {
            let trace = s.props[prop_idx].trace.clone();
            push_formal_violation(
                s,
                "LP_RET_VALUE_CORRUPTED",
                Some(reg.domain_name.clone()),
                Some(reg.domain_name.clone()),
                reg.reg_path.clone(),
                format!(
                    "retained register `{}` in domain `{}` corrupted across sleep/wakeup cycle",
                    reg.reg_path, reg.domain_name
                ),
                Some(full_name),
                trace,
            );
        }
    }
    Ok(())
}

/// Registers a miter-backed property in `LowPower`, writes `prop_{idx}.btor2`
/// and `prop_{idx}.trace.btor2` (so `why_cex`, `trace_get`, `get_status`,
/// `get_stats`, and `report -csv -task LowPower` work natively), runs the
/// portfolio, and replays VCD on CEX.
pub(crate) fn register_and_prove_miter_prop(
    s: &mut Session,
    full_name: &str,
    expr_desc: String,
    full_miter_btor: &str,
    active_engines: &[Arc<dyn informal_engine::Engine>],
    explicit_filter: bool,
) -> Result<usize, String> {
    register_and_prove_miter_prop_with_hub(
        s,
        full_name,
        expr_desc,
        full_miter_btor,
        active_engines,
        explicit_filter,
        None,
    )
}

pub(crate) fn register_and_prove_miter_prop_with_hub(
    s: &mut Session,
    full_name: &str,
    expr_desc: String,
    full_miter_btor: &str,
    active_engines: &[Arc<dyn informal_engine::Engine>],
    explicit_filter: bool,
    lemma_hub: Option<Arc<LemmaHub>>,
) -> Result<usize, String> {
    if !s.tasks.iter().any(|t| t.name == LOW_POWER_TASK) {
        reset_low_power_task(s)?;
    }
    let prop_idx = if let Some(idx) = s.props.iter().position(|p| p.name == full_name) {
        s.props[idx].forget_result();
        s.props[idx].expr = expr_desc;
        idx
    } else {
        s.props.push(Property {
            name: full_name.to_string(),
            kind: Kind::Assert,
            expr: expr_desc,
            enabled: true,
            status: Status::Unprocessed,
            trace: None,
            source: None,
            rtl: false,
            engines: Vec::new(),
            ai: false,
            under_ai: s.ai_in_force_for(LOW_POWER_TASK),
            vacuity: None,
            witness_trace: None,
            task: LOW_POWER_TASK.to_string(),
            copy_of: None,
            bound: None,
            proof_core: None,
            from_assert: None,
            rtl_from_assert: false,
            miter_backed: true,
            macro_call: None,
            span: None,
            stats: None,
            certificate: None,
        });
        s.props.len() - 1
    };

    std::fs::create_dir_all(&s.workdir).map_err(|e| format!("LP formal workdir: {e}"))?;
    let (engine_btor, _) = informal_svlang::split_trace(full_miter_btor);
    let btor_path = s.workdir.join(format!("prop_{prop_idx}.btor2"));
    let trace_btor_path = s.workdir.join(format!("prop_{prop_idx}.trace.btor2"));
    std::fs::write(&btor_path, engine_btor).map_err(|e| format!("LP formal write btor2: {e}"))?;
    std::fs::write(&trace_btor_path, full_miter_btor)
        .map_err(|e| format!("LP formal write trace.btor2: {e}"))?;

    let before = crate::stats::Usage::now();
    let res = run_app_target(
        s,
        &btor_path,
        engine_btor,
        AppRunOpts {
            engines: active_engines,
            explicit_filter,
            timeout: s.time_limit,
            effort: s.effort,
            max_depth: s.max_trace_length,
            lemma_hub,
            cache_tag: Some("lp_formal"),
            cert_label: Some(full_name),
            require_cert: false,
        },
    );
    let usage = before.zip(crate::stats::Usage::now());
    let eng = res
        .winner_engine
        .clone()
        .unwrap_or_else(|| "portfolio".to_string());
    let ms = u128::from(res.wall_ms);

    let mut trace_path = None;
    let status = match res.verdict {
        Verdict::Safe => Status::Proven { engine: eng, ms },
        Verdict::Unsafe { mut depth } => {
            let witness = res.witness.as_deref();
            match s.write_trace(full_name, &btor_path, witness, depth) {
                Ok((path, d)) => {
                    depth.get_or_insert(d as u32);
                    trace_path = Some(path);
                    Status::Cex {
                        engine: eng,
                        depth,
                        ms,
                    }
                }
                Err(Some(why)) => Status::Undetermined {
                    reason: format!("counterexample did not replay: {why}"),
                },
                Err(None) => Status::Cex {
                    engine: eng,
                    depth,
                    ms,
                },
            }
        }
        Verdict::Unknown { reason } => Status::Undetermined { reason },
    };

    let profile = res.outcome.map(|o| o.profile).unwrap_or_default();
    let cert = matches!(status, Status::Proven { .. })
        .then_some(res.certificate)
        .flatten();
    let stats = crate::stats::ProofStats::of_run(&status, &profile, ms, cert.as_ref(), usage);
    let p = &mut s.props[prop_idx];
    p.status = status;
    p.trace = trace_path;
    p.engines = profile;
    p.stats = Some(stats);
    p.certificate = cert;
    Ok(prop_idx)
}
