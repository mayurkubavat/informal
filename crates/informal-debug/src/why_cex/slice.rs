//! Concrete 4-state Btor2 evaluation and dynamic backward causal slicing.

use super::format::format_bv;
use super::miter_slice::{is_helper_name, lookup_vcd, msb_str_to_lsb, ParsedVcd};
use super::{CausalEvent, WhyCexReport};
use crate::session::Status;
use informal_ir::{Model, Op};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

type Bit = Option<bool>;
type Bv = Vec<Bit>;

fn bit_not(a: Bit) -> Bit {
    a.map(|b| !b)
}

fn bit_and(a: Bit, b: Bit) -> Bit {
    match (a, b) {
        (Some(false), _) | (_, Some(false)) => Some(false),
        (Some(true), Some(true)) => Some(true),
        _ => None,
    }
}

fn bit_or(a: Bit, b: Bit) -> Bit {
    match (a, b) {
        (Some(true), _) | (_, Some(true)) => Some(true),
        (Some(false), Some(false)) => Some(false),
        _ => None,
    }
}

fn bit_xor(a: Bit, b: Bit) -> Bit {
    match (a, b) {
        (Some(x), Some(y)) => Some(x ^ y),
        _ => None,
    }
}

pub(super) fn bv_not(a: &[Bit]) -> Bv {
    a.iter().map(|&b| bit_not(b)).collect()
}

fn bv_u128_opt(a: &[Bit]) -> Option<u128> {
    let mut v = 0u128;
    for (i, &b) in a.iter().enumerate() {
        let bit = b?;
        if i < 128 && bit {
            v |= 1u128 << i;
        }
    }
    Some(v)
}

fn bv_i128_opt(a: &[Bit]) -> Option<i128> {
    let w = a.len();
    if w == 0 {
        return Some(0);
    }
    let u = bv_u128_opt(a)?;
    if w < 128 && a[w - 1] == Some(true) {
        Some((u | (!0u128 << w)) as i128)
    } else {
        Some(u as i128)
    }
}

fn u128_to_bv(v: u128, width: usize) -> Bv {
    (0..width)
        .map(|i| Some(i < 128 && ((v >> i) & 1) != 0))
        .collect()
}

fn bv_add(a: &[Bit], b: &[Bit]) -> Bv {
    let w = a.len().max(b.len());
    let mut out = vec![Some(false); w];
    let mut carry = Some(false);
    for (i, slot) in out.iter_mut().enumerate() {
        let ai = a.get(i).copied().unwrap_or(Some(false));
        let bi = b.get(i).copied().unwrap_or(Some(false));
        *slot = bit_xor(bit_xor(ai, bi), carry);
        carry = bit_or(bit_and(ai, bi), bit_and(carry, bit_or(ai, bi)));
    }
    out
}

fn bv_sub(a: &[Bit], b: &[Bit]) -> Bv {
    let nb = bv_not(b);
    let mut one = vec![Some(false); b.len().max(1)];
    one[0] = Some(true);
    let twos = bv_add(&nb, &one);
    bv_add(a, &twos)
}

fn eval_eq(a: &[Bit], b: &[Bit]) -> Bit {
    if a.len() != b.len() {
        return Some(false);
    }
    let mut all_known = true;
    for (&x, &y) in a.iter().zip(b) {
        match (x, y) {
            (Some(xv), Some(yv)) if xv != yv => return Some(false),
            (Some(_), Some(_)) => {}
            _ => all_known = false,
        }
    }
    all_known.then_some(true)
}

fn parse_const_bits(op: Op, nums: &[String], width: usize) -> Bv {
    match op {
        Op::Zero => vec![Some(false); width],
        Op::One => {
            let mut v = vec![Some(false); width];
            if width > 0 {
                v[0] = Some(true);
            }
            v
        }
        Op::Ones => vec![Some(true); width],
        Op::Const => msb_str_to_lsb(nums.first().map_or("0", String::as_str), width),
        Op::Constd => {
            let raw = nums.first().map_or("0", String::as_str);
            let val: i128 = raw.parse().unwrap_or(0);
            u128_to_bv(val as u128, width)
        }
        Op::Consth => {
            let raw = nums.first().map_or("0", String::as_str);
            let val = u128::from_str_radix(raw, 16).unwrap_or(0);
            u128_to_bv(val, width)
        }
        _ => vec![Some(false); width],
    }
}

fn eval_op(op: Op, width: usize, args: &[Bv], nums: &[String]) -> Bv {
    match op {
        Op::Zero | Op::One | Op::Ones | Op::Const | Op::Constd | Op::Consth => {
            parse_const_bits(op, nums, width)
        }
        Op::Not => bv_not(&args[0]),
        Op::Neg => {
            let inv = bv_not(&args[0]);
            let mut one = vec![Some(false); width.max(1)];
            one[0] = Some(true);
            bv_add(&inv, &one)
        }
        Op::Inc => {
            let mut one = vec![Some(false); width.max(1)];
            one[0] = Some(true);
            bv_add(&args[0], &one)
        }
        Op::Dec => {
            let ones = vec![Some(true); width.max(1)];
            bv_add(&args[0], &ones)
        }
        Op::Redand => {
            let mut all_one = true;
            let mut out = None;
            for &b in &args[0] {
                match b {
                    Some(false) => {
                        out = Some(false);
                        all_one = false;
                        break;
                    }
                    Some(true) => {}
                    None => all_one = false,
                }
            }
            vec![if all_one { Some(true) } else { out }]
        }
        Op::Redor => {
            let mut all_zero = true;
            let mut out = None;
            for &b in &args[0] {
                match b {
                    Some(true) => {
                        out = Some(true);
                        all_zero = false;
                        break;
                    }
                    Some(false) => {}
                    None => all_zero = false,
                }
            }
            vec![if all_zero { Some(false) } else { out }]
        }
        Op::Redxor => vec![args[0].iter().try_fold(false, |acc, &b| b.map(|v| acc ^ v))],
        Op::Uext => {
            let mut out = vec![Some(false); width];
            for (i, &b) in args[0].iter().take(width).enumerate() {
                out[i] = b;
            }
            out
        }
        Op::Sext => {
            let sign = args[0].last().copied().unwrap_or(Some(false));
            let mut out = vec![sign; width];
            for (i, &b) in args[0].iter().take(width).enumerate() {
                out[i] = b;
            }
            out
        }
        Op::Slice => {
            let hi: usize = nums.first().and_then(|s| s.parse().ok()).unwrap_or(0);
            let lo: usize = nums.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
            (lo..=hi)
                .map(|i| args[0].get(i).copied().unwrap_or(Some(false)))
                .collect()
        }
        Op::Concat => {
            // Btor2 `concat <sort> <msb_arg> <lsb_arg>`
            let mut out = args[1].clone();
            out.extend_from_slice(&args[0]);
            out.truncate(width);
            out
        }
        Op::And => args[0]
            .iter()
            .zip(&args[1])
            .map(|(&a, &b)| bit_and(a, b))
            .collect(),
        Op::Nand => args[0]
            .iter()
            .zip(&args[1])
            .map(|(&a, &b)| bit_not(bit_and(a, b)))
            .collect(),
        Op::Or => args[0]
            .iter()
            .zip(&args[1])
            .map(|(&a, &b)| bit_or(a, b))
            .collect(),
        Op::Nor => args[0]
            .iter()
            .zip(&args[1])
            .map(|(&a, &b)| bit_not(bit_or(a, b)))
            .collect(),
        Op::Xor => args[0]
            .iter()
            .zip(&args[1])
            .map(|(&a, &b)| bit_xor(a, b))
            .collect(),
        Op::Xnor | Op::Iff => args[0]
            .iter()
            .zip(&args[1])
            .map(|(&a, &b)| bit_not(bit_xor(a, b)))
            .collect(),
        Op::Implies => args[0]
            .iter()
            .zip(&args[1])
            .map(|(&a, &b)| bit_or(bit_not(a), b))
            .collect(),
        Op::Eq => vec![eval_eq(&args[0], &args[1])],
        Op::Neq => vec![bit_not(eval_eq(&args[0], &args[1]))],
        Op::Ult => vec![bv_u128_opt(&args[0])
            .zip(bv_u128_opt(&args[1]))
            .map(|(a, b)| a < b)],
        Op::Ulte => vec![bv_u128_opt(&args[0])
            .zip(bv_u128_opt(&args[1]))
            .map(|(a, b)| a <= b)],
        Op::Ugt => vec![bv_u128_opt(&args[0])
            .zip(bv_u128_opt(&args[1]))
            .map(|(a, b)| a > b)],
        Op::Ugte => vec![bv_u128_opt(&args[0])
            .zip(bv_u128_opt(&args[1]))
            .map(|(a, b)| a >= b)],
        Op::Slt => vec![bv_i128_opt(&args[0])
            .zip(bv_i128_opt(&args[1]))
            .map(|(a, b)| a < b)],
        Op::Slte => vec![bv_i128_opt(&args[0])
            .zip(bv_i128_opt(&args[1]))
            .map(|(a, b)| a <= b)],
        Op::Sgt => vec![bv_i128_opt(&args[0])
            .zip(bv_i128_opt(&args[1]))
            .map(|(a, b)| a > b)],
        Op::Sgte => vec![bv_i128_opt(&args[0])
            .zip(bv_i128_opt(&args[1]))
            .map(|(a, b)| a >= b)],
        Op::Add => bv_add(&args[0], &args[1]),
        Op::Sub => bv_sub(&args[0], &args[1]),
        Op::Mul => match (bv_u128_opt(&args[0]), bv_u128_opt(&args[1])) {
            (Some(a), Some(b)) => u128_to_bv(a.wrapping_mul(b), width),
            _ => vec![None; width],
        },
        Op::Udiv => match (bv_u128_opt(&args[0]), bv_u128_opt(&args[1])) {
            (Some(a), Some(b)) => u128_to_bv(a.checked_div(b).unwrap_or(u128::MAX), width),
            _ => vec![None; width],
        },
        Op::Urem => match (bv_u128_opt(&args[0]), bv_u128_opt(&args[1])) {
            (Some(a), Some(b)) => u128_to_bv(a.checked_rem(b).unwrap_or(a), width),
            _ => vec![None; width],
        },
        Op::Sll => match bv_u128_opt(&args[1]) {
            Some(sh) => {
                let sh = sh as usize;
                (0..width)
                    .map(|i| {
                        if i >= sh {
                            args[0].get(i - sh).copied().unwrap_or(Some(false))
                        } else {
                            Some(false)
                        }
                    })
                    .collect()
            }
            None => vec![None; width],
        },
        Op::Srl => match bv_u128_opt(&args[1]) {
            Some(sh) => {
                let sh = sh as usize;
                (0..width)
                    .map(|i| {
                        args[0]
                            .get(i.saturating_add(sh))
                            .copied()
                            .unwrap_or(Some(false))
                    })
                    .collect()
            }
            None => vec![None; width],
        },
        Op::Sra => match bv_u128_opt(&args[1]) {
            Some(sh) => {
                let sh = sh as usize;
                let sign = args[0].last().copied().unwrap_or(Some(false));
                (0..width)
                    .map(|i| args[0].get(i.saturating_add(sh)).copied().unwrap_or(sign))
                    .collect()
            }
            None => vec![None; width],
        },
        Op::Ite => match args[0].first().copied().flatten() {
            Some(true) => args[1].clone(),
            Some(false) => args[2].clone(),
            None => args[1]
                .iter()
                .zip(&args[2])
                .map(|(&t, &e)| if t == e { t } else { None })
                .collect(),
        },
        _ => vec![Some(false); width.max(1)],
    }
}

pub(super) fn analyze_model_and_vcd(
    prop_name: &str,
    status: &Status,
    m: &Model,
    vcd: &ParsedVcd,
    wire_aliases: &HashMap<u32, Vec<String>>,
    top_prefix: &str,
    max_events: usize,
) -> Result<WhyCexReport, String> {
    let target = m
        .lines()
        .find(|l| matches!(l.op, Op::Bad | Op::Justice))
        .ok_or("why_cex: model has no bad/justice target")?;
    let target_raw = *target.args.first().ok_or("why_cex: malformed target")?;

    let mut init_map: HashMap<u32, i64> = HashMap::new();
    for l in m.with_op(Op::Init) {
        if l.args.len() >= 2 {
            init_map.insert(l.args[0].unsigned_abs() as u32, l.args[1]);
        }
    }
    let mut next_map: HashMap<u32, i64> = HashMap::new();
    for l in m.with_op(Op::Next) {
        if l.args.len() >= 2 {
            next_map.insert(l.args[0].unsigned_abs() as u32, l.args[1]);
        }
    }

    // Static COI user signal count for comparison.
    let static_cone_signals =
        count_static_user_cone(m, target_raw.unsigned_abs() as u32, &next_map);

    // Concrete word-level evaluation across `0..vcd.frames`.
    let n_frames = vcd.frames.max(1);
    let mut frame_vals: Vec<HashMap<u32, Bv>> = vec![HashMap::new(); n_frames];
    let get_arg = |vals: &HashMap<u32, Bv>, arg: i64| -> Bv {
        let nid = arg.unsigned_abs() as u32;
        let base = vals
            .get(&nid)
            .cloned()
            .unwrap_or_else(|| vec![Some(false); 1]);
        if arg < 0 {
            bv_not(&base)
        } else {
            base
        }
    };

    // Initialize states at frame 0 from VCD when present, else `Init` or 0.
    for f in 0..n_frames {
        for l in m.lines() {
            let w = l.sort.and_then(|sid| m.width(sid)).unwrap_or(1) as usize;
            match l.op {
                Op::Input => {
                    let bv = l
                        .symbol
                        .as_deref()
                        .and_then(|sym| lookup_vcd(vcd, sym, top_prefix))
                        .and_then(|hist| hist.get(f))
                        .cloned()
                        .unwrap_or_else(|| vec![Some(false); w.max(1)]);
                    frame_vals[f].insert(l.id, bv);
                }
                Op::State => {
                    if f == 0 {
                        let bv = l
                            .symbol
                            .as_deref()
                            .and_then(|sym| lookup_vcd(vcd, sym, top_prefix))
                            .and_then(|hist| hist.first())
                            .cloned()
                            .or_else(|| init_map.get(&l.id).map(|&ia| get_arg(&frame_vals[0], ia)))
                            .unwrap_or_else(|| vec![Some(false); w.max(1)]);
                        frame_vals[0].insert(l.id, bv);
                    } else if !frame_vals[f].contains_key(&l.id) {
                        let from_vcd = l
                            .symbol
                            .as_deref()
                            .and_then(|sym| lookup_vcd(vcd, sym, top_prefix))
                            .and_then(|hist| hist.get(f))
                            .cloned();
                        if let Some(bv) = from_vcd {
                            frame_vals[f].insert(l.id, bv);
                        }
                    }
                }
                Op::Init
                | Op::Next
                | Op::Bad
                | Op::Constraint
                | Op::Fair
                | Op::Justice
                | Op::Output => {}
                other => {
                    let arg_bvs: Vec<Bv> =
                        l.args.iter().map(|&a| get_arg(&frame_vals[f], a)).collect();
                    let res = eval_op(other, w.max(1), &arg_bvs, &l.nums);
                    frame_vals[f].insert(l.id, res);
                }
            }
        }
        // Step unnamed / helper states to `f + 1` via `Next`.
        if f + 1 < n_frames {
            for (&sid, &narg) in &next_map {
                let has_vcd = m
                    .line(sid)
                    .and_then(|l| l.symbol.as_deref())
                    .and_then(|sym| lookup_vcd(vcd, sym, top_prefix))
                    .is_some();
                if !has_vcd {
                    let nxt = get_arg(&frame_vals[f], narg);
                    frame_vals[f + 1].insert(sid, nxt);
                }
            }
        }
    }

    let reported_depth = match status {
        Status::Cex { depth, .. } | Status::Covered { depth, .. } => depth.map(|d| d as usize),
        _ => None,
    };
    let fail_frame = (0..n_frames)
        .find(|&f| {
            get_arg(&frame_vals[f], target_raw)
                .first()
                .copied()
                .flatten()
                == Some(true)
        })
        .or_else(|| reported_depth.map(|d| d.min(n_frames - 1)))
        .unwrap_or(n_frames - 1);

    // Dynamic backward slice from `(fail_frame, abs(target_raw))`.
    let mut visited: HashSet<(usize, u32)> = HashSet::new();
    let mut queue: VecDeque<(usize, u32)> = VecDeque::new();
    let root_nid = target_raw.unsigned_abs() as u32;
    visited.insert((fail_frame, root_nid));
    queue.push_back((fail_frame, root_nid));

    let mut active_signals_set: BTreeMap<String, ()> = BTreeMap::new();
    let mut state_frames: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    let mut input_frames: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
    let mut wire_hits: Vec<(usize, String, u32, Bv)> = Vec::new();

    while let Some((f, nid)) = queue.pop_front() {
        let Some(line) = m.line(nid) else { continue };
        if f == fail_frame {
            if let Some(aliases) = wire_aliases.get(&nid) {
                let w = line.sort.and_then(|s| m.width(s)).unwrap_or(1);
                let bv = frame_vals[f].get(&nid).cloned().unwrap_or_default();
                for alias in aliases {
                    active_signals_set.insert(alias.clone(), ());
                    wire_hits.push((f, alias.clone(), w, bv.clone()));
                }
            }
        }
        let mut push = |tf: usize, raw_arg: i64| {
            let cid = raw_arg.unsigned_abs() as u32;
            if visited.insert((tf, cid)) {
                queue.push_back((tf, cid));
            }
        };

        match line.op {
            Op::Input => {
                if let Some(sym) = &line.symbol {
                    let full_chk = if !top_prefix.is_empty() && !sym.contains('.') {
                        format!("{top_prefix}.{sym}")
                    } else {
                        sym.clone()
                    };
                    if !is_helper_name(sym)
                        && !vcd.clocks.contains(sym)
                        && !vcd.clocks.contains(&full_chk)
                    {
                        active_signals_set.insert(sym.clone(), ());
                        input_frames.entry(nid).or_default().push(f);
                    }
                }
            }
            Op::State => {
                if let Some(sym) = &line.symbol {
                    if !is_helper_name(sym) {
                        active_signals_set.insert(sym.clone(), ());
                        state_frames.entry(nid).or_default().push(f);
                    }
                }
                if f > 0 {
                    if let Some(&narg) = next_map.get(&nid) {
                        push(f - 1, narg);
                    }
                } else if let Some(&iarg) = init_map.get(&nid) {
                    push(0, iarg);
                }
            }
            Op::Ite if line.args.len() == 3 => {
                push(f, line.args[0]);
                match get_arg(&frame_vals[f], line.args[0])
                    .first()
                    .copied()
                    .flatten()
                {
                    Some(true) => push(f, line.args[1]),
                    Some(false) => push(f, line.args[2]),
                    None => {
                        push(f, line.args[1]);
                        push(f, line.args[2]);
                    }
                }
            }
            Op::And if line.args.len() == 2 => {
                let out_v = frame_vals[f].get(&nid).cloned().unwrap_or_default();
                if out_v.len() == 1 && out_v[0] == Some(false) {
                    let a0 = get_arg(&frame_vals[f], line.args[0])
                        .first()
                        .copied()
                        .flatten();
                    let a1 = get_arg(&frame_vals[f], line.args[1])
                        .first()
                        .copied()
                        .flatten();
                    if a0 == Some(false) && a1 != Some(false) {
                        push(f, line.args[0]);
                    } else if a1 == Some(false) && a0 != Some(false) {
                        push(f, line.args[1]);
                    } else {
                        push(f, line.args[0]);
                        push(f, line.args[1]);
                    }
                } else {
                    push(f, line.args[0]);
                    push(f, line.args[1]);
                }
            }
            Op::Or if line.args.len() == 2 => {
                let out_v = frame_vals[f].get(&nid).cloned().unwrap_or_default();
                if out_v.len() == 1 && out_v[0] == Some(true) {
                    let a0 = get_arg(&frame_vals[f], line.args[0])
                        .first()
                        .copied()
                        .flatten();
                    let a1 = get_arg(&frame_vals[f], line.args[1])
                        .first()
                        .copied()
                        .flatten();
                    if a0 == Some(true) && a1 != Some(true) {
                        push(f, line.args[0]);
                    } else if a1 == Some(true) && a0 != Some(true) {
                        push(f, line.args[1]);
                    } else {
                        push(f, line.args[0]);
                        push(f, line.args[1]);
                    }
                } else {
                    push(f, line.args[0]);
                    push(f, line.args[1]);
                }
            }
            Op::Implies if line.args.len() == 2 => {
                let out_v = frame_vals[f].get(&nid).cloned().unwrap_or_default();
                if out_v.len() == 1 && out_v[0] == Some(true) {
                    let a0 = get_arg(&frame_vals[f], line.args[0])
                        .first()
                        .copied()
                        .flatten();
                    let a1 = get_arg(&frame_vals[f], line.args[1])
                        .first()
                        .copied()
                        .flatten();
                    if a0 == Some(false) && a1 != Some(true) {
                        push(f, line.args[0]);
                    } else if a1 == Some(true) && a0 != Some(false) {
                        push(f, line.args[1]);
                    } else {
                        push(f, line.args[0]);
                        push(f, line.args[1]);
                    }
                } else {
                    push(f, line.args[0]);
                    push(f, line.args[1]);
                }
            }
            _ => {
                for &arg in &line.args {
                    push(f, arg);
                }
            }
        }
    }

    let mut events: Vec<CausalEvent> = Vec::new();
    for (sid, mut frames) in state_frames {
        frames.sort_unstable();
        frames.dedup();
        let Some(line) = m.line(sid) else { continue };
        let Some(sym) = &line.symbol else { continue };
        let w = line.sort.and_then(|s| m.width(s)).unwrap_or(1);
        for &f in &frames {
            let cur_bv = frame_vals[f].get(&sid).cloned().unwrap_or_default();
            if f == 0 {
                events.push(CausalEvent {
                    frame: 0,
                    signal: sym.clone(),
                    kind: "register",
                    width: w,
                    value: format_bv(&cur_bv),
                    prev_value: None,
                    reason: "initial_state",
                    macro_call: None,
                });
            } else {
                let prev_bv = frame_vals[f - 1].get(&sid).cloned().unwrap_or_default();
                if cur_bv != prev_bv {
                    events.push(CausalEvent {
                        frame: f,
                        signal: sym.clone(),
                        kind: "register",
                        width: w,
                        value: format_bv(&cur_bv),
                        prev_value: Some(format_bv(&prev_bv)),
                        reason: "register_transition",
                        macro_call: None,
                    });
                } else if f == fail_frame {
                    events.push(CausalEvent {
                        frame: f,
                        signal: sym.clone(),
                        kind: "register",
                        width: w,
                        value: format_bv(&cur_bv),
                        prev_value: None,
                        reason: "failure_operand",
                        macro_call: None,
                    });
                }
            }
        }
    }

    for (iid, mut frames) in input_frames {
        frames.sort_unstable();
        frames.dedup();
        let Some(line) = m.line(iid) else { continue };
        let Some(sym) = &line.symbol else { continue };
        let w = line.sort.and_then(|s| m.width(s)).unwrap_or(1);
        let mut last_bv: Option<Bv> = None;
        for &f in &frames {
            let cur_bv = frame_vals[f].get(&iid).cloned().unwrap_or_default();
            if last_bv.as_ref() != Some(&cur_bv) || f == fail_frame {
                events.push(CausalEvent {
                    frame: f,
                    signal: sym.clone(),
                    kind: "input",
                    width: w,
                    value: format_bv(&cur_bv),
                    prev_value: None,
                    reason: if f == fail_frame {
                        "failure_trigger"
                    } else {
                        "active_input"
                    },
                    macro_call: None,
                });
                last_bv = Some(cur_bv);
            }
        }
    }

    let mut seen_wires = HashSet::new();
    for (f, alias, w, bv) in wire_hits {
        if seen_wires.insert((f, alias.clone())) {
            events.push(CausalEvent {
                frame: f,
                signal: alias,
                kind: "wire",
                width: w,
                value: format_bv(&bv),
                prev_value: None,
                reason: "failure_operand",
                macro_call: None,
            });
        }
    }

    events.sort_by(|a, b| (a.frame, &a.signal, a.kind).cmp(&(b.frame, &b.signal, b.kind)));
    if max_events > 0 && events.len() > max_events {
        // Keep the tail leading directly into `fail_frame`.
        let skip = events.len() - max_events;
        events.drain(0..skip);
    }

    let active_signals: Vec<String> = active_signals_set.into_keys().collect();
    Ok(WhyCexReport {
        property: prop_name.to_string(),
        status: status.word().to_string(),
        failure_frame: fail_frame,
        total_frames: n_frames,
        static_cone_signals,
        active_slice_signals: active_signals.len(),
        active_signals,
        source: None,
        span: None,
        macro_call: None,
        events,
    })
}

fn count_static_user_cone(m: &Model, target_nid: u32, next_map: &HashMap<u32, i64>) -> usize {
    let mut seen_nodes = HashSet::new();
    let mut stack = vec![target_nid];
    let mut sigs = HashSet::new();
    while let Some(nid) = stack.pop() {
        if !seen_nodes.insert(nid) {
            continue;
        }
        let Some(l) = m.line(nid) else { continue };
        match l.op {
            Op::Input | Op::State => {
                if let Some(sym) = &l.symbol {
                    if !is_helper_name(sym) {
                        sigs.insert(sym.clone());
                    }
                }
                if l.op == Op::State {
                    if let Some(&narg) = next_map.get(&nid) {
                        stack.push(narg.unsigned_abs() as u32);
                    }
                }
            }
            _ => {
                stack.extend(l.args.iter().map(|a| a.unsigned_abs() as u32));
            }
        }
    }
    sigs.len()
}
