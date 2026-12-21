//! Sound tracked-slot SRAM memory abstraction (`abstract -memory`) and
//! concrete-model counterexample concretization.

use super::counter_abs::bits_of_u64_msb_first;
use super::{is_helper_sym, CexConcretization, MemoryAbstraction};
use crate::miter::parse_full_model;
use informal_ir::{Entry, Op, Sort};
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

/// Formats active memory abstractions into a comma-separated summary string.
pub fn format_memory_abstractions(abs: &[MemoryAbstraction]) -> String {
    if abs.is_empty() {
        return String::new();
    }
    abs.iter()
        .map(|a| format!("memory {} (slots={})", a.signal, a.tracked_slots))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Applies sound tracked-address (reduced-address) memory abstractions
/// (`abstract -memory <sig> [-slots K]`) to a lowered Btor2 model.
///
/// Replaces each targeted `Sort::Array(BitVec(AW), BitVec(DW))` state with `K`
/// frozen symbolic address registers (`next(addr_i) = addr_i`) and `K` word
/// registers (`val_i`). Array writes update matching slots; array reads return
/// the matching slot's word on address hit and a free unconstrained primary
/// input on miss. Unused `Sort::Array` declarations are pruned so pure bit-level
/// solvers (`informal-ic3` + Certifaiger) can prove the abstracted model directly.
pub fn apply_memory_abstractions(
    full_btor: &str,
    abstractions: &[MemoryAbstraction],
    top: Option<&str>,
) -> Result<String, String> {
    if abstractions.is_empty() {
        return Ok(full_btor.to_string());
    }
    let m = parse_full_model(full_btor)?;

    // Resolve each target array `Op::State` line ID and its `(index_sort, elem_sort)`.
    let mut target_arrays: HashMap<u32, (&MemoryAbstraction, u32, u32)> = HashMap::new();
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
                "abstract -memory: array state `{}` not found in lowered model",
                abs.signal
            ));
        };
        let Some(Sort::Array { index, element }) = st_line.sort.and_then(|sid| m.sort(sid)) else {
            return Err(format!(
                "abstract -memory: `{}` is not an array state",
                abs.signal
            ));
        };
        target_arrays.insert(st_line.id, (abs, index, element));
    }

    // Track which array sorts remain in use by unabstracted array states.
    let mut kept_array_sorts: HashSet<u32> = HashSet::new();
    for l in m.lines() {
        if l.op == Op::State && !target_arrays.contains_key(&l.id) {
            if let Some(sid) = l.sort {
                if matches!(m.sort(sid), Some(Sort::Array { .. })) {
                    kept_array_sorts.insert(sid);
                }
            }
        }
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
            match *sort {
                Sort::BitVec(w) => {
                    let sid = alloc();
                    let _ = write!(out, "{sid} sort bitvec {w}");
                    if w == 1 && sort1.is_none() {
                        sort1 = Some(sid);
                    }
                    if let Some(sym) = symbol {
                        let _ = write!(out, " {sym}");
                    }
                    out.push('\n');
                    sort_map.insert(*id, sid);
                }
                Sort::Array { index, element } => {
                    if kept_array_sorts.contains(id) {
                        let sid = alloc();
                        let ix = sort_map[&index];
                        let el = sort_map[&element];
                        let _ = write!(out, "{sid} sort array {ix} {el}");
                        if let Some(sym) = symbol {
                            let _ = write!(out, " {sym}");
                        }
                        out.push('\n');
                        sort_map.insert(*id, sid);
                    }
                }
            }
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

    // For every original node ID representing an abstracted array expression:
    // store `slots` of `(valid_bit, addr_bv, val_bv)` forming a sound K-slot MRU
    // write-tracking cache (hits return exact written value; misses return a free
    // unconstrained primary input, soundly over-approximating all 2^AW words).
    #[derive(Clone)]
    struct AbsArrayExpr {
        clean: String,
        idx_sort: u32,
        elem_sort: u32,
        slots: Vec<(i64, i64, i64)>, // (valid: 1b, addr: idx_sort, val: elem_sort)
    }

    let z1_global = alloc();
    let _ = writeln!(out, "{z1_global} zero {sort1}");
    let o1_global = alloc();
    let _ = writeln!(out, "{o1_global} one {sort1}");

    let mut node_map: HashMap<u32, u32> = HashMap::new();
    let mut array_exprs: HashMap<u32, AbsArrayExpr> = HashMap::new();
    let mut pending_next: Vec<(u32, u32, i64)> = Vec::new();
    let mut trace_outputs: Vec<(i64, Option<String>)> = Vec::new();
    let mut miss_seq: usize = 0;

    let tr = |arg: i64, map: &HashMap<u32, u32>| -> Result<i64, String> {
        let base = arg.unsigned_abs() as u32;
        let mapped = *map
            .get(&base)
            .ok_or_else(|| format!("abstract -memory: unresolved node ref {arg}"))?
            as i64;
        Ok(if arg < 0 { -mapped } else { mapped })
    };

    for l in m.lines() {
        if l.op == Op::Output {
            let base = l.args[0].unsigned_abs() as u32;
            if !array_exprs.contains_key(&base) {
                if let Ok(mapped) = tr(l.args[0], &node_map) {
                    trace_outputs.push((mapped, l.symbol.clone()));
                }
            }
            continue;
        }

        if l.op == Op::State {
            if let Some(&(abs, idx_s, elem_s)) = target_arrays.get(&l.id) {
                let idx_sort = sort_map[&idx_s];
                let elem_sort = sort_map[&elem_s];
                let clean: String = abs
                    .signal
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                    .collect();
                let n_slots = abs.tracked_slots.max(1);
                let z_idx = alloc();
                let _ = writeln!(out, "{z_idx} zero {idx_sort}");
                let z_elem = alloc();
                let _ = writeln!(out, "{z_elem} zero {elem_sort}");
                let mut slots = Vec::with_capacity(n_slots);
                for slot_idx in 0..n_slots {
                    let vld = alloc();
                    let _ = writeln!(
                        out,
                        "{vld} state {sort1} informal_abs_mem_vld_{clean}_{slot_idx}"
                    );
                    let iv = alloc();
                    let _ = writeln!(out, "{iv} init {sort1} {vld} {z1_global}");
                    let adr = alloc();
                    let _ = writeln!(
                        out,
                        "{adr} state {idx_sort} informal_abs_mem_addr_{clean}_{slot_idx}"
                    );
                    let ia = alloc();
                    let _ = writeln!(out, "{ia} init {idx_sort} {adr} {z_idx}");
                    let val = alloc();
                    let _ = writeln!(
                        out,
                        "{val} state {elem_sort} informal_abs_mem_val_{clean}_{slot_idx}"
                    );
                    let idata = alloc();
                    let _ = writeln!(out, "{idata} init {elem_sort} {val} {z_elem}");
                    slots.push((vld as i64, adr as i64, val as i64));
                }
                array_exprs.insert(
                    l.id,
                    AbsArrayExpr {
                        clean,
                        idx_sort,
                        elem_sort,
                        slots,
                    },
                );
                continue;
            }
        }

        if l.op == Op::Init {
            let st_orig = l.args[0].unsigned_abs() as u32;
            if array_exprs.contains_key(&st_orig) {
                // Slot valids already initialize to 0 (sound over-approximation of any initial contents).
                continue;
            }
        }

        if l.op == Op::Write {
            let arr_orig = l.args[0].unsigned_abs() as u32;
            if let Some(ae) = array_exprs.get(&arr_orig).cloned() {
                let waddr = tr(l.args[1], &node_map)?;
                let wdata = tr(l.args[2], &node_map)?;
                let k = ae.slots.len();
                // Check if `waddr` already resides in any valid slot.
                let mut hit_bits = Vec::with_capacity(k);
                let mut any_hit = z1_global as i64;
                for &(vld, adr, _) in &ae.slots {
                    let eq = alloc();
                    let _ = writeln!(out, "{eq} eq {sort1} {adr} {waddr}");
                    let h = alloc();
                    let _ = writeln!(out, "{h} and {sort1} {vld} {eq}");
                    hit_bits.push(h as i64);
                    let or_id = alloc();
                    let _ = writeln!(out, "{or_id} or {sort1} {any_hit} {h}");
                    any_hit = or_id as i64;
                }
                // On hit: update matching slot's value in place.
                // On miss: insert `(1, waddr, wdata)` into slot 0 and shift `i -> i+1` (evicting slot K-1).
                let mut new_slots = Vec::with_capacity(k);
                for i in 0..k {
                    let (cur_v, cur_a, cur_d) = ae.slots[i];
                    let hit_d = alloc();
                    let _ = writeln!(
                        out,
                        "{hit_d} ite {} {} {wdata} {cur_d}",
                        ae.elem_sort, hit_bits[i]
                    );
                    let (miss_v, miss_a, miss_d) = if i == 0 {
                        (o1_global as i64, waddr, wdata)
                    } else {
                        ae.slots[i - 1]
                    };
                    let nv = alloc();
                    let _ = writeln!(out, "{nv} ite {sort1} {any_hit} {cur_v} {miss_v}");
                    let na = alloc();
                    let _ = writeln!(out, "{na} ite {} {any_hit} {cur_a} {miss_a}", ae.idx_sort);
                    let nd = alloc();
                    let _ = writeln!(out, "{nd} ite {} {any_hit} {hit_d} {miss_d}", ae.elem_sort);
                    new_slots.push((nv as i64, na as i64, nd as i64));
                }
                array_exprs.insert(
                    l.id,
                    AbsArrayExpr {
                        clean: ae.clean,
                        idx_sort: ae.idx_sort,
                        elem_sort: ae.elem_sort,
                        slots: new_slots,
                    },
                );
                continue;
            }
        }

        if l.op == Op::Ite && l.args.len() == 3 {
            let t_orig = l.args[1].unsigned_abs() as u32;
            let e_orig = l.args[2].unsigned_abs() as u32;
            if let (Some(ta), Some(ea)) = (
                array_exprs.get(&t_orig).cloned(),
                array_exprs.get(&e_orig).cloned(),
            ) {
                if ta.slots.len() == ea.slots.len() {
                    let cond = tr(l.args[0], &node_map)?;
                    let mut new_slots = Vec::with_capacity(ta.slots.len());
                    for (&(tv, ta_adr, td), &(ev, ea_adr, ed)) in ta.slots.iter().zip(&ea.slots) {
                        let mv = alloc();
                        let _ = writeln!(out, "{mv} ite {sort1} {cond} {tv} {ev}");
                        let ma = alloc();
                        let _ = writeln!(out, "{ma} ite {} {cond} {ta_adr} {ea_adr}", ta.idx_sort);
                        let md = alloc();
                        let _ = writeln!(out, "{md} ite {} {cond} {td} {ed}", ta.elem_sort);
                        new_slots.push((mv as i64, ma as i64, md as i64));
                    }
                    array_exprs.insert(
                        l.id,
                        AbsArrayExpr {
                            clean: ta.clean,
                            idx_sort: ta.idx_sort,
                            elem_sort: ta.elem_sort,
                            slots: new_slots,
                        },
                    );
                    continue;
                }
            }
        }

        if l.op == Op::Read {
            let arr_orig = l.args[0].unsigned_abs() as u32;
            if let Some(ae) = array_exprs.get(&arr_orig).cloned() {
                let raddr = tr(l.args[1], &node_map)?;
                let miss = alloc();
                let _ = writeln!(
                    out,
                    "{miss} input {} informal_abs_mem_miss_{}_{miss_seq}",
                    ae.elem_sort, ae.clean
                );
                miss_seq += 1;
                let mut cur = miss as i64;
                for &(vld, adr, val) in ae.slots.iter().rev() {
                    let eq = alloc();
                    let _ = writeln!(out, "{eq} eq {sort1} {raddr} {adr}");
                    let hit = alloc();
                    let _ = writeln!(out, "{hit} and {sort1} {vld} {eq}");
                    let sel = alloc();
                    let _ = writeln!(out, "{sel} ite {} {hit} {val} {cur}", ae.elem_sort);
                    cur = sel as i64;
                }
                node_map.insert(l.id, cur as u32);
                continue;
            }
        }

        if l.op == Op::Next {
            let st_orig = l.args[0].unsigned_abs() as u32;
            if let Some(st_ae) = array_exprs.get(&st_orig).cloned() {
                let nxt_orig = l.args[1].unsigned_abs() as u32;
                let nxt_ae = array_exprs.get(&nxt_orig).cloned().ok_or_else(|| {
                    format!(
                        "abstract -memory: next-state expression {nxt_orig} for `{}` is not tracked",
                        st_ae.clean
                    )
                })?;
                for (&(sv, sa, sd), &(nv, na, nd)) in st_ae.slots.iter().zip(&nxt_ae.slots) {
                    pending_next.push((sort1, sv as u32, nv));
                    pending_next.push((st_ae.idx_sort, sa as u32, na));
                    pending_next.push((st_ae.elem_sort, sd as u32, nd));
                }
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
            let _ = write!(out, " {}", tr(a, &node_map)?);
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

    for (srt, st, nxt) in pending_next {
        let nid = alloc();
        let _ = writeln!(out, "{nid} next {srt} {st} {nxt}");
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

/// Checks whether a counterexample trace found on an abstracted model (`abstract_btor`)
/// concretizes on the unabstracted concrete model (`concrete_btor`).
///
/// Extracts the concrete primary-input assignment sequence `(0..=d)` from `abstract_cert`
/// (matching every non-helper concrete `Op::Input` by symbol name, ignoring abstraction
/// inputs such as blackbox outputs, `stopat` cutpoints, counter-jump inputs, and
/// memory-miss inputs), pins those exact primary inputs on `concrete_btor`, and checks
/// whether a valid concrete execution reaches `bad` within `d` steps.
///
/// - `CexConcretization::Genuine`: concrete trace reaches `bad` (and for bit-level
///   models is independently verified by `informal_bmc::certify::replay_unsafe` on the
///   unmodified concrete AIG).
/// - `CexConcretization::Spurious`: concrete model cannot reach `bad` under the abstract
///   input sequence.
pub fn concretize_cex_on_concrete_model(
    abstract_btor: &str,
    abstract_cert: &informal_engine::Certificate,
    concrete_btor: &str,
    engines: &[std::sync::Arc<dyn informal_engine::Engine>],
    workdir: &std::path::Path,
    timeout: std::time::Duration,
) -> Result<CexConcretization, String> {
    use informal_engine::{CheckRequest, Engine, ModelFormat, RunContext, Verdict};

    let informal_engine::Certificate::Trace {
        inputs: abs_frames, ..
    } = abstract_cert
    else {
        return Err("concretize_cex: expected Certificate::Trace".into());
    };
    if abs_frames.is_empty() {
        return Err("concretize_cex: abstract trace has 0 frames".into());
    }
    let depth = abs_frames.len() - 1;

    let (abs_core, _) = informal_svlang::split_trace(abstract_btor);
    let (conc_core, _) = informal_svlang::split_trace(concrete_btor);
    let abs_m = informal_ir::parse(abs_core)
        .map_err(|e| format!("concretize_cex (parse abstract btor2): {e}"))?;
    let conc_m = informal_ir::parse(conc_core)
        .map_err(|e| format!("concretize_cex (parse concrete btor2): {e}"))?;

    let abs_layout = informal_aig::btor::bit_layout(&abs_m)
        .map_err(|e| format!("concretize_cex (abstract bit_layout): {e:#}"))?;
    let mut abs_in_by_name: HashMap<String, (usize, u32)> = HashMap::new();
    for inp in &abs_layout.inputs {
        if !inp.name.is_empty() {
            abs_in_by_name.insert(inp.name.clone(), (inp.input_offset, inp.width as u32));
        }
    }

    // Build pinned concrete Btor2: copy concrete model + add a step counter + pin every
    // matched primary input at each step t in 0..=depth.
    let mut next_id = conc_m.last_id().unwrap_or(0) + 1;
    let mut alloc = || -> u32 {
        let id = next_id;
        next_id += 1;
        id
    };

    let mut pinned = String::from(conc_core);
    if !pinned.ends_with('\n') {
        pinned.push('\n');
    }

    let step_w = (usize::BITS - (depth + 2).leading_zeros()).max(2);
    let sort1 = alloc();
    let _ = writeln!(pinned, "{sort1} sort bitvec 1");
    let sort_step = alloc();
    let _ = writeln!(pinned, "{sort_step} sort bitvec {step_w}");
    let z_step = alloc();
    let _ = writeln!(pinned, "{z_step} zero {sort_step}");
    let one_step = alloc();
    let _ = writeln!(pinned, "{one_step} one {sort_step}");
    let step_st = alloc();
    let _ = writeln!(pinned, "{step_st} state {sort_step} informal_conc_step");
    let step_init = alloc();
    let _ = writeln!(pinned, "{step_init} init {sort_step} {step_st} {z_step}");
    let step_inc = alloc();
    let _ = writeln!(pinned, "{step_inc} add {sort_step} {step_st} {one_step}");
    let step_next = alloc();
    let _ = writeln!(pinned, "{step_next} next {sort_step} {step_st} {step_inc}");

    // Match concrete non-helper inputs against abstract trace inputs.
    let mut matched_inputs: Vec<(u32, u32, usize, u32)> = Vec::new();
    for l in conc_m.with_op(Op::Input) {
        let Some(sym) = l.symbol.as_deref() else {
            continue;
        };
        if is_helper_sym(sym) || sym.contains("informal_x_") || sym.ends_with("_undriven") {
            continue;
        }
        let Some(srt) = l.sort else { continue };
        let Some(w) = conc_m.width(srt) else { continue };
        if let Some(&(off, aw)) = abs_in_by_name.get(sym) {
            if aw == w {
                matched_inputs.push((l.id, srt, off, w));
            }
        }
    }

    for (t, frame) in abs_frames.iter().enumerate() {
        let frame_bytes = frame.as_bytes();
        let t_bits = bits_of_u64_msb_first(t as u64, step_w);
        let t_const = alloc();
        let _ = writeln!(pinned, "{t_const} const {sort_step} {t_bits}");
        let at_t = alloc();
        let _ = writeln!(pinned, "{at_t} eq {sort1} {step_st} {t_const}");

        for &(in_id, in_srt, off, w) in &matched_inputs {
            let mut val_msb = String::with_capacity(w as usize);
            for bit in (0..w as usize).rev() {
                let ch = frame_bytes
                    .get(off + bit)
                    .copied()
                    .map(|b| if b == b'1' { '1' } else { '0' })
                    .unwrap_or('0');
                val_msb.push(ch);
            }
            let cval = alloc();
            let _ = writeln!(pinned, "{cval} const {in_srt} {val_msb}");
            let eq = alloc();
            let _ = writeln!(pinned, "{eq} eq {sort1} {in_id} {cval}");
            let imp = alloc();
            let _ = writeln!(pinned, "{imp} implies {sort1} {at_t} {eq}");
            let cid = alloc();
            let _ = writeln!(pinned, "{cid} constraint {imp}");
        }
    }

    std::fs::create_dir_all(workdir).map_err(|e| format!("concretize_cex: {e}"))?;
    let seq = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pinned_path = workdir.join(format!("concretize_{}_{seq}.btor2", std::process::id()));
    std::fs::write(&pinned_path, &pinned).map_err(|e| format!("concretize_cex: {e}"))?;

    let has_arrays = conc_core.contains(" sort array ");
    let mut req = CheckRequest::new(pinned_path.clone(), ModelFormat::Btor2, timeout);
    req.max_depth = Some(depth as u32);

    let res = if has_arrays {
        let word_eng = engines
            .iter()
            .find(|e| {
                let c = e.capabilities();
                c.formats.contains(&ModelFormat::Btor2)
                    && c.domain == informal_engine::EngineDomain::WordLevel
                    && c.kind == informal_engine::EngineKind::Bmc
            })
            .or_else(|| {
                engines.iter().find(|e| {
                    let c = e.capabilities();
                    c.formats.contains(&ModelFormat::Btor2)
                        && c.domain == informal_engine::EngineDomain::WordLevel
                })
            });
        let Some(eng) = word_eng else {
            let _ = std::fs::remove_file(&pinned_path);
            return Err("concretize_cex: concrete model uses Sort::Array but no word-level engine was supplied".into());
        };
        eng.check(&req, &RunContext::new(timeout))
    } else {
        let bmc = informal_bmc::Bmc {
            max_depth: Some(depth),
            step: 1,
        };
        bmc.check(&req, &RunContext::new(timeout))
    };
    let _ = std::fs::remove_file(&pinned_path);

    let res = res.map_err(|e| format!("concretize_cex (bmc): {e:#}"))?;
    match res.verdict {
        Verdict::Unsafe { depth: Some(d) } => {
            if has_arrays {
                let cert = res.certificate.unwrap_or(informal_engine::Certificate::Trace {
                    init: String::new(),
                    inputs: Vec::new(),
                });
                return Ok(CexConcretization::Genuine {
                    depth: d as usize,
                    certificate: cert,
                });
            }
            let conc_aig = informal_aig::btor::from_btor2(&conc_m)
                .map_err(|e| format!("concretize_cex (concrete aig): {e:#}"))?;
            let Some(informal_engine::Certificate::Trace { init, inputs }) = res.certificate else {
                return Err("concretize_cex: BMC returned unsafe without a trace certificate".into());
            };
            // Project trace back to original concrete latches & inputs and verify via `replay_unsafe`.
            let orig_latches = conc_aig.latches.len();
            let orig_inputs = conc_aig.inputs.len();
            let proj_init: Vec<bool> = init
                .bytes()
                .take(orig_latches)
                .map(|b| b == b'1')
                .collect();
            let proj_inputs: Vec<Vec<bool>> = inputs
                .iter()
                .map(|row| row.bytes().take(orig_inputs).map(|b| b == b'1').collect())
                .collect();
            let tr = informal_bmc::certify::Trace {
                init: proj_init.clone(),
                inputs: proj_inputs.clone(),
            };
            informal_bmc::certify::replay_unsafe(&conc_aig, d as usize, &tr)
                .map_err(|e| format!("concretize_cex (concrete replay failed): {e}"))?;
            let conc_cert = informal_engine::Certificate::Trace {
                init: informal_engine::certificate::bits(proj_init),
                inputs: proj_inputs
                    .into_iter()
                    .map(informal_engine::certificate::bits)
                    .collect(),
            };
            Ok(CexConcretization::Genuine {
                depth: d as usize,
                certificate: conc_cert,
            })
        }
        Verdict::Safe => Ok(CexConcretization::Spurious {
            reason: format!(
                "concrete model proved safe under abstract primary-input sequence (depth {depth})"
            ),
        }),
        Verdict::Unknown { reason } if reason.starts_with("bound") || reason.contains("depth") => {
            Ok(CexConcretization::Spurious {
                reason: format!(
                    "concrete model cannot violate property within {depth} steps under abstract primary-input sequence"
                ),
            })
        }
        other => Err(format!(
            "concretize_cex: inconclusive BMC verdict on concrete model: {other:?}"
        )),
    }
}
