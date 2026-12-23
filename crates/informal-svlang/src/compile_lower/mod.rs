//! Design compilation, reset/property lowering, and Btor2 model construction.
//!
//! Coordinates `svlang::Driver` construction, netlist statistics collection,
//! RTL and command-line SVA property compilation (delegated to `properties`),
//! reset expression binding, and Btor2 model emission with trace alias outputs.

mod properties;

pub(crate) use properties::{immediate_checks, property_options, rtl_properties};

use crate::types::{ClockInfo, DesignStats, MemoryInfo, ResetInfo, RtlProperty, TRACE_MARKER};
use crate::Request;
use svlang::btor2;
use svlang::netlist::{Netlist, NetlistDiag};

/// Reset length and property skip-cycle schedule for a Btor2 lowering pass.
pub(crate) struct ModelTiming<'a> {
    /// Number of Btor2 steps to hold the reset expression active.
    pub reset_steps: u32,
    /// Global initial cycles to skip for property attempts.
    pub skip_cycles: u32,
    /// Per-clock-edge `(input, posedge, ticks)` skip overrides.
    pub clock_skips: &'a [(String, bool, u32)],
}

pub(crate) fn driver(req: &Request) -> svlang::Driver {
    let mut d = svlang::Driver::new();
    for (k, v) in &req.defines {
        d = d.define(k.clone(), v.clone());
    }
    for i in &req.incdirs {
        d = d.include_dir(i.clone());
    }
    if let Some(t) = &req.top {
        d = d.top(t.clone());
    }
    for (k, v) in &req.params {
        d = d.param(k.clone(), v.clone());
    }
    for f in &req.files {
        d = d.add_file(f.clone());
    }
    if !req.library_dirs.is_empty() || !req.library_files.is_empty() {
        let mut lib_args: Vec<String> = Vec::new();
        for dir in &req.library_dirs {
            lib_args.push("-y".into());
            lib_args.push(dir.display().to_string());
        }
        for file in &req.library_files {
            lib_args.push("-v".into());
            lib_args.push(file.display().to_string());
        }
        if !req.library_exts.is_empty() {
            lib_args.push(format!("+libext+{}", req.library_exts.join("+")));
        }
        let _ = d.add_args(&lib_args);
    }
    if !req.black_box_modules.is_empty() {
        d = d.black_box_modules(req.black_box_modules.clone());
    }
    d
}

/// For constructs a user may choose to lower under a 2-state assumption: how.
pub(crate) fn hint(message: &str) -> &'static str {
    if message.contains("$isunknown") {
        " (`set_lowering isunknown_is_false on` lowers $isunknown as 0)"
    } else if message.contains("$countbits with x/z") {
        " (`set_lowering isunknown_is_false on` treats x/z control bits as matching 0 bits)"
    } else if message.contains("case equality (=== / !==) against X/Z literal") {
        " (`set_lowering isunknown_is_false on` treats X/Z comparisons as false/true in 2-state)"
    } else if message.contains("case equality (=== / !==) on 4-state values") {
        " (`set_lowering strict_case_eq off` lowers known-operand === / !== in 2-state)"
    } else if message.contains("immediate assertion on a non-constant value inside initial block") {
        " (`set_lowering skip_initial_checks on` leaves such checks out)"
    } else {
        ""
    }
}

pub(crate) fn show(d: &NetlistDiag) -> String {
    if d.file.is_empty() {
        d.message.clone()
    } else {
        format!("{}:{}: {}", d.file, d.loc.line, d.message)
    }
}

/// The value of the reset condition `text`, an expression in the top
/// module's scope, in `nl`. Lowering it may re-index the netlist's values,
/// so nothing else may be added to `nl` after this.
fn reset_value(
    comp: &svlang::Compilation,
    design: &svlang::ElaboratedDesign,
    nl: &mut Netlist,
    text: &str,
    isunknown_is_false: bool,
) -> Result<svlang::netlist::ValueId, String> {
    let said = |ds: Vec<String>| format!("reset {{{text}}}: {}", ds.join("; "));
    let mut arena = svlang::ExprArena::new();
    let top = nl.top.clone();
    let prop = comp
        .bind_property_in_scope(design, &top, &format!("({text})"), &mut arena)
        .map_err(|ds| said(ds.into_iter().map(|d| d.message).collect()))?;
    let svlang::PropExpr::Seq(svlang::SeqExpr::Bool(e)) = prop.expr else {
        return Err(said(vec!["not a boolean expression".into()]));
    };
    let pairs = nl
        .lower_external_property_with_options(
            comp.trees(),
            design,
            &arena,
            &prop,
            false,
            isunknown_is_false,
        )
        .map_err(|ds| said(ds.into_iter().map(|d| d.message).collect()))?;
    pairs
        .into_iter()
        .find(|(id, _)| *id == e)
        .map(|(_, v)| v)
        .ok_or_else(|| said(vec!["the expression was not lowered".into()]))
}

/// One model of `base`: the properties compiled, the reset applied and the
/// netlist written, with the reset's length and the cycles left out of the
/// properties as given, polling `cancel` between stages.
pub(crate) fn model_cancel(
    req: &Request,
    comp: &svlang::Compilation,
    design: &svlang::ElaboratedDesign,
    base: &Netlist,
    timing: &ModelTiming<'_>,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<(btor2::Model, Vec<RtlProperty>), Vec<String>> {
    let cancelled = || cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::SeqCst));
    if cancelled() {
        return Err(vec!["cancelled".into()]);
    }
    let mut nl = base.clone();
    if req.branch_covers {
        nl.add_branch_covers(timing.skip_cycles);
    }
    if req.toggle_covers {
        nl.add_toggle_covers(timing.skip_cycles);
    }
    if req.tristate_contention_checks || req.tristate_floating_checks {
        nl.add_tristate_checks(
            req.tristate_contention_checks,
            req.tristate_floating_checks,
            timing.skip_cycles,
        );
    }
    if cancelled() {
        return Err(vec!["cancelled".into()]);
    }
    crate::ieee_extra::procedural_checker_enables(comp, design, &mut nl, req.isunknown_is_false)
        .map_err(|e| vec![e])?;
    let mut prop_opts = property_options(
        timing.skip_cycles,
        timing.clock_skips,
        req.precondition_covers,
        req.witness_covers,
    );
    prop_opts.isunknown_is_false = req.isunknown_is_false;
    let mut properties = rtl_properties(comp.trees(), &mut nl, &prop_opts);
    if cancelled() {
        return Err(vec!["cancelled".into()]);
    }
    if req.precondition_covers {
        properties::synthesize_missing_rtl_preconditions(
            comp,
            design,
            &mut nl,
            &properties,
            timing.skip_cycles,
            timing.clock_skips,
            req.isunknown_is_false,
        );
    }
    if req.verify_initial_checks {
        crate::ieee_extra::initial_time0_checks(comp, design, &mut nl, req.isunknown_is_false)
            .map_err(|e| vec![e])?;
    }
    // The labelled immediate assertions are targets of the model too, under
    // their labels (the ones that cannot be listed were reported at compile).
    immediate_checks(comp.trees(), &nl, &mut properties);
    properties.extend(
        properties::command_properties(comp, design, &mut nl, &req.properties, &prop_opts, cancel)
            .map_err(|e| vec![e])?,
    );
    if cancelled() {
        return Err(vec!["cancelled".into()]);
    }
    // Leaving an assumption out would make the model weaker than the design says.
    let lost: Vec<String> = properties
        .iter()
        .filter(|p| p.kind == "assume")
        .filter_map(|p| match (&p.unsupported, &p.error) {
            (Some(why), _) => Some(format!(
                "not supported yet: assumption {} uses {why}",
                p.name
            )),
            (None, Some(e)) => Some(format!("assumption {}: {e}", p.name)),
            (None, None) => None,
        })
        .collect();
    if !lost.is_empty() {
        return Err(lost);
    }
    let mut options = btor2::Options::default();
    // Never allow SVLANG_BTOR2_ZERO_INIT=1 in the ambient environment to silently
    // zero-initialize non-resettable registers in formal models; only honor explicit
    // `reset -non_resettable_regs 0|1|x` via `req.non_resettable_regs`.
    options.zero_init = false;
    options.non_resettable_init = match req.non_resettable_regs {
        crate::types::NonResettableRegs::X => btor2::NonResettableInit::Free,
        crate::types::NonResettableRegs::Zero => btor2::NonResettableInit::Zero,
        crate::types::NonResettableRegs::One => btor2::NonResettableInit::One,
    };
    options.trace_outputs = req.trace_outputs;
    options.trace_marker = TRACE_MARKER.into();
    options.name_prefix = "informal".into();
    options.covers = req.cover_targets;
    options.x_is_zero |= req.x_is_zero;
    options.case_eq_mode = if req.strict_case_eq {
        btor2::CaseEqMode::Reject
    } else if req.isunknown_is_false {
        btor2::CaseEqMode::TwoStateAll
    } else {
        btor2::CaseEqMode::TwoStateKnown
    };
    // A design on both edges of its clock gets two model steps per cycle.
    options.both_edges = true;
    options.clocks = req
        .clocks
        .iter()
        .map(|(input, half_period, phase)| btor2::Clock {
            input: input.clone(),
            half_period: *half_period,
            phase: *phase,
        })
        .collect();
    if let Some(text) = &req.reset {
        let value = reset_value(comp, design, &mut nl, text, req.isunknown_is_false)
            .map_err(|e| vec![e])?;
        options.reset = Some(btor2::Reset {
            value,
            steps: timing.reset_steps,
        });
    }
    let mut m = btor2::write(&nl, &options).map_err(|e| {
        let msg = e.to_string();
        vec![format!("{msg}{}", hint(&msg))]
    })?;
    if req.trace_outputs {
        append_alias_trace_outputs(&nl, &mut m.btor2);
    }
    Ok((m, properties))
}

/// Emits `output <nid> <alias>` lines in the trace section for nets/ports in
/// `nl.traces` that alias an `input` or `state` node under a different name
/// (e.g. `assign out_port = reg_q;`), which `svlang::btor2` omits because the
/// underlying value is already a named register or primary input.
fn append_alias_trace_outputs(nl: &Netlist, btor2: &mut String) {
    use std::collections::{HashMap, HashSet};
    use std::fmt::Write as _;
    use svlang::netlist::ValueKind;

    let sym_clean = |s: &str| -> String {
        s.chars()
            .map(|c| if c.is_whitespace() { '_' } else { c })
            .collect()
    };

    let mut max_id = 0u32;
    let mut sym_to_nid: HashMap<String, u32> = HashMap::new();
    let mut emitted: HashSet<String> = HashSet::new();
    for line in btor2.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with(';') {
            continue;
        }
        let mut toks = trimmed.split_whitespace();
        let Some(id_tok) = toks.next() else { continue };
        let Ok(nid) = id_tok.parse::<u32>() else {
            continue;
        };
        max_id = max_id.max(nid);
        let Some(op) = toks.next() else { continue };
        match op {
            "input" | "state" => {
                let _sort = toks.next();
                if let Some(sym) = toks.next() {
                    sym_to_nid.insert(sym.to_string(), nid);
                    emitted.insert(sym.to_string());
                }
            }
            "output" => {
                let _arg = toks.next();
                if let Some(sym) = toks.next() {
                    emitted.insert(sym.to_string());
                }
            }
            _ => {}
        }
    }

    let mut aliases: Vec<(String, u32)> = Vec::new();
    for t in &nl.traces {
        let alias = sym_clean(&t.name);
        if emitted.contains(&alias) {
            continue;
        }
        let canon = match nl.value(t.value).kind {
            ValueKind::Input(i) => {
                let raw = &nl.inputs[i].name;
                let full = if nl.top.is_empty() || raw.starts_with(&format!("{}.", nl.top)) {
                    raw.clone()
                } else {
                    format!("{}.{raw}", nl.top)
                };
                Some(sym_clean(&full))
            }
            ValueKind::StateOut(s) => Some(sym_clean(&nl.states[s.0 as usize].name)),
            _ => None,
        };
        if let Some(c) = canon.filter(|c| c != &alias) {
            if let Some(&nid) = sym_to_nid.get(&c) {
                aliases.push((alias, nid));
            }
        }
    }
    aliases.sort_by(|a, b| a.0.cmp(&b.0));
    aliases.dedup_by(|a, b| a.0 == b.0);
    for (alias, nid) in aliases {
        max_id += 1;
        let _ = writeln!(btor2, "{max_id} output {nid} {alias}");
    }
}

/// Count what `nl` holds (before its properties are compiled, which adds
/// registers of their own).
pub(crate) fn design_stats(nl: &Netlist) -> DesignStats {
    use svlang::netlist::ValueKind;
    let name_of = |id: svlang::netlist::ValueId| -> String {
        let v = nl.value(id);
        match (&v.name, &v.kind) {
            (Some(n), _) => n.clone(),
            (None, ValueKind::Input(i)) => nl.inputs[*i].name.clone(),
            _ => format!("(expression {})", id.0),
        }
    };
    let mut st = DesignStats {
        inputs: nl.inputs.len(),
        input_bits: nl.inputs.iter().map(|p| u64::from(p.width)).sum(),
        outputs: nl.outputs.len(),
        output_bits: nl.outputs.iter().map(|p| u64::from(p.width)).sum(),
        undriven: nl.undriven.len(),
        ..Default::default()
    };
    let clock_use = |st: &mut DesignStats, c: &svlang::netlist::ClockSpec| {
        let signal = name_of(c.signal);
        let edge = c.edge.as_str().to_string();
        match st.clocks.iter_mut().find(|k| k.signal == signal) {
            Some(k) => {
                k.registers += 1;
                if !k.edges.contains(&edge) {
                    k.edges.push(edge);
                }
            }
            None => st.clocks.push(ClockInfo {
                signal,
                edges: vec![edge],
                registers: 1,
            }),
        }
    };
    for r in &nl.states {
        if r.name.contains("._sva_") {
            continue;
        }
        if r.latch_enable.is_some() {
            st.latches += 1;
            st.latch_bits += u64::from(r.width);
        } else {
            st.flops += 1;
            st.flop_bits += u64::from(r.width);
        }
        if let Some(c) = &r.clock {
            clock_use(&mut st, c);
        }
        if let Some(a) = &r.async_reset {
            let signal = name_of(a.signal);
            match st
                .resets
                .iter_mut()
                .find(|k| k.signal == signal && k.active_high == a.active_high)
            {
                Some(k) => k.registers += 1,
                None => st.resets.push(ResetInfo {
                    signal,
                    active_high: a.active_high,
                    registers: 1,
                }),
            }
        }
    }
    // A memory's write ports count as registers on their clocks.
    for w in nl.memories.iter().flat_map(|m| &m.writes) {
        if let Some(c) = &w.clock {
            clock_use(&mut st, c);
        }
    }
    st.memories = nl
        .memories
        .iter()
        .map(|m| MemoryInfo {
            name: m.name.clone(),
            words: u64::from(m.depth),
            width: m.width,
        })
        .collect();
    st
}
