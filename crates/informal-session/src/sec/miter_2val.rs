//! Two-value word-level BTOR2 dual-design miter builder for SEC and LEC.

use super::{
    is_internal_helper, is_model_reset_constraint, sanitize_ident, state_sort_key, strip_top,
    DualMiterInputs, DualTarget, StateSortKey,
};
use informal_ir::{Entry, Model, Op, Sort};
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

pub(super) fn build_dual_miter_btor2(
    inp: &DualMiterInputs<'_>,
    target: &DualTarget,
) -> Result<String, String> {
    let DualMiterInputs {
        m_spec,
        spec_top,
        m_imp,
        imp_top,
        input_pairs,
        state_pairs,
        spec_x_meta,
        imp_x_meta,
        lec,
        skip_steps,
        spec_half_cycle,
        imp_half_cycle,
    } = *inp;
    let mut spec_init_states: HashSet<u32> = HashSet::new();
    for l in m_spec.with_op(Op::Init) {
        if let Some(&st) = l.args.first() {
            spec_init_states.insert(st.unsigned_abs() as u32);
        }
    }
    let mut imp_init_states: HashSet<u32> = HashSet::new();
    for l in m_imp.with_op(Op::Init) {
        if let Some(&st) = l.args.first() {
            imp_init_states.insert(st.unsigned_abs() as u32);
        }
    }

    let imp_to_shared_in: HashMap<u32, u32> = input_pairs.iter().map(|&(s, i, _)| (i, s)).collect();
    let spec_shared_in_name: HashMap<u32, &str> = input_pairs
        .iter()
        .map(|(s, _, n)| (*s, n.as_str()))
        .collect();

    let spec_kp_state: HashMap<u32, &str> = state_pairs
        .iter()
        .map(|(s, _, n)| (*s, n.as_str()))
        .collect();
    let imp_to_spec_state: HashMap<u32, u32> =
        state_pairs.iter().map(|&(s, i, _)| (i, s)).collect();

    let mut out = String::new();
    let mut next_id: u32 = 1;
    let mut alloc = || -> u32 {
        let id = next_id;
        next_id += 1;
        id
    };

    let mut bv_sort_by_width: HashMap<u32, u32> = HashMap::new();
    let mut arr_sort_cache: HashMap<(u32, u32), u32> = HashMap::new();
    let ensure_bv = |w: u32,
                     out: &mut String,
                     bv_map: &mut HashMap<u32, u32>,
                     alloc: &mut dyn FnMut() -> u32|
     -> u32 {
        if let Some(&sid) = bv_map.get(&w) {
            return sid;
        }
        let sid = alloc();
        let _ = writeln!(out, "{sid} sort bitvec {w}");
        bv_map.insert(w, sid);
        sid
    };

    let mut map_sorts = |m: &Model| -> Result<HashMap<u32, u32>, String> {
        let mut smap = HashMap::new();
        for entry in m.entries() {
            if let Entry::Sort { id, sort, .. } = entry {
                let new_sid = match *sort {
                    Sort::BitVec(w) => ensure_bv(w, &mut out, &mut bv_sort_by_width, &mut alloc),
                    Sort::Array { index, element } => {
                        let ix = *smap
                            .get(&index)
                            .ok_or_else(|| format!("sec: missing index sort {index}"))?;
                        let el = *smap
                            .get(&element)
                            .ok_or_else(|| format!("sec: missing element sort {element}"))?;
                        if let Some(&cached) = arr_sort_cache.get(&(ix, el)) {
                            cached
                        } else {
                            let sid = alloc();
                            let _ = writeln!(out, "{sid} sort array {ix} {el}");
                            arr_sort_cache.insert((ix, el), sid);
                            sid
                        }
                    }
                };
                smap.insert(*id, new_sid);
            }
        }
        Ok(smap)
    };

    let sort_spec = map_sorts(m_spec)?;
    let sort_imp = map_sorts(m_imp)?;
    let sort1 = ensure_bv(1, &mut out, &mut bv_sort_by_width, &mut alloc);
    let sort_target = if !lec && target.latency > 0 {
        Some(ensure_bv(
            target.width,
            &mut out,
            &mut bv_sort_by_width,
            &mut alloc,
        ))
    } else {
        None
    };

    let mut map_s: HashMap<u32, u32> = HashMap::new();
    let mut map_i: HashMap<u32, u32> = HashMap::new();
    let mut pending_next: Vec<(u32, u32, i64)> = Vec::new();
    let mut constraints: Vec<i64> = Vec::new();
    let mut trace_outputs: Vec<(i64, String)> = Vec::new();

    // When one design runs in single-cycle mode (1 step/cycle) and the other runs in
    // half-cycle mode (2 steps/cycle, e.g., ICG clock-gated RTL), gate the 1-step side's
    // state updates on even steps (`half_en = 1, 0, 1, 0, ...`, matching posedge steps
    // where `clk` transitions `0 -> 1`) and drop its 1-step reset constraint in favor of
    // the 2-step side's full-period reset constraint.
    let align_spec_to_half = !lec && !spec_half_cycle && imp_half_cycle;
    let align_imp_to_half = !lec && spec_half_cycle && !imp_half_cycle;
    let any_half_cycle = !lec && (spec_half_cycle || imp_half_cycle);
    let half_en: Option<u32> = if any_half_cycle {
        let o1 = alloc();
        let _ = writeln!(out, "{o1} one {sort1}");
        let st = alloc();
        let _ = writeln!(out, "{st} state {sort1} informal_sec_half_en");
        let ini = alloc();
        let _ = writeln!(out, "{ini} init {sort1} {st} {o1}");
        let inv = alloc();
        let _ = writeln!(out, "{inv} not {sort1} {st}");
        pending_next.push((sort1, st, inv as i64));
        Some(st)
    } else {
        None
    };

    let tr = |arg: i64, map: &HashMap<u32, u32>, side: &str| -> Result<i64, String> {
        let base = arg.unsigned_abs() as u32;
        let mapped =
            *map.get(&base)
                .ok_or_else(|| format!("sec ({side}): unmapped node {base}"))? as i64;
        Ok(if arg < 0 { -mapped } else { mapped })
    };

    // 1. Emit `spec` nodes.
    for l in m_spec.lines() {
        match l.op {
            Op::Bad | Op::Justice | Op::Fair => continue,
            Op::Output => {
                if let (Some(&arg), Some(sym)) = (l.args.first(), l.symbol.as_deref()) {
                    let rel = strip_top(sym, Some(spec_top));
                    if !is_internal_helper(rel) {
                        if let Ok(mapped) = tr(arg, &map_s, "spec") {
                            trace_outputs.push((mapped, format!("spec.{rel}")));
                        }
                    }
                }
            }
            Op::Const | Op::Constd | Op::Consth | Op::Zero | Op::One | Op::Ones => {
                let srt = sort_spec[&l.sort.unwrap()];
                let nid = alloc();
                let _ = write!(out, "{nid} {} {srt}", l.op.name());
                for num in &l.nums {
                    let _ = write!(out, " {num}");
                }
                out.push('\n');
                map_s.insert(l.id, nid);
            }
            Op::Input => {
                let srt = sort_spec[&l.sort.unwrap()];
                let raw = l.symbol.as_deref().unwrap_or("in");
                let sym = if let Some(&shared_rel) = spec_shared_in_name.get(&l.id) {
                    format!("shared.{shared_rel}")
                } else {
                    format!("spec.{}", strip_top(raw, Some(spec_top)))
                };
                let nid = alloc();
                let _ = writeln!(out, "{nid} input {srt} {sym}");
                map_s.insert(l.id, nid);
            }
            Op::State => {
                let orig_srt = l.sort.unwrap();
                let srt = sort_spec[&orig_srt];
                if lec {
                    if let Some(&kp_rel) = spec_kp_state.get(&l.id) {
                        let nid = alloc();
                        let _ = writeln!(out, "{nid} input {srt} keypoint.{kp_rel}");
                        map_s.insert(l.id, nid);
                        continue;
                    }
                }
                let raw = l.symbol.as_deref().unwrap_or("st");
                let rel = strip_top(raw, Some(spec_top));
                let nid = alloc();
                let _ = writeln!(out, "{nid} state {srt} spec.{rel}");
                map_s.insert(l.id, nid);
            }
            Op::Init => {
                let st_orig = l.args[0].unsigned_abs() as u32;
                if lec && spec_kp_state.contains_key(&st_orig) {
                    continue;
                }
                let srt = sort_spec[&l.sort.unwrap()];
                let st_new = map_s[&st_orig];
                let val_new = tr(l.args[1], &map_s, "spec")?;
                let nid = alloc();
                let _ = writeln!(out, "{nid} init {srt} {st_new} {val_new}");
            }
            Op::Next => {
                let st_orig = l.args[0].unsigned_abs() as u32;
                if lec && spec_kp_state.contains_key(&st_orig) {
                    continue;
                }
                let srt = sort_spec[&l.sort.unwrap()];
                let st_new = map_s[&st_orig];
                let mut val_new = tr(l.args[1], &map_s, "spec")?;
                if align_spec_to_half {
                    if let Some(en) = half_en {
                        let gated = alloc();
                        let _ = writeln!(out, "{gated} ite {srt} {en} {val_new} {st_new}");
                        val_new = gated as i64;
                    }
                }
                pending_next.push((srt, st_new, val_new));
            }
            Op::Constraint => {
                let is_svlang_reset = is_model_reset_constraint(l.symbol.as_deref());
                if (!lec && !align_spec_to_half) || !is_svlang_reset {
                    let c = tr(l.args[0], &map_s, "spec")?;
                    constraints.push(c);
                }
            }
            _ => {
                let srt = sort_spec[&l.sort.unwrap()];
                let args: Result<Vec<i64>, String> =
                    l.args.iter().map(|&a| tr(a, &map_s, "spec")).collect();
                let args = args?;
                let nid = alloc();
                let _ = write!(out, "{nid} {} {srt}", l.op.name());
                for a in &args {
                    let _ = write!(out, " {a}");
                }
                for num in &l.nums {
                    let _ = write!(out, " {num}");
                }
                out.push('\n');
                map_s.insert(l.id, nid);
            }
        }
    }

    // 2. Emit `imp` nodes, sharing matched inputs (and in LEC mode, matched keypoint states).
    for l in m_imp.lines() {
        match l.op {
            Op::Bad | Op::Justice | Op::Fair => continue,
            Op::Output => {
                if let (Some(&arg), Some(sym)) = (l.args.first(), l.symbol.as_deref()) {
                    let rel = strip_top(sym, Some(imp_top));
                    if !is_internal_helper(rel) {
                        if let Ok(mapped) = tr(arg, &map_i, "imp") {
                            trace_outputs.push((mapped, format!("imp.{rel}")));
                        }
                    }
                }
            }
            Op::Const | Op::Constd | Op::Consth | Op::Zero | Op::One | Op::Ones => {
                let srt = sort_imp[&l.sort.unwrap()];
                let nid = alloc();
                let _ = write!(out, "{nid} {} {srt}", l.op.name());
                for num in &l.nums {
                    let _ = write!(out, " {num}");
                }
                out.push('\n');
                map_i.insert(l.id, nid);
            }
            Op::Input => {
                if let Some(&spec_in) = imp_to_shared_in.get(&l.id) {
                    map_i.insert(l.id, map_s[&spec_in]);
                } else {
                    let srt = sort_imp[&l.sort.unwrap()];
                    let raw = l.symbol.as_deref().unwrap_or("in");
                    let rel = strip_top(raw, Some(imp_top));
                    let nid = alloc();
                    let _ = writeln!(out, "{nid} input {srt} imp.{rel}");
                    map_i.insert(l.id, nid);
                }
            }
            Op::State => {
                let orig_srt = l.sort.unwrap();
                let srt = sort_imp[&orig_srt];
                if lec {
                    if let Some(&spec_st) = imp_to_spec_state.get(&l.id) {
                        map_i.insert(l.id, map_s[&spec_st]);
                        continue;
                    }
                }
                let raw = l.symbol.as_deref().unwrap_or("st");
                let rel = strip_top(raw, Some(imp_top));
                let nid = alloc();
                let _ = writeln!(out, "{nid} state {srt} imp.{rel}");
                map_i.insert(l.id, nid);
            }
            Op::Init => {
                let st_orig = l.args[0].unsigned_abs() as u32;
                if lec && imp_to_spec_state.contains_key(&st_orig) {
                    continue;
                }
                let srt = sort_imp[&l.sort.unwrap()];
                let st_new = map_i[&st_orig];
                let val_new = tr(l.args[1], &map_i, "imp")?;
                let nid = alloc();
                let _ = writeln!(out, "{nid} init {srt} {st_new} {val_new}");
            }
            Op::Next => {
                let st_orig = l.args[0].unsigned_abs() as u32;
                if lec && imp_to_spec_state.contains_key(&st_orig) {
                    continue;
                }
                let srt = sort_imp[&l.sort.unwrap()];
                let st_new = map_i[&st_orig];
                let mut val_new = tr(l.args[1], &map_i, "imp")?;
                if align_imp_to_half {
                    if let Some(en) = half_en {
                        let gated = alloc();
                        let _ = writeln!(out, "{gated} ite {srt} {en} {val_new} {st_new}");
                        val_new = gated as i64;
                    }
                }
                pending_next.push((srt, st_new, val_new));
            }
            Op::Constraint => {
                let is_svlang_reset = is_model_reset_constraint(l.symbol.as_deref());
                if (!lec && !align_imp_to_half) || !is_svlang_reset {
                    let c = tr(l.args[0], &map_i, "imp")?;
                    if !constraints.contains(&c) {
                        constraints.push(c);
                    }
                }
            }
            _ => {
                let srt = sort_imp[&l.sort.unwrap()];
                let args: Result<Vec<i64>, String> =
                    l.args.iter().map(|&a| tr(a, &map_i, "imp")).collect();
                let args = args?;
                let nid = alloc();
                let _ = write!(out, "{nid} {} {srt}", l.op.name());
                for a in &args {
                    let _ = write!(out, " {a}");
                }
                for num in &l.nums {
                    let _ = write!(out, " {num}");
                }
                out.push('\n');
                map_i.insert(l.id, nid);
            }
        }
    }

    // 3. In SEC mode, tie matched uninitialized BitVec/Array states (and matched uninitialized
    //    internal helpers such as `informal_past_*` / `informal_was_*` / `informal_clkdata_*`)
    //    at step 0 (`first_step -> s0 == s1`).
    if !lec {
        let mut step0_ties = Vec::new();
        for &(s_st, i_st, _) in state_pairs {
            if !spec_init_states.contains(&s_st) && !imp_init_states.contains(&i_st) {
                let sk_s = m_spec
                    .line(s_st)
                    .and_then(|l| l.sort)
                    .and_then(|sid| state_sort_key(m_spec, sid));
                let sk_i = m_imp
                    .line(i_st)
                    .and_then(|l| l.sort)
                    .and_then(|sid| state_sort_key(m_imp, sid));
                if let (Some(sk), Some(ik)) = (sk_s, sk_i) {
                    if sk == ik {
                        step0_ties.push((map_s[&s_st], map_i[&i_st]));
                    }
                }
            }
        }
        let imp_uninit_helpers: HashMap<&str, (u32, StateSortKey)> = m_imp
            .with_op(Op::State)
            .filter(|l| !imp_init_states.contains(&l.id) && !imp_to_spec_state.contains_key(&l.id))
            .filter_map(|l| {
                let raw = l.symbol.as_deref()?;
                let rel = strip_top(raw, Some(imp_top));
                if !is_internal_helper(rel) || imp_x_meta.is_some_and(|xm| xm.is_uninit_x(raw)) {
                    return None;
                }
                let sk = l.sort.and_then(|sid| state_sort_key(m_imp, sid))?;
                Some((rel, (l.id, sk)))
            })
            .collect();
        for l_s in m_spec
            .with_op(Op::State)
            .filter(|l| !spec_init_states.contains(&l.id) && !spec_kp_state.contains_key(&l.id))
        {
            let Some(raw_s) = l_s.symbol.as_deref() else {
                continue;
            };
            let rel_s = strip_top(raw_s, Some(spec_top));
            if !is_internal_helper(rel_s) || spec_x_meta.is_some_and(|xm| xm.is_uninit_x(raw_s)) {
                continue;
            }
            if let (Some(sk_s), Some(&(i_st, sk_i))) = (
                l_s.sort.and_then(|sid| state_sort_key(m_spec, sid)),
                imp_uninit_helpers.get(rel_s),
            ) {
                if sk_s == sk_i {
                    step0_ties.push((map_s[&l_s.id], map_i[&i_st]));
                }
            }
        }
        if !step0_ties.is_empty() {
            let z1 = alloc();
            let _ = writeln!(out, "{z1} zero {sort1}");
            let o1 = alloc();
            let _ = writeln!(out, "{o1} one {sort1}");
            let fs = alloc();
            let _ = writeln!(out, "{fs} state {sort1} informal_sec_first_step");
            let fs_init = alloc();
            let _ = writeln!(out, "{fs_init} init {sort1} {fs} {o1}");
            pending_next.push((sort1, fs, z1 as i64));
            for (s0, s1) in step0_ties {
                let eq = alloc();
                let _ = writeln!(out, "{eq} eq {sort1} {s0} {s1}");
                let imp = alloc();
                let _ = writeln!(out, "{imp} implies {sort1} {fs} {eq}");
                constraints.push(imp as i64);
            }
        }
    }

    // 4. Translate `spec_ref` (optionally delayed by `target.latency`) and `imp_ref`.
    let mut spec_val = tr(target.spec_ref, &map_s, "spec")?;
    let imp_val = tr(target.imp_ref, &map_i, "imp")?;
    let is_bv_target = m_spec
        .line(target.spec_ref.unsigned_abs() as u32)
        .and_then(|l| l.sort)
        .is_some_and(|sid| matches!(m_spec.sort(sid), Some(Sort::BitVec(_))));
    if is_bv_target {
        trace_outputs.push((spec_val, format!("spec.{}", target.spec_sig)));
        trace_outputs.push((imp_val, format!("imp.{}", target.imp_sig)));
    }

    if !lec && target.latency > 0 {
        let sort_target = sort_target.expect("bitvec target sort");
        let z_tgt = alloc();
        let _ = writeln!(out, "{z_tgt} zero {sort_target}");
        for stage in 0..target.latency {
            let st = alloc();
            let _ = writeln!(
                out,
                "{st} state {sort_target} spec._sec_dly_{}_{stage}",
                sanitize_ident(&target.spec_sig)
            );
            let ini = alloc();
            let _ = writeln!(out, "{ini} init {sort_target} {st} {z_tgt}");
            let nxt = if let Some(en) = half_en {
                let gated = alloc();
                let _ = writeln!(out, "{gated} ite {sort_target} {en} {spec_val} {st}");
                gated as i64
            } else {
                spec_val
            };
            pending_next.push((sort_target, st, nxt));
            spec_val = st as i64;
        }
    }

    // 5. Post-reset + pipeline warmup counter (`skip_steps + latency_steps` in SEC mode).
    let latency_steps = if any_half_cycle {
        target.latency * 2
    } else {
        target.latency
    };
    let warmup = if lec { 0 } else { skip_steps + latency_steps };
    let mut gate_ref: Option<i64> = None;
    if warmup > 0 {
        let z1 = alloc();
        let _ = writeln!(out, "{z1} zero {sort1}");
        let o1 = alloc();
        let _ = writeln!(out, "{o1} one {sort1}");
        let mut cur = o1 as i64;
        for step in 0..warmup {
            let st = alloc();
            let _ = writeln!(out, "{st} state {sort1} informal_sec_warmup_{step}");
            let ini = alloc();
            let _ = writeln!(out, "{ini} init {sort1} {st} {z1}");
            pending_next.push((sort1, st, cur));
            cur = st as i64;
        }
        gate_ref = Some(cur);
    }

    let diff = if spec_val == imp_val {
        let z1 = alloc();
        let _ = writeln!(out, "{z1} zero {sort1}");
        z1 as i64
    } else {
        let neq = alloc();
        let _ = writeln!(out, "{neq} neq {sort1} {spec_val} {imp_val}");
        neq as i64
    };
    let bad_cond = match gate_ref {
        None => diff,
        Some(g) => {
            let a = alloc();
            let _ = writeln!(out, "{a} and {sort1} {g} {diff}");
            a as i64
        }
    };

    // 6. Emit `next`, `constraint`, `bad`, and `; informal-trace-outputs`.
    for (srt, st, nxt) in pending_next {
        let nid = alloc();
        let _ = writeln!(out, "{nid} next {srt} {st} {nxt}");
    }
    for c in constraints {
        let nid = alloc();
        let _ = writeln!(out, "{nid} constraint {c}");
    }
    let bad_id = alloc();
    let _ = writeln!(out, "{bad_id} bad {bad_cond} {}", target.name);

    if !trace_outputs.is_empty() {
        let _ = writeln!(out, "{}", informal_svlang::TRACE_MARKER);
        let mut seen_out = HashSet::new();
        for (nref, name) in trace_outputs {
            if seen_out.insert(name.clone()) {
                let oid = alloc();
                let _ = writeln!(out, "{oid} output {nref} {name}");
            }
        }
    }

    Ok(out)
}
