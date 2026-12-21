//! Formal cone-of-influence complexity analysis and blackbox assistant.

use super::{
    array_shape, collect_coi_nodes, is_helper_sym, is_wide_arith, owning_instance, BboxAdvice,
    BboxSuggestion, ComplexityReport, InstanceComplexity, PropertyComplexity,
};
use crate::miter::parse_full_model;
use crate::session::{Kind, Session};
use informal_ir::{Entry, Op};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

/// Computes COI complexity metrics across the design (or for a single `prop_filter`).
pub fn fv_complexity(
    s: &mut Session,
    prop_filter: Option<&str>,
) -> Result<ComplexityReport, String> {
    if !s.elaborated {
        s.elaborate(None)
            .map_err(|e| format!("get_fv_complexity: {e:#}"))?;
    }
    let top = s.design.top.clone().unwrap_or_default();
    let task = s.current_task.clone();
    let (full_btor, _) = s.lower_for_coverage(&task, false, false)?;
    let m = parse_full_model(&full_btor)?;

    let mut next_map: HashMap<u32, Vec<u32>> = HashMap::new();
    for l in m.lines().filter(|l| matches!(l.op, Op::Next | Op::Init)) {
        if l.args.len() >= 2 {
            next_map
                .entry(l.args[0].unsigned_abs() as u32)
                .or_default()
                .push(l.args[1].unsigned_abs() as u32);
        }
    }

    // Collect property target roots (`bad` + `justice`, skipping `:precondition` / `:witness`).
    let mut prop_targets: Vec<(String, u32)> = Vec::new();
    for l in m.lines().filter(|l| matches!(l.op, Op::Bad | Op::Justice)) {
        let Some(sym) = l.symbol.as_deref() else {
            continue;
        };
        if sym.contains(':') {
            continue;
        }
        if let Some(pat) = prop_filter {
            if !crate::session::glob(pat, sym) && !sym.ends_with(&format!(".{pat}")) && sym != pat {
                continue;
            }
        }
        if let Some(&arg) = l.args.first() {
            prop_targets.push((sym.to_string(), arg.unsigned_abs() as u32));
        }
    }
    if prop_filter.is_some() && prop_targets.is_empty() {
        return Err(format!(
            "get_fv_complexity: no compiled property matching `{}`",
            prop_filter.unwrap_or_default()
        ));
    }

    let inst_map: BTreeMap<String, String> = if s.hierarchy.is_empty() {
        [(top.clone(), top.clone())].into_iter().collect()
    } else {
        s.hierarchy
            .iter()
            .map(|i| (i.path.clone(), i.module.clone()))
            .collect()
    };
    let inst_paths: Vec<&str> = inst_map.keys().map(String::as_str).collect();

    // Map node -> nearest symbolic output/state owner for attributing anonymous wide-arith ops.
    let mut node_inst: HashMap<u32, &str> = HashMap::new();
    for l in m.lines() {
        if matches!(l.op, Op::State | Op::Input) {
            if let Some(sym) = l.symbol.as_deref() {
                if !is_helper_sym(sym) {
                    let owner = owning_instance(sym, &inst_paths, &top);
                    node_inst.insert(l.id, owner);
                }
            }
        } else if l.op == Op::Output {
            if let (Some(&arg), Some(sym)) = (l.args.first(), l.symbol.as_deref()) {
                if !is_helper_sym(sym) {
                    let owner = owning_instance(sym, &inst_paths, &top);
                    node_inst.entry(arg.unsigned_abs() as u32).or_insert(owner);
                }
            }
        }
    }
    // Also attribute anonymous `Next` RHS cones (like `x * y` feeding `u_mul.prod_q`) to the register's instance.
    for l in m.with_op(Op::Next) {
        if l.args.len() >= 2 {
            let st_id = l.args[0].unsigned_abs() as u32;
            let nxt_id = l.args[1].unsigned_abs() as u32;
            if let Some(&own) = node_inst.get(&st_id) {
                if own != top {
                    node_inst.entry(nxt_id).or_insert(own);
                }
            }
        }
    }
    // Propagate instance ownership across unnamed internal nodes.
    for entry in m.entries().iter().rev() {
        let Entry::Line(l) = entry else { continue };
        if let Some(&own) = node_inst.get(&l.id) {
            if own != top {
                for &a in &l.args {
                    node_inst.entry(a.unsigned_abs() as u32).or_insert(own);
                }
            }
        }
    }
    for l in m.lines() {
        if !node_inst.contains_key(&l.id) {
            for &a in &l.args {
                if let Some(&own) = node_inst.get(&(a.unsigned_abs() as u32)) {
                    if own != top {
                        node_inst.insert(l.id, own);
                        break;
                    }
                }
            }
        }
    }

    let summarize_cone =
        |cone: &HashSet<u32>| -> (usize, u64, usize, u64, usize, u64, usize, u32, u64) {
            let mut flops = 0usize;
            let mut flop_bits = 0u64;
            let mut inputs = 0usize;
            let mut input_bits = 0u64;
            let mut memories = 0usize;
            let mut memory_bits = 0u64;
            let mut wide_arith = 0usize;
            let mut max_wide_w = 0u32;
            let mut max_mem_words = 0u64;

            for &nid in cone {
                let Some(l) = m.line(nid) else { continue };
                match l.op {
                    Op::State => {
                        let sym = l.symbol.as_deref().unwrap_or("");
                        if is_helper_sym(sym) {
                            continue;
                        }
                        if let Some(sid) = l.sort {
                            if let Some(w) = m.width(sid) {
                                flops += 1;
                                flop_bits += u64::from(w);
                            } else if let Some((words, dw)) = array_shape(&m, sid) {
                                memories += 1;
                                memory_bits =
                                    memory_bits.saturating_add(words.saturating_mul(u64::from(dw)));
                                max_mem_words = max_mem_words.max(words);
                            }
                        }
                    }
                    Op::Input => {
                        let sym = l.symbol.as_deref().unwrap_or("");
                        if is_helper_sym(sym) {
                            continue;
                        }
                        if let Some(w) = l.sort.and_then(|sid| m.width(sid)) {
                            inputs += 1;
                            input_bits += u64::from(w);
                        }
                    }
                    op if is_wide_arith(op) => {
                        if let Some(w) = l.sort.and_then(|sid| m.width(sid)) {
                            if w >= 16 {
                                wide_arith += 1;
                                max_wide_w = max_wide_w.max(w);
                            }
                        }
                    }
                    _ => {}
                }
            }
            (
                flops,
                flop_bits,
                inputs,
                input_bits,
                memories,
                memory_bits,
                wide_arith,
                max_wide_w,
                max_mem_words,
            )
        };

    let mut prop_reports = Vec::with_capacity(prop_targets.len());
    for (pname, root) in &prop_targets {
        let cone = collect_coi_nodes(&m, &[*root], &next_map);
        let (flops, flop_bits, inputs, input_bits, memories, memory_bits, wide_arith, _, _) =
            summarize_cone(&cone);
        prop_reports.push(PropertyComplexity {
            property: pname.clone(),
            flops,
            flop_bits,
            inputs,
            input_bits,
            memories,
            memory_bits,
            wide_arith,
        });
    }

    // Overall COI: union of selected properties (or all lines when design has no properties yet).
    let active_nodes: HashSet<u32> = if prop_targets.is_empty() {
        m.lines().map(|l| l.id).collect()
    } else {
        let roots: Vec<u32> = prop_targets.iter().map(|(_, r)| *r).collect();
        collect_coi_nodes(&m, &roots, &next_map)
    };

    let (
        total_flops,
        total_flop_bits,
        total_inputs,
        total_input_bits,
        total_memories,
        total_memory_bits,
        wide_arith_ops,
        max_wide_arith_width,
        max_memory_words,
    ) = summarize_cone(&active_nodes);

    let mut inst_acc: BTreeMap<&str, InstanceComplexity> = inst_map
        .iter()
        .map(|(p, mname)| {
            (
                p.as_str(),
                InstanceComplexity {
                    instance: p.clone(),
                    module: mname.clone(),
                    flops: 0,
                    flop_bits: 0,
                    memories: 0,
                    memory_bits: 0,
                    wide_arith: 0,
                },
            )
        })
        .collect();

    for &nid in &active_nodes {
        let Some(l) = m.line(nid) else { continue };
        let owner = node_inst.get(&nid).copied().unwrap_or(top.as_str());
        let Some(entry) = inst_acc.get_mut(owner) else {
            continue;
        };
        match l.op {
            Op::State => {
                let sym = l.symbol.as_deref().unwrap_or("");
                if is_helper_sym(sym) {
                    continue;
                }
                if let Some(sid) = l.sort {
                    if let Some(w) = m.width(sid) {
                        entry.flops += 1;
                        entry.flop_bits += u64::from(w);
                    } else if let Some((words, dw)) = array_shape(&m, sid) {
                        entry.memories += 1;
                        entry.memory_bits = entry
                            .memory_bits
                            .saturating_add(words.saturating_mul(u64::from(dw)));
                    }
                }
            }
            op if is_wide_arith(op) => {
                if let Some(w) = l.sort.and_then(|sid| m.width(sid)) {
                    if w >= 16 {
                        entry.wide_arith += 1;
                    }
                }
            }
            _ => {}
        }
    }

    let mut instances: Vec<InstanceComplexity> = inst_acc.into_values().collect();
    instances.sort_by(|a, b| {
        (b.flop_bits + b.memory_bits, b.wide_arith)
            .cmp(&(a.flop_bits + a.memory_bits, a.wide_arith))
    });

    Ok(ComplexityReport {
        top,
        total_flops,
        total_flop_bits,
        total_inputs,
        total_input_bits,
        total_memories,
        total_memory_bits,
        wide_arith_ops,
        max_wide_arith_width,
        max_memory_words,
        instances,
        properties: prop_reports,
    })
}

/// Formats a [`ComplexityReport`] into a human-readable summary table.
pub fn format_complexity(r: &ComplexityReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "COI complexity ({}): {} flops ({} bits), {} inputs ({} bits), {} memories ({} bits), {} wide arith ops (>=16b)",
        r.top,
        r.total_flops,
        r.total_flop_bits,
        r.total_inputs,
        r.total_input_bits,
        r.total_memories,
        r.total_memory_bits,
        r.wide_arith_ops
    );
    let _ = writeln!(
        out,
        "{:<32} {:<18} {:>7} {:>10} {:>6} {:>10} {:>10}",
        "instance", "module", "flops", "flop_bits", "mems", "mem_bits", "wide_arith"
    );
    let _ = writeln!(out, "{}", "-".repeat(98));
    for inst in &r.instances {
        let _ = writeln!(
            out,
            "{:<32} {:<18} {:>7} {:>10} {:>6} {:>10} {:>10}",
            inst.instance,
            inst.module,
            inst.flops,
            inst.flop_bits,
            inst.memories,
            inst.memory_bits,
            inst.wide_arith
        );
    }
    if !r.properties.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "{:<32} {:>7} {:>10} {:>7} {:>10} {:>6} {:>10}",
            "property", "flops", "flop_bits", "inputs", "in_bits", "mems", "wide_arith"
        );
        let _ = writeln!(out, "{}", "-".repeat(88));
        for p in &r.properties {
            let _ = writeln!(
                out,
                "{:<32} {:>7} {:>10} {:>7} {:>10} {:>6} {:>10}",
                p.property, p.flops, p.flop_bits, p.inputs, p.input_bits, p.memories, p.wide_arith
            );
        }
    }
    out
}

/// Recommends (and optionally applies) instance blackboxing and multiplier/memory auto-boxing.
pub fn blackbox_assistant(
    s: &mut Session,
    threshold_bits: u64,
    apply: bool,
) -> Result<BboxAdvice, String> {
    let rep = fv_complexity(s, None)?;
    let top_prefix = format!("{}.", rep.top);
    let mut suggestions: Vec<BboxSuggestion> = Vec::new();

    // 1. Sub-instances exceeding `threshold_bits` or containing wide datapath multipliers.
    for inst in &rep.instances {
        if inst.instance == rep.top {
            continue;
        }
        let impact = inst.flop_bits.saturating_add(inst.memory_bits);
        if impact >= threshold_bits || inst.wide_arith > 0 {
            let rel = inst
                .instance
                .strip_prefix(&top_prefix)
                .unwrap_or(&inst.instance)
                .to_string();
            // Do not auto-box an instance that owns active RTL assertions unless user manually boxes it.
            let owns_assert = s.props.iter().any(|p| {
                p.rtl
                    && p.enabled
                    && p.kind == Kind::Assert
                    && p.name.starts_with(&format!("{}.", inst.instance))
            });
            let reason = format!(
                "{} ({}) contributes {} flop bits, {} memory bits, and {} wide arithmetic ops{}",
                rel,
                inst.module,
                inst.flop_bits,
                inst.memory_bits,
                inst.wide_arith,
                if owns_assert {
                    " [contains RTL assertions: review before boxing]"
                } else {
                    ""
                }
            );
            suggestions.push(BboxSuggestion {
                kind: if owns_assert {
                    "instance_review"
                } else {
                    "instance"
                },
                command: format!("elaborate -bbox_i {{{rel}}}"),
                target: rel,
                reason,
                impact_bits: impact.max(inst.wide_arith as u64 * 16),
            });
        }
    }

    // 2. Wide arithmetic (`-bbox_mul`).
    if rep.wide_arith_ops > 0 && s.design.bbox_mul.is_none() {
        suggestions.push(BboxSuggestion {
            kind: "multiplier",
            target: "16".into(),
            command: "elaborate -bbox_mul 16".into(),
            reason: format!(
                "{} wide arithmetic operator(s) (up to {} bits) in COI",
                rep.wide_arith_ops, rep.max_wide_arith_width
            ),
            impact_bits: u64::from(rep.max_wide_arith_width) * rep.wide_arith_ops as u64,
        });
    }

    // 3. Large memories (`-bbox_a`).
    if rep.total_memories > 0
        && (rep.total_memory_bits >= threshold_bits || rep.max_memory_words >= 64)
        && s.design.bbox_a.is_none()
    {
        let min_words = if let Some(d) = &s.elab {
            d.stats
                .as_ref()
                .and_then(|st| st.memories.iter().map(|m| m.words).min())
                .unwrap_or(rep.max_memory_words)
        } else {
            rep.max_memory_words
        }
        .max(1);
        suggestions.push(BboxSuggestion {
            kind: "memory",
            target: min_words.to_string(),
            command: format!("elaborate -bbox_a {min_words}"),
            reason: format!(
                "{} memory array(s) ({} total bits, up to {} words) in COI",
                rep.total_memories, rep.total_memory_bits, rep.max_memory_words
            ),
            impact_bits: rep.total_memory_bits,
        });
    }

    suggestions.sort_by_key(|a| std::cmp::Reverse(a.impact_bits));

    if apply && !suggestions.is_empty() {
        let mut changed = false;
        for sug in &suggestions {
            match sug.kind {
                "instance" => {
                    if !s.design.bbox_instances.contains(&sug.target) {
                        s.design.bbox_instances.push(sug.target.clone());
                        changed = true;
                    }
                }
                "multiplier" if s.design.bbox_mul.is_none() => {
                    s.design.bbox_mul = Some(16);
                    changed = true;
                }
                "memory" if s.design.bbox_a.is_none() => {
                    if let Ok(n) = sug.target.parse::<usize>() {
                        s.design.bbox_a = Some(n);
                        changed = true;
                    }
                }
                _ => {}
            }
        }
        if changed {
            s.elaborate(None)
                .map_err(|e| format!("blackbox_assistant -apply: {e:#}"))?;
        }
    }

    Ok(BboxAdvice {
        threshold_bits,
        applied: apply,
        suggestions,
    })
}

/// Formats [`BboxAdvice`] recommendations as readable lines for the CLI/MCP output.
pub fn format_bbox_advice(adv: &BboxAdvice) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "blackbox_assistant (threshold={} bits, applied={}): {} recommendation(s)",
        adv.threshold_bits,
        adv.applied,
        adv.suggestions.len()
    );
    for s in &adv.suggestions {
        let _ = writeln!(out, "  [{}] {}  -- {}", s.kind, s.command, s.reason);
    }
    out
}
