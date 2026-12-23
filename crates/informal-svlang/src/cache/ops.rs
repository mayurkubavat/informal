//! Tier-1 cached compilation and Tier-2 [`Design`] / [`Lowered`] builders
//! operating on [`CompiledDesign`].
//!
//! All entry points support cooperative cancellation via `AtomicBool` and
//! fail closed if compilation produced errors or an assumption could not be
//! lowered into the Btor2 model.

use super::{
    bump_tier1_compile, bump_tier1_hit, collect_file_digests, CompileFingerprint, CompiledDesign,
    LowerKey,
};
use crate::compile_lower::{property_options, ModelTiming};
use crate::types::{Btor2XSource, Btor2XSources, Design, Diagnostic, Instance, Lowered, Request};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use svlang::netlist::LowerOutcome;
use svlang::Severity;

/// Compile and elaborate `req`, reusing `prev` if its Tier-1 fingerprint
/// matches `req` and all tracked source/include files are still fresh on disk.
pub fn compile_cached(
    prev: Option<&Arc<CompiledDesign>>,
    req: &Request,
) -> Result<Arc<CompiledDesign>, String> {
    compile_cached_cancel(prev, req, None)
}

/// [`compile_cached`] with cooperative cancellation polled between compile,
/// elaboration, and digest stages. Returns `Err("cancelled")` when tripped.
pub fn compile_cached_cancel(
    prev: Option<&Arc<CompiledDesign>>,
    req: &Request,
    cancel: Option<&AtomicBool>,
) -> Result<Arc<CompiledDesign>, String> {
    let cancelled = || cancel.is_some_and(|c| c.load(Ordering::SeqCst));
    if cancelled() {
        return Err("cancelled".into());
    }
    if let Some(cached) = prev {
        if cached.matches_request(req) && cached.is_fresh() {
            bump_tier1_hit();
            return Ok(Arc::clone(cached));
        }
    }
    if cancelled() {
        return Err("cancelled".into());
    }

    let fingerprint = CompileFingerprint::from_request(req);
    let compilation = crate::driver(req)
        .compile()
        .map_err(|e| format!("svlang: {e}"))?;
    if cancelled() {
        return Err("cancelled".into());
    }
    let (diags, elaborated) = compilation.check();
    if cancelled() {
        return Err("cancelled".into());
    }
    let mut diagnostics: Vec<Diagnostic> = diags
        .iter()
        .map(|d| {
            let macro_call = if d.column == 0 && d.line > 0 && !d.file.is_empty() {
                crate::macro_attr::resolve_macro_call_at(compilation.trees(), &d.file, d.line, None)
            } else {
                None
            };
            let span = macro_call.as_ref().map(|mc| mc.span.clone());
            Diagnostic {
                severity: match d.severity {
                    Severity::Error => "error",
                    _ => "warning",
                }
                .into(),
                message: d.message.clone(),
                file: (!d.file.is_empty()).then(|| d.file.clone()),
                line: (d.line > 0).then_some(d.line),
                column: (d.column > 0).then_some(d.column),
                span,
                macro_call,
            }
        })
        .collect();
    diagnostics.extend(crate::ieee_extra::check_duplicate_default_clocking(
        compilation.trees(),
        &elaborated.design.files,
    ));
    let check_ok = !diagnostics.iter().any(|d| d.severity == "error");
    let inferred_single_top = if req.top.is_none() && check_ok && elaborated.design.tops.len() == 1
    {
        Some(
            elaborated
                .design
                .instance(elaborated.design.tops[0])
                .name
                .clone(),
        )
    } else {
        None
    };
    let file_digests = collect_file_digests(compilation.trees());
    bump_tier1_compile();

    Ok(Arc::new(CompiledDesign {
        fingerprint,
        file_digests,
        compilation,
        elaborated,
        diagnostics,
        check_ok,
        inferred_single_top,
        netlists: Mutex::new(HashMap::new()),
        tier2_lowers: AtomicUsize::new(0),
        tier2_hits: AtomicUsize::new(0),
        struct_graph: OnceLock::new(),
        struct_graph_build_ns: AtomicU64::new(0),
    }))
}

/// Build a [`Design`] view from a cached [`CompiledDesign`], lowering its
/// un-boxed/un-blasted netlist via Tier 2 to gather [`crate::DesignStats`] and RTL
/// properties.
pub fn design_from_compiled(compiled: &CompiledDesign, req: &Request) -> Design {
    let ok = compiled.check_ok;
    let (mut properties, mut not_lowered) = (Vec::new(), Vec::new());
    let mut stats = None;
    if ok {
        let mut stub_modules: Vec<String> = compiled
            .elaborated
            .design
            .instances
            .iter()
            .filter(|i| i.is_blackbox_stub)
            .map(|i| i.definition.clone())
            .collect();
        stub_modules.sort();
        stub_modules.dedup();
        let key = LowerKey {
            top: req
                .top
                .clone()
                .or_else(|| compiled.inferred_single_top.clone()),
            cut_points: Vec::new(),
            black_box_modules: stub_modules,
            black_box_instances: Vec::new(),
            blast_memories_up_to: None,
            skip_initial_checks: req.skip_initial_checks || req.verify_initial_checks,
            isunknown_is_false: req.isunknown_is_false,
            bbox_mul_width: req.bbox_mul_width,
            bbox_array_words: req.bbox_array_words,
        };
        let outcome = compiled.lower_netlist_cached(&key);
        match outcome.as_ref() {
            LowerOutcome::Lowered(nl_ref) => {
                let mut nl = nl_ref.clone();
                stats = Some(crate::design_stats(&nl));
                let prop_opts = property_options(0, &[], false, false);
                properties =
                    crate::rtl_properties(compiled.compilation.trees(), &mut nl, &prop_opts);
                if req.verify_initial_checks {
                    let _ = crate::ieee_extra::initial_time0_checks(
                        &compiled.compilation,
                        &compiled.elaborated.design,
                        &mut nl,
                        req.isunknown_is_false,
                    );
                }
                crate::immediate_checks(compiled.compilation.trees(), &nl, &mut properties);
            }
            LowerOutcome::Unsupported(ds) => {
                not_lowered = ds
                    .iter()
                    .map(|d| {
                        format!(
                            "not supported yet: {}{}",
                            crate::show(d),
                            crate::hint(&d.message)
                        )
                    })
                    .collect();
            }
            LowerOutcome::Error(ds) => not_lowered = ds.iter().map(crate::show).collect(),
        }
    }
    let e = &compiled.elaborated.design;
    Design {
        ok,
        diagnostics: compiled.diagnostics.clone(),
        tops: e.tops.iter().map(|&t| e.instance(t).name.clone()).collect(),
        instances: e
            .instances
            .iter()
            .filter(|i| !i.is_interface || i.parent.is_some())
            .map(|i| Instance {
                path: i.path.clone(),
                module: i.definition.clone(),
            })
            .collect(),
        signals: crate::signals(e),
        hierarchy: e.scope_tree().iter().map(crate::scope).collect(),
        properties,
        not_lowered,
        stats: stats.map(|mut st| {
            st.instances = e
                .instances
                .iter()
                .filter(|i| !i.is_interface || i.parent.is_some())
                .count();
            let mut modules: Vec<&str> =
                e.instances.iter().map(|i| i.definition.as_str()).collect();
            modules.sort_unstable();
            modules.dedup();
            st.modules = modules.len();
            st
        }),
        scope_names: crate::collect_scope_names(compiled.compilation.trees(), e),
    }
}

/// Lower a cached [`CompiledDesign`] into Btor2 (`Lowered`) without repeating
/// parsing or elaboration. Fails closed when `compiled.check_ok` is `false`.
pub fn lower_from_compiled(compiled: &CompiledDesign, req: &Request) -> Lowered {
    lower_from_compiled_cancel(compiled, req, None)
}

/// [`lower_from_compiled`] with cooperative cancellation polled across netlist
/// lowering, property compilation, and Btor2 emission.
pub fn lower_from_compiled_cancel(
    compiled: &CompiledDesign,
    req: &Request,
    cancel: Option<&AtomicBool>,
) -> Lowered {
    let fail = |errors: Vec<String>| Lowered {
        ok: false,
        errors,
        ..Default::default()
    };
    let cancelled = || cancel.is_some_and(|c| c.load(Ordering::SeqCst));
    if cancelled() {
        return fail(vec!["cancelled".into()]);
    }
    if !compiled.check_ok {
        let errors: Vec<String> = compiled
            .diagnostics
            .iter()
            .filter(|d| d.severity == "error")
            .map(|d| match &d.file {
                Some(file) if !file.is_empty() => {
                    format!("{file}:{}: {}", d.line.unwrap_or(0), d.message)
                }
                _ => d.message.clone(),
            })
            .collect();
        return fail(if errors.is_empty() {
            vec!["compilation failed".to_string()]
        } else {
            errors
        });
    }

    let key = LowerKey {
        top: req
            .top
            .clone()
            .or_else(|| compiled.inferred_single_top.clone()),
        cut_points: req.cut_points.clone(),
        black_box_modules: req.black_box_modules.clone(),
        black_box_instances: req.black_box_instances.clone(),
        blast_memories_up_to: Some(crate::BLAST_WORDS),
        skip_initial_checks: req.skip_initial_checks || req.verify_initial_checks,
        isunknown_is_false: req.isunknown_is_false,
        bbox_mul_width: req.bbox_mul_width,
        bbox_array_words: req.bbox_array_words,
    };
    let outcome = compiled.lower_netlist_cached(&key);
    if cancelled() {
        return fail(vec!["cancelled".into()]);
    }
    let base = match outcome.as_ref() {
        LowerOutcome::Lowered(nl) => nl,
        LowerOutcome::Unsupported(ds) => {
            return fail(
                ds.iter()
                    .map(|d| {
                        format!(
                            "not supported yet: {}{}",
                            crate::show(d),
                            crate::hint(&d.message)
                        )
                    })
                    .collect(),
            )
        }
        LowerOutcome::Error(ds) => return fail(ds.iter().map(crate::show).collect()),
    };

    let reset = u32::from(req.reset.is_some());
    let initial_timing = ModelTiming {
        reset_steps: reset,
        skip_cycles: reset,
        clock_skips: &[],
    };
    let mut built = crate::model_cancel(
        req,
        &compiled.compilation,
        &compiled.elaborated.design,
        base,
        &initial_timing,
        cancel,
    );
    if matches!(&built, Ok((m, _)) if m.steps_per_cycle > 1) && req.reset.is_some() {
        let tick_timing = ModelTiming {
            reset_steps: req.tick.steps,
            skip_cycles: req.tick.cycles,
            clock_skips: &req.tick.by_clock,
        };
        built = crate::model_cancel(
            req,
            &compiled.compilation,
            &compiled.elaborated.design,
            base,
            &tick_timing,
            cancel,
        );
    }
    match built {
        Ok((m, properties)) => {
            let mut notes: Vec<String> = m
                .notes
                .into_iter()
                .filter(|n| !n.contains("compile_properties"))
                .collect();
            for p in &properties {
                if let Some(e) = &p.error {
                    notes.push(format!("{} {} is not checked: {e}", p.kind, p.name));
                }
                if let Some(why) = &p.unsupported {
                    notes.push(format!(
                        "{} {} is not checked: {why} is not supported yet",
                        p.kind, p.name
                    ));
                }
            }
            let map_xs = |xs: Vec<svlang::btor2::Btor2XSource>| -> Vec<Btor2XSource> {
                xs.into_iter()
                    .map(|s| Btor2XSource {
                        node: s.node,
                        symbol: s.symbol,
                        width: s.width,
                    })
                    .collect()
            };
            let x_sources = Btor2XSources {
                uninit_states: map_xs(m.x_sources.uninit_states),
                x_const_inputs: map_xs(m.x_sources.x_const_inputs),
                undriven_inputs: map_xs(m.x_sources.undriven_inputs),
            };
            let anyconst_states = map_xs(m.anyconst_states);
            Lowered {
                ok: true,
                errors: Vec::new(),
                notes,
                btor2: m.btor2,
                properties,
                half_cycle: m.steps_per_cycle > 1,
                x_sources,
                anyconst_states,
            }
        }
        Err(errors) => fail(errors),
    }
}
