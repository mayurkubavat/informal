//! SEC/LEC proving pipeline, register/output pairing, witness replay, and reporting.

use super::miter_2val::build_dual_miter_btor2;
use super::miter_dual_rail::build_dual_rail_miter_btor2;
use super::{
    find_input_line, find_state_line, is_internal_helper, is_x_input, sanitize_ident,
    state_sort_key, strip_top, tick_reset_for_clocks, top_ports, DualMiterInputs, DualTarget,
    SecCheck, SecSetup, SecState, SecStatus, SecXMeta, SecXMode, StateSortKey,
};
use crate::app_runner::{run_app_target, AppRunOpts};
use crate::miter::{parse_full_model, resolve_signal};
use crate::session::Session;
use informal_engine::{LemmaHub, Verdict};
use informal_ir::Op;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Runs SEC or combinational LEC across `s.sec.setup`.
pub fn prove_sec(
    s: &mut Session,
    filter_name: Option<&str>,
    timeout_override: Option<Duration>,
) -> Result<(), String> {
    let Some(setup) = s.sec.setup.clone() else {
        return Err("check_sec -prove: run `check_sec -setup ...` first".into());
    };
    let spec_top = setup
        .spec_top
        .clone()
        .ok_or("check_sec -prove: missing spec top module")?;
    let imp_top = setup
        .imp_top
        .clone()
        .ok_or("check_sec -prove: missing imp top module")?;

    let clk_list: Vec<(String, u32, u32)> = match &setup.clock {
        Some(c) => vec![(c.clone(), 1, 0)],
        None => s
            .clocks
            .iter()
            .map(|c| (c.signal.clone(), c.factor, c.phase))
            .collect(),
    };
    let effective_reset = if setup.lec {
        None
    } else {
        setup.reset.clone().or_else(|| s.reset.clone())
    };
    let clk_sig = clk_list.first().map_or("clk", |c| c.0.as_str());
    let spec_props: Vec<(String, String)> = setup
        .assumptions
        .iter()
        .enumerate()
        .map(|(idx, expr)| {
            let trimmed = expr.trim();
            let full = if trimmed.starts_with("assume ") {
                trimmed.to_string()
            } else if trimmed.starts_with("@(") {
                format!("assume property ({trimmed})")
            } else {
                format!("assume property (@(posedge {clk_sig}) ({trimmed}))")
            };
            (format!("_sec_assume_{idx}"), full)
        })
        .collect();

    let tick = tick_reset_for_clocks(&clk_list, effective_reset.is_some());

    // Compile both for port discovery + lower both to word-level Btor2.
    let base_spec = informal_svlang::Request {
        files: setup.spec_files.clone(),
        defines: setup.spec_defines.clone(),
        incdirs: setup.spec_incdirs.clone(),
        top: Some(spec_top.clone()),
        params: setup.spec_params.clone(),
        trace_outputs: true,
        clocks: clk_list.clone(),
        properties: spec_props,
        reset: effective_reset.clone(),
        tick: tick.clone(),
        skip_initial_checks: s.design.skip_initial_checks,
        isunknown_is_false: s.design.isunknown_is_false,
        strict_case_eq: s.design.strict_case_eq,
        x_is_zero: matches!(setup.x_mode, SecXMode::Zero | SecXMode::GoldZero),
        ..Default::default()
    };
    let spec_cd = informal_svlang::compile_cached(s.sec.spec_compiled.as_ref(), &base_spec)
        .map_err(|e| format!("check_sec (spec lower failed): {e}"))?;
    let l_spec = informal_svlang::lower_from_compiled(&spec_cd, &base_spec);
    if !l_spec.ok {
        return Err(format!(
            "check_sec (spec lower failed): {}",
            l_spec.errors.join("; ")
        ));
    }
    s.sec.spec_compiled = Some(Arc::clone(&spec_cd));
    let d_spec = informal_svlang::design_from_compiled(&spec_cd, &base_spec);

    let base_imp = informal_svlang::Request {
        files: setup.imp_files.clone(),
        defines: setup.imp_defines.clone(),
        incdirs: setup.imp_incdirs.clone(),
        top: Some(imp_top.clone()),
        params: setup.imp_params.clone(),
        trace_outputs: true,
        clocks: clk_list,
        reset: effective_reset.clone(),
        tick,
        skip_initial_checks: s.design.skip_initial_checks,
        isunknown_is_false: s.design.isunknown_is_false,
        strict_case_eq: s.design.strict_case_eq,
        x_is_zero: matches!(setup.x_mode, SecXMode::Zero),
        ..Default::default()
    };
    let imp_cd = informal_svlang::compile_cached(s.sec.imp_compiled.as_ref(), &base_imp)
        .map_err(|e| format!("check_sec (imp lower failed): {e}"))?;
    let l_imp = informal_svlang::lower_from_compiled(&imp_cd, &base_imp);
    if !l_imp.ok {
        return Err(format!(
            "check_sec (imp lower failed): {}",
            l_imp.errors.join("; ")
        ));
    }
    s.sec.imp_compiled = Some(Arc::clone(&imp_cd));
    let d_imp = informal_svlang::design_from_compiled(&imp_cd, &base_imp);

    let spec_meta = SecXMeta::from_lowered(&l_spec);
    let imp_meta = SecXMeta::from_lowered(&l_imp);
    let checks = prove_sec_from_btor_with_meta(
        s,
        &setup,
        &spec_top,
        &imp_top,
        &d_spec,
        &d_imp,
        &l_spec.btor2,
        &l_imp.btor2,
        l_spec.half_cycle,
        l_imp.half_cycle,
        Some(&spec_meta),
        Some(&imp_meta),
        filter_name,
        timeout_override,
    )?;
    s.sec.checks = checks;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn prove_sec_from_btor(
    s: &mut Session,
    setup: &SecSetup,
    spec_top: &str,
    imp_top: &str,
    d_spec: &informal_svlang::Design,
    d_imp: &informal_svlang::Design,
    spec_btor: &str,
    imp_btor: &str,
    filter_name: Option<&str>,
    timeout_override: Option<Duration>,
) -> Result<Vec<SecCheck>, String> {
    prove_sec_from_btor_with_meta(
        s,
        setup,
        spec_top,
        imp_top,
        d_spec,
        d_imp,
        spec_btor,
        imp_btor,
        false,
        false,
        None,
        None,
        filter_name,
        timeout_override,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn prove_sec_from_btor_timed(
    s: &mut Session,
    setup: &SecSetup,
    spec_top: &str,
    imp_top: &str,
    d_spec: &informal_svlang::Design,
    d_imp: &informal_svlang::Design,
    spec_btor: &str,
    imp_btor: &str,
    spec_half_cycle: bool,
    imp_half_cycle: bool,
    filter_name: Option<&str>,
    timeout_override: Option<Duration>,
) -> Result<Vec<SecCheck>, String> {
    prove_sec_from_btor_with_meta(
        s,
        setup,
        spec_top,
        imp_top,
        d_spec,
        d_imp,
        spec_btor,
        imp_btor,
        spec_half_cycle,
        imp_half_cycle,
        None,
        None,
        filter_name,
        timeout_override,
    )
}

#[allow(clippy::too_many_arguments)]
fn prove_sec_from_btor_with_meta(
    s: &mut Session,
    setup: &SecSetup,
    spec_top: &str,
    imp_top: &str,
    d_spec: &informal_svlang::Design,
    d_imp: &informal_svlang::Design,
    spec_btor: &str,
    imp_btor: &str,
    spec_half_cycle: bool,
    imp_half_cycle: bool,
    spec_x_meta: Option<&SecXMeta>,
    imp_x_meta: Option<&SecXMeta>,
    filter_name: Option<&str>,
    timeout_override: Option<Duration>,
) -> Result<Vec<SecCheck>, String> {
    let effective_reset = if setup.lec {
        None
    } else {
        setup.reset.clone().or_else(|| s.reset.clone())
    };

    let m_spec = parse_full_model(spec_btor)?;
    let m_imp = parse_full_model(imp_btor)?;

    // 1. Pair primary inputs (`input_map` first, then matching relative names).
    let mut input_pairs: Vec<(u32, u32, String)> = Vec::new();
    let mut paired_spec_in: HashSet<u32> = HashSet::new();
    let mut paired_imp_in: HashSet<u32> = HashSet::new();

    for (s_name, i_name) in &setup.input_map {
        let (sid, sw, srel) = find_input_line(&m_spec, spec_top, s_name)
            .ok_or_else(|| format!("check_sec -map -input: `{s_name}` not found in spec"))?;
        let (iid, iw, _) = find_input_line(&m_imp, imp_top, i_name)
            .ok_or_else(|| format!("check_sec -map -input: `{i_name}` not found in imp"))?;
        if sw != iw {
            return Err(format!(
                "check_sec -map -input: width mismatch `{s_name}` ({sw} bits) vs `{i_name}` ({iw} bits)"
            ));
        }
        if paired_spec_in.insert(sid) && paired_imp_in.insert(iid) {
            input_pairs.push((sid, iid, srel));
        }
    }
    for l_s in m_spec.with_op(Op::Input) {
        if paired_spec_in.contains(&l_s.id) {
            continue;
        }
        let Some(sym_s) = l_s.symbol.as_deref() else {
            continue;
        };
        let rel_s = strip_top(sym_s, Some(spec_top));
        let share_x = setup.x_mode == SecXMode::Share && is_x_input(rel_s);
        if is_internal_helper(rel_s) && !share_x {
            continue;
        }
        if let Some((iid, iw, _)) = find_input_line(&m_imp, imp_top, rel_s) {
            if !paired_imp_in.contains(&iid) {
                let sw = l_s.sort.and_then(|st| m_spec.width(st)).unwrap_or(0);
                if sw != iw {
                    if share_x {
                        continue;
                    }
                    return Err(format!(
                        "check_sec: input `{rel_s}` has width {sw} in spec vs {iw} in imp"
                    ));
                }
                paired_spec_in.insert(l_s.id);
                paired_imp_in.insert(iid);
                input_pairs.push((l_s.id, iid, rel_s.to_string()));
            }
        }
    }

    // 2. Pair state registers (`state_map` first, then matching relative names).
    let mut state_pairs: Vec<(u32, u32, String)> = Vec::new();
    let mut paired_spec_st: HashSet<u32> = HashSet::new();
    let mut paired_imp_st: HashSet<u32> = HashSet::new();

    for (s_name, i_name) in &setup.state_map {
        let (sid, sw, srel) = find_state_line(&m_spec, spec_top, s_name)
            .ok_or_else(|| format!("check_sec -map -state: `{s_name}` not found in spec"))?;
        let (iid, iw, _) = find_state_line(&m_imp, imp_top, i_name)
            .ok_or_else(|| format!("check_sec -map -state: `{i_name}` not found in imp"))?;
        if sw.is_none() || sw != iw {
            return Err(format!(
                "check_sec -map -state: sort mismatch `{s_name}` ({sw:?}) vs `{i_name}` ({iw:?})"
            ));
        }
        if paired_spec_st.insert(sid) && paired_imp_st.insert(iid) {
            state_pairs.push((sid, iid, srel));
        }
    }
    for l_s in m_spec.with_op(Op::State) {
        if paired_spec_st.contains(&l_s.id) {
            continue;
        }
        let Some(sym_s) = l_s.symbol.as_deref() else {
            continue;
        };
        let rel_s = strip_top(sym_s, Some(spec_top));
        if is_internal_helper(rel_s) && !spec_x_meta.is_some_and(|xm| xm.is_uninit_x(sym_s)) {
            continue;
        }
        if let Some((iid, iw, _)) = find_state_line(&m_imp, imp_top, rel_s) {
            if !paired_imp_st.contains(&iid) {
                let sw = l_s.sort.and_then(|st| state_sort_key(&m_spec, st));
                if let (Some(sk), Some(ik)) = (sw, iw) {
                    if sk == ik {
                        paired_spec_st.insert(l_s.id);
                        paired_imp_st.insert(iid);
                        state_pairs.push((l_s.id, iid, rel_s.to_string()));
                    }
                }
            }
        }
    }

    // 3. Build equivalence targets (`lec_init_*` + `lec_reg_*` + `lec_out_*` for LEC, `sec_out_*` for SEC).
    let mut targets: Vec<DualTarget> = Vec::new();
    let mut init_mismatch_checks: Vec<SecCheck> = Vec::new();
    if setup.lec {
        let spec_next: HashMap<u32, i64> = m_spec
            .with_op(Op::Next)
            .filter(|l| l.args.len() >= 2)
            .map(|l| (l.args[0].unsigned_abs() as u32, l.args[1]))
            .collect();
        let imp_next: HashMap<u32, i64> = m_imp
            .with_op(Op::Next)
            .filter(|l| l.args.len() >= 2)
            .map(|l| (l.args[0].unsigned_abs() as u32, l.args[1]))
            .collect();
        let spec_init: HashMap<u32, i64> = m_spec
            .with_op(Op::Init)
            .filter(|l| l.args.len() >= 2)
            .map(|l| (l.args[0].unsigned_abs() as u32, l.args[1]))
            .collect();
        let imp_init: HashMap<u32, i64> = m_imp
            .with_op(Op::Init)
            .filter(|l| l.args.len() >= 2)
            .map(|l| (l.args[0].unsigned_abs() as u32, l.args[1]))
            .collect();
        let mut uncut_spec_states: HashSet<u32> = HashSet::new();
        for &(sid, iid, ref rel) in &state_pairs {
            let Some(sk) = m_spec
                .line(sid)
                .and_then(|l| l.sort)
                .and_then(|s| state_sort_key(&m_spec, s))
            else {
                continue;
            };
            let w = match sk {
                StateSortKey::BitVec(w) => w,
                StateSortKey::Array { elem_width, .. } => elem_width,
            };
            let imp_sig = m_imp
                .line(iid)
                .and_then(|l| l.symbol.as_deref())
                .map(|s| strip_top(s, Some(imp_top)).to_string())
                .unwrap_or_else(|| rel.clone());
            match (spec_init.get(&sid), imp_init.get(&iid)) {
                (Some(&is), Some(&ii)) => {
                    targets.push(DualTarget {
                        name: format!("lec_init_{}", sanitize_ident(rel)),
                        kind: "lec_init",
                        spec_sig: rel.clone(),
                        imp_sig: imp_sig.clone(),
                        spec_ref: is,
                        imp_ref: ii,
                        width: w,
                        latency: 0,
                    });
                }
                (Some(_), None) | (None, Some(_)) => {
                    // Only one side defines an initial value: refuse to cut this
                    // state as a free keypoint and record an explicit init mismatch.
                    uncut_spec_states.insert(sid);
                    init_mismatch_checks.push(SecCheck {
                        name: format!("lec_init_{}", sanitize_ident(rel)),
                        kind: "lec_init".into(),
                        spec_sig: rel.clone(),
                        imp_sig: imp_sig.clone(),
                        width: w,
                        latency: 0,
                        status: SecStatus::Error(format!(
                            "keypoint `{rel}` defines an initial value on only one side"
                        )),
                        engine: None,
                        ms: 0,
                        trace: None,
                    });
                    continue;
                }
                (None, None) => {}
            }
            match (spec_next.get(&sid), imp_next.get(&iid)) {
                (Some(&ns), Some(&ni)) => {
                    targets.push(DualTarget {
                        name: format!("lec_reg_{}", sanitize_ident(rel)),
                        kind: "lec_state",
                        spec_sig: rel.clone(),
                        imp_sig,
                        spec_ref: ns,
                        imp_ref: ni,
                        width: w,
                        latency: 0,
                    });
                }
                (Some(_), None) | (None, Some(_)) => {
                    // Only one side defines a next-state transition: refuse to cut this
                    // state as a shared free keypoint and record an explicit mismatch error.
                    uncut_spec_states.insert(sid);
                    init_mismatch_checks.push(SecCheck {
                        name: format!("lec_reg_{}", sanitize_ident(rel)),
                        kind: "lec_state".into(),
                        spec_sig: rel.clone(),
                        imp_sig,
                        width: w,
                        latency: 0,
                        status: SecStatus::Error(format!(
                            "keypoint `{rel}` defines a next-state transition on only one side"
                        )),
                        engine: None,
                        ms: 0,
                        trace: None,
                    });
                }
                (None, None) => {}
            }
        }
        if !uncut_spec_states.is_empty() {
            state_pairs.retain(|(sid, _, _)| !uncut_spec_states.contains(sid));
        }
    }

    // Output pairs (`output_map` when explicit, otherwise all matched top-level outputs + explicit).
    let mut out_pairs: Vec<(String, String)> = setup.output_map.clone();
    let mapped_spec_outs: HashSet<String> = out_pairs.iter().map(|(a, _)| a.clone()).collect();
    let spec_outs = top_ports(d_spec, spec_top, true);
    let imp_outs: HashSet<String> = top_ports(d_imp, imp_top, true).into_iter().collect();
    for so in spec_outs {
        if !mapped_spec_outs.contains(&so) && imp_outs.contains(&so) {
            out_pairs.push((so.clone(), so));
        }
    }
    for (s_out, i_out) in out_pairs {
        let prefix = if setup.lec { "lec_out" } else { "sec_out" };
        let kind = if setup.lec {
            "lec_output"
        } else {
            "sec_output"
        };
        let s_base_rel = strip_top(s_out.trim(), Some(spec_top)).to_string();
        let i_base_rel = strip_top(i_out.trim(), Some(imp_top)).to_string();

        // Top-level `inout` ports expose split `(<port>$oe, <port>$out)` outputs:
        // compare both output-enable and masked drive value independently.
        let s_oe_opt = resolve_signal(&m_spec, Some(spec_top), &format!("{s_out}$oe")).ok();
        let s_do_opt = resolve_signal(&m_spec, Some(spec_top), &format!("{s_out}$out")).ok();
        let i_oe_opt = resolve_signal(&m_imp, Some(imp_top), &format!("{i_out}$oe")).ok();
        let i_do_opt = resolve_signal(&m_imp, Some(imp_top), &format!("{i_out}$out")).ok();
        if let (Some(s_oe), Some(s_do), Some(i_oe), Some(i_do)) =
            (s_oe_opt, s_do_opt, i_oe_opt, i_do_opt)
        {
            if s_oe.width != i_oe.width {
                return Err(format!(
                    "check_sec: inout enable width mismatch `{s_out}$oe` ({} bits) vs `{i_out}$oe` ({} bits)",
                    s_oe.width, i_oe.width
                ));
            }
            if s_do.width != i_do.width {
                return Err(format!(
                    "check_sec: inout output width mismatch `{s_out}$out` ({} bits) vs `{i_out}$out` ({} bits)",
                    s_do.width, i_do.width
                ));
            }
            for (rs, ri) in [(s_oe, i_oe), (s_do, i_do)] {
                let s_rel = strip_top(&rs.name, Some(spec_top)).to_string();
                let i_rel = strip_top(&ri.name, Some(imp_top)).to_string();
                let lat = if setup.lec {
                    0
                } else {
                    setup
                        .output_latency
                        .get(&s_rel)
                        .or_else(|| setup.output_latency.get(&i_rel))
                        .or_else(|| setup.output_latency.get(&s_base_rel))
                        .or_else(|| setup.output_latency.get(&i_base_rel))
                        .copied()
                        .unwrap_or(setup.latency)
                };
                targets.push(DualTarget {
                    name: format!("{prefix}_{}", sanitize_ident(&i_rel)),
                    kind,
                    spec_sig: s_rel,
                    imp_sig: i_rel,
                    spec_ref: rs.node_ref,
                    imp_ref: ri.node_ref,
                    width: rs.width,
                    latency: lat,
                });
            }
            continue;
        }

        let rs = resolve_signal(&m_spec, Some(spec_top), &s_out)
            .map_err(|e| format!("check_sec (spec output `{s_out}`): {e}"))?;
        let ri = resolve_signal(&m_imp, Some(imp_top), &i_out)
            .map_err(|e| format!("check_sec (imp output `{i_out}`): {e}"))?;
        if rs.width != ri.width {
            return Err(format!(
                "check_sec: output width mismatch `{s_out}` ({} bits) vs `{i_out}` ({} bits)",
                rs.width, ri.width
            ));
        }
        let s_rel = strip_top(&rs.name, Some(spec_top)).to_string();
        let i_rel = strip_top(&ri.name, Some(imp_top)).to_string();
        let lat = if setup.lec {
            0
        } else {
            setup
                .output_latency
                .get(&s_rel)
                .or_else(|| setup.output_latency.get(&i_rel))
                .copied()
                .unwrap_or(setup.latency)
        };
        targets.push(DualTarget {
            name: format!("{prefix}_{}", sanitize_ident(&i_rel)),
            kind,
            spec_sig: s_rel,
            imp_sig: i_rel,
            spec_ref: rs.node_ref,
            imp_ref: ri.node_ref,
            width: rs.width,
            latency: lat,
        });
    }

    if let Some(pat) = filter_name {
        targets.retain(|t| {
            crate::session::glob(pat, &t.name)
                || t.imp_sig == pat
                || t.imp_sig.split('$').next() == Some(pat)
        });
        init_mismatch_checks.retain(|c| {
            crate::session::glob(pat, &c.name)
                || c.imp_sig == pat
                || c.imp_sig.split('$').next() == Some(pat)
        });
    }
    if targets.is_empty() && init_mismatch_checks.is_empty() {
        return Err("check_sec -prove: no matched outputs or state keypoints to compare".into());
    }

    let skip_steps = if effective_reset.is_some() {
        if spec_half_cycle || imp_half_cycle {
            2
        } else {
            1
        }
    } else {
        0
    };
    let timeout = timeout_override.unwrap_or(s.time_limit);
    let active_engines = s.active_engines();
    let explicit_filter = !s.engine_filter.is_empty();
    std::fs::create_dir_all(&s.workdir).map_err(|e| format!("check_sec: {e}"))?;

    let mut checks = Vec::with_capacity(targets.len() + init_mismatch_checks.len());
    checks.extend(init_mismatch_checks);
    let lemma_hub = LemmaHub::is_enabled().then(|| Arc::new(LemmaHub::new()));
    let allow_polysec = (!explicit_filter || s.engine_filter.iter().any(|e| e == "polysec"))
        && s.certificates.is_none();
    for tgt in &targets {
        let miter_inp = DualMiterInputs {
            m_spec: &m_spec,
            spec_top,
            m_imp: &m_imp,
            imp_top,
            input_pairs: &input_pairs,
            state_pairs: &state_pairs,
            spec_x_meta,
            imp_x_meta,
            lec: setup.lec,
            skip_steps,
            spec_half_cycle,
            imp_half_cycle,
        };
        let full_miter = match setup.x_mode {
            SecXMode::CareSet => build_dual_rail_miter_btor2(&miter_inp, false, tgt)?,
            SecXMode::DualRail => build_dual_rail_miter_btor2(&miter_inp, true, tgt)?,
            _ => build_dual_miter_btor2(&miter_inp, tgt)?,
        };
        let (engine_btor, _) = informal_svlang::split_trace(&full_miter);
        let btor_path = s.workdir.join(format!("{}.btor2", tgt.name));
        let trace_btor_path = s.workdir.join(format!("{}.trace.btor2", tgt.name));
        std::fs::write(&btor_path, engine_btor).map_err(|e| format!("check_sec: {e}"))?;
        std::fs::write(&trace_btor_path, &full_miter).map_err(|e| format!("check_sec: {e}"))?;

        // Fast algebraic LEC path (RFC-008b PolySEC): closes wide arithmetic &
        // GF(2) datapath equivalence cones in microseconds with verified certs.
        if setup.lec
            && allow_polysec
            && !matches!(setup.x_mode, SecXMode::CareSet | SecXMode::DualRail)
        {
            let t_poly = Instant::now();
            let deadline = t_poly.checked_add(timeout);
            let stop_flag = Arc::clone(&s.stop);
            if crate::nextgen::try_polysec_equiv_until(engine_btor, &|| {
                stop_flag.load(std::sync::atomic::Ordering::Relaxed)
                    || deadline.is_some_and(|dl| Instant::now() >= dl)
            }) == Some(true)
            {
                let _ = std::fs::remove_file(&btor_path);
                let _ = std::fs::remove_file(&trace_btor_path);
                checks.push(SecCheck {
                    name: tgt.name.clone(),
                    kind: tgt.kind.to_string(),
                    spec_sig: tgt.spec_sig.clone(),
                    imp_sig: tgt.imp_sig.clone(),
                    width: tgt.width,
                    latency: tgt.latency,
                    status: SecStatus::Proven,
                    engine: Some("polysec".into()),
                    ms: t_poly.elapsed().as_millis(),
                    trace: None,
                });
                continue;
            }
        }

        let run = run_app_target(
            s,
            &btor_path,
            engine_btor,
            AppRunOpts {
                engines: &active_engines,
                explicit_filter,
                timeout,
                effort: s.effort,
                max_depth: s.max_trace_length,
                lemma_hub: lemma_hub.clone(),
                cache_tag: Some("sec"),
                cert_label: Some(&tgt.name),
                require_cert: false,
            },
        );
        let eng = run.winner_engine;
        let mut trace_path = None;
        let status = match run.verdict {
            Verdict::Safe => {
                let _ = std::fs::remove_file(&btor_path);
                let _ = std::fs::remove_file(&trace_btor_path);
                SecStatus::Proven
            }
            Verdict::Unsafe { mut depth } => {
                let witness = run.witness.as_deref();
                let has_arrays = engine_btor.contains(" sort array ");
                match s.write_trace(&tgt.name, &btor_path, witness, depth) {
                    Ok((path, d)) => {
                        depth.get_or_insert(d as u32);
                        trace_path = Some(path);
                        SecStatus::Cex { depth }
                    }
                    Err(Some(_)) if has_arrays => {
                        s.log(&format!(
                            "check_sec {}: bit-level VCD replay unavailable for unblasted Sort::Array miter; preserving word-level CEX",
                            tgt.name
                        ));
                        SecStatus::Cex { depth }
                    }
                    Err(Some(why)) => {
                        s.log(&format!(
                            "check_sec {}: counterexample did not replay ({why}); marked undetermined",
                            tgt.name
                        ));
                        SecStatus::Undetermined
                    }
                    Err(None) => SecStatus::Cex { depth },
                }
            }
            Verdict::Unknown { .. } => {
                let _ = std::fs::remove_file(&btor_path);
                let _ = std::fs::remove_file(&trace_btor_path);
                SecStatus::Undetermined
            }
        };
        checks.push(SecCheck {
            name: tgt.name.clone(),
            kind: tgt.kind.to_string(),
            spec_sig: tgt.spec_sig.clone(),
            imp_sig: tgt.imp_sig.clone(),
            width: tgt.width,
            latency: tgt.latency,
            status,
            engine: eng,
            ms: u128::from(run.wall_ms),
            trace: trace_path,
        });
    }

    Ok(checks)
}

/// Formats a tabular report of the current SEC/LEC setup and check verdicts.
pub fn format_report(state: &SecState) -> String {
    let mut out = String::new();
    if let Some(ref setup) = state.setup {
        let mode = if setup.lec { "LEC" } else { "SEC" };
        let x_suffix = if setup.x_mode == SecXMode::Free {
            String::new()
        } else {
            format!("   x_mode: {}", setup.x_mode.as_str())
        };
        let _ = writeln!(
            out,
            "mode: {mode}   spec: {}   imp: {}   latency: {}{x_suffix}",
            setup.spec_top.as_deref().unwrap_or("-"),
            setup.imp_top.as_deref().unwrap_or("-"),
            setup.latency,
        );
    }
    let _ = writeln!(
        out,
        "{:<24} {:<12} {:<24} {:<14} {:<14} detail",
        "check", "kind", "spec <-> imp", "status", "engine"
    );
    let _ = writeln!(out, "{}", "-".repeat(96));
    for c in &state.checks {
        let pair = if c.spec_sig == c.imp_sig {
            format!("{} [{}b]", c.spec_sig, c.width)
        } else {
            format!("{} <-> {} [{}b]", c.spec_sig, c.imp_sig, c.width)
        };
        let detail = match &c.status {
            SecStatus::Proven => {
                if c.latency > 0 {
                    format!(
                        "{:.2} s (equivalent @ +{} cyc)",
                        c.ms as f64 / 1000.0,
                        c.latency
                    )
                } else {
                    format!("{:.2} s (equivalent)", c.ms as f64 / 1000.0)
                }
            }
            SecStatus::Cex { depth } => {
                let tr = c
                    .trace
                    .as_deref()
                    .map(|p| format!(" [trace: {p}]"))
                    .unwrap_or_default();
                format!(
                    "mismatch at depth {} in {:.2} s{tr}",
                    depth.map_or("?".into(), |d| d.to_string()),
                    c.ms as f64 / 1000.0
                )
            }
            SecStatus::Error(msg) => msg.clone(),
            _ => String::new(),
        };
        let _ = writeln!(
            out,
            "{:<24} {:<12} {:<24} {:<14} {:<14} {}",
            c.name,
            c.kind,
            pair,
            c.status.word(),
            c.engine.as_deref().unwrap_or("-"),
            detail
        );
    }
    out
}
