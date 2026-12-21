//! Sound counter-jump abstraction transforms (`abstract -counter`).

use super::CounterAbstraction;
use crate::miter::parse_full_model;
use informal_ir::{Entry, Op, Sort};
use std::collections::HashMap;
use std::fmt::Write as _;

/// Formats active counter abstractions into a comma-separated summary string.
pub fn format_abstractions(abs: &[CounterAbstraction]) -> String {
    if abs.is_empty() {
        return String::new();
    }
    abs.iter()
        .map(|a| match a.threshold {
            Some(k) => format!("counter {} (threshold={k})", a.signal),
            None => format!("counter {} (free)", a.signal),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn bits_of_u64_msb_first(val: u64, width: u32) -> String {
    (0..width)
        .rev()
        .map(|bit| {
            if bit < 64 && ((val >> bit) & 1) == 1 {
                '1'
            } else {
                '0'
            }
        })
        .collect()
}

/// Applies sound over-approximate counter jump abstractions (`abstract -counter <sig> [-threshold K]`)
/// to a lowered Btor2 model (including any `; informal-trace-outputs` section).
pub fn apply_counter_abstractions(
    full_btor: &str,
    abstractions: &[CounterAbstraction],
    top: Option<&str>,
) -> Result<String, String> {
    if abstractions.is_empty() {
        return Ok(full_btor.to_string());
    }
    let m = parse_full_model(full_btor)?;

    // Resolve each abstraction's target `Op::State` line ID and BitVec width.
    let mut state_abs: HashMap<u32, &CounterAbstraction> = HashMap::new();
    for abs in abstractions {
        let mut cands = vec![abs.signal.clone()];
        if let Some(t) = top.filter(|t| !t.is_empty()) {
            if let Some(rest) = abs.signal.strip_prefix(t).and_then(|r| r.strip_prefix('.')) {
                cands.push(rest.to_string());
            } else {
                cands.push(format!("{t}.{}", abs.signal));
            }
        }
        let found = m.with_op(Op::State).find(|l| {
            l.symbol
                .as_deref()
                .is_some_and(|sym| cands.iter().any(|c| c == sym))
        });
        let Some(st_line) = found else {
            return Err(format!(
                "abstract -counter: state register `{}` not found in lowered model",
                abs.signal
            ));
        };
        let Some(_w) = st_line.sort.and_then(|sid| m.width(sid)) else {
            return Err(format!(
                "abstract -counter: `{}` is not a bit-vector register",
                abs.signal
            ));
        };
        state_abs.insert(st_line.id, abs);
    }

    let mut out = String::new();
    let mut next_id: u32 = 1;
    let mut alloc = || -> u32 {
        let id = next_id;
        next_id += 1;
        id
    };

    let mut sort_map: HashMap<u32, u32> = HashMap::new();
    let mut sort1: Option<u32> = None;
    for entry in m.entries() {
        if let Entry::Sort { id, sort, symbol } = entry {
            let sid = alloc();
            match *sort {
                Sort::BitVec(w) => {
                    let _ = write!(out, "{sid} sort bitvec {w}");
                    if w == 1 && sort1.is_none() {
                        sort1 = Some(sid);
                    }
                }
                Sort::Array { index, element } => {
                    let ix = sort_map[&index];
                    let el = sort_map[&element];
                    let _ = write!(out, "{sid} sort array {ix} {el}");
                }
            }
            if let Some(sym) = symbol {
                let _ = write!(out, " {sym}");
            }
            out.push('\n');
            sort_map.insert(*id, sid);
        }
    }
    let sort1 = match sort1 {
        Some(s1) => s1,
        None => {
            let s1 = alloc();
            let _ = writeln!(out, "{s1} sort bitvec 1");
            s1
        }
    };

    let mut node_map: HashMap<u32, u32> = HashMap::new();
    let mut trace_outputs: Vec<(i64, Option<String>)> = Vec::new();
    let tr = |arg: i64, map: &HashMap<u32, u32>| -> i64 {
        let base = arg.unsigned_abs() as u32;
        let mapped = map[&base] as i64;
        if arg < 0 {
            -mapped
        } else {
            mapped
        }
    };

    for l in m.lines() {
        if l.op == Op::Output {
            let mapped = tr(l.args[0], &node_map);
            trace_outputs.push((mapped, l.symbol.clone()));
            continue;
        }
        if l.op == Op::Next {
            let orig_st = l.args[0].unsigned_abs() as u32;
            if let Some(abs) = state_abs.get(&orig_st) {
                let orig_srt = l.sort.unwrap();
                let w = m.width(orig_srt).unwrap_or(1);
                let srt = sort_map[&orig_srt];
                let st_new = node_map[&orig_st];
                let orig_nxt = tr(l.args[1], &node_map);
                let clean: String = abs
                    .signal
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                    .collect();

                let jump_en = alloc();
                let _ = writeln!(out, "{jump_en} input {sort1} informal_abs_jump_{clean}");
                let mux_nxt = match abs.threshold {
                    Some(k) => {
                        let target_val = k.saturating_sub(1);
                        let bits = bits_of_u64_msb_first(target_val, w);
                        let c_id = alloc();
                        let _ = writeln!(out, "{c_id} const {srt} {bits}");
                        let below = alloc();
                        let _ = writeln!(out, "{below} ult {sort1} {st_new} {c_id}");
                        let do_jump = alloc();
                        let _ = writeln!(out, "{do_jump} and {sort1} {jump_en} {below}");
                        let mux = alloc();
                        let _ = writeln!(out, "{mux} ite {srt} {do_jump} {c_id} {orig_nxt}");
                        mux
                    }
                    None => {
                        let free_val = alloc();
                        let _ = writeln!(out, "{free_val} input {srt} informal_abs_val_{clean}");
                        let mux = alloc();
                        let _ = writeln!(out, "{mux} ite {srt} {jump_en} {free_val} {orig_nxt}");
                        mux
                    }
                };
                let nid = alloc();
                let _ = write!(out, "{nid} next {srt} {st_new} {mux_nxt}");
                if let Some(sym) = &l.symbol {
                    let _ = write!(out, " {sym}");
                }
                out.push('\n');
                node_map.insert(l.id, nid);
                continue;
            }
        }

        let nid = alloc();
        let _ = write!(out, "{nid} {}", l.op.name());
        if let Some(s) = l.sort {
            let _ = write!(out, " {}", sort_map[&s]);
        }
        if l.op == Op::Justice {
            let _ = write!(out, " {}", l.args.len());
        }
        for &a in &l.args {
            let _ = write!(out, " {}", tr(a, &node_map));
        }
        for n in &l.nums {
            let _ = write!(out, " {n}");
        }
        if let Some(sym) = &l.symbol {
            let _ = write!(out, " {sym}");
        }
        out.push('\n');
        node_map.insert(l.id, nid);
    }

    if !trace_outputs.is_empty() && full_btor.contains(informal_svlang::TRACE_MARKER) {
        let _ = writeln!(out, "{}", informal_svlang::TRACE_MARKER);
        for (arg, sym) in trace_outputs {
            let oid = alloc();
            let _ = write!(out, "{oid} output {arg}");
            if let Some(s) = sym {
                let _ = write!(out, " {s}");
            }
            out.push('\n');
        }
    }

    Ok(out)
}
