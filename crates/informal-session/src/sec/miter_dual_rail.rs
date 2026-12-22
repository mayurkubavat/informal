//! Exact 4-state dual-rail `(val, xmask)` BTOR2 miter builder for
//! `SecXMode::CareSet` and `SecXMode::DualRail`.

use super::{
    is_internal_helper, is_model_reset_constraint, is_x_source_input, sanitize_ident, strip_top,
    DualMiterInputs, DualTarget,
};
use informal_ir::{Model, Op};
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

/// Exact 4-state dual-rail `(val, xmask)` Btor2 miter builder for `SecXMode::CareSet`
/// (RTL X-as-don't-care) and `SecXMode::DualRail` (strict 4-state dual-rail equivalence).
pub(super) fn build_dual_rail_miter_btor2(
    inp: &DualMiterInputs<'_>,
    strict_dual_rail: bool,
    target: &DualTarget,
) -> Result<String, String> {
    let DualMiterInputs {
        m_spec,
        spec_top,
        m_imp,
        imp_top,
        input_pairs,
        state_pairs,
        lec,
        skip_steps,
        spec_half_cycle,
        imp_half_cycle,
    } = *inp;
    struct DrBuilder {
        out: String,
        next_id: u32,
        bv_sorts: HashMap<u32, u32>,
        zeros: HashMap<u32, u32>,
        ones: HashMap<u32, u32>,
        sort1: u32,
        pending_next: Vec<(u32, u32, i64)>,
        constraints: Vec<i64>,
        trace_outputs: Vec<(i64, String)>,
    }

    struct DrEmitSideOpts<'a> {
        m: &'a Model,
        top: &'a str,
        side: &'a str,
        lec: bool,
        align_to_half: bool,
        half_en: Option<u32>,
        shared_in: Option<&'a HashMap<u32, u32>>,
        shared_in_names: Option<&'a HashMap<u32, &'a str>>,
        kp_states_by_name: Option<&'a HashMap<u32, &'a str>>,
        shared_kp: Option<&'a HashMap<u32, u32>>,
        other_val: Option<&'a HashMap<u32, u32>>,
    }

    type DualRailMaps = (HashMap<u32, u32>, HashMap<u32, u32>);

    impl DrBuilder {
        fn new() -> Self {
            let mut b = Self {
                out: String::new(),
                next_id: 1,
                bv_sorts: HashMap::new(),
                zeros: HashMap::new(),
                ones: HashMap::new(),
                sort1: 0,
                pending_next: Vec::new(),
                constraints: Vec::new(),
                trace_outputs: Vec::new(),
            };
            b.sort1 = b.bv_sort(1);
            b
        }
        fn alloc(&mut self) -> u32 {
            let id = self.next_id;
            self.next_id += 1;
            id
        }
        fn bv_sort(&mut self, w: u32) -> u32 {
            if let Some(&s) = self.bv_sorts.get(&w) {
                return s;
            }
            let s = self.alloc();
            let _ = writeln!(self.out, "{s} sort bitvec {w}");
            self.bv_sorts.insert(w, s);
            s
        }
        fn zero(&mut self, w: u32) -> u32 {
            if let Some(&z) = self.zeros.get(&w) {
                return z;
            }
            let s = self.bv_sort(w);
            let z = self.alloc();
            let _ = writeln!(self.out, "{z} zero {s}");
            self.zeros.insert(w, z);
            z
        }
        fn ones(&mut self, w: u32) -> u32 {
            if let Some(&o) = self.ones.get(&w) {
                return o;
            }
            let s = self.bv_sort(w);
            let o = self.alloc();
            let _ = writeln!(self.out, "{o} ones {s}");
            self.ones.insert(w, o);
            o
        }
        fn unop(&mut self, op: &str, srt: u32, a: i64) -> u32 {
            let id = self.alloc();
            let _ = writeln!(self.out, "{id} {op} {srt} {a}");
            id
        }
        fn binop(&mut self, op: &str, srt: u32, a: i64, b: i64) -> u32 {
            let id = self.alloc();
            let _ = writeln!(self.out, "{id} {op} {srt} {a} {b}");
            id
        }
        fn ite(&mut self, srt: u32, c: i64, t: i64, e: i64) -> u32 {
            let id = self.alloc();
            let _ = writeln!(self.out, "{id} ite {srt} {c} {t} {e}");
            id
        }
        fn emit_side(&mut self, opts: &DrEmitSideOpts<'_>) -> Result<DualRailMaps, String> {
            let DrEmitSideOpts {
                m,
                top,
                side,
                lec,
                align_to_half,
                half_en,
                shared_in,
                shared_in_names,
                kp_states_by_name,
                shared_kp,
                other_val,
            } = *opts;
            let mut init_states: HashSet<u32> = HashSet::new();
            for l in m.with_op(Op::Init) {
                if let Some(&st) = l.args.first() {
                    init_states.insert(st.unsigned_abs() as u32);
                }
            }
            let mut val_map: HashMap<u32, u32> = HashMap::new();
            let mut x_map: HashMap<u32, u32> = HashMap::new();

            let v_of = |arg: i64, vm: &HashMap<u32, u32>| -> Result<i64, String> {
                let base = arg.unsigned_abs() as u32;
                let mapped = *vm
                    .get(&base)
                    .ok_or_else(|| format!("sec dual-rail ({side}): unmapped val node {base}"))?
                    as i64;
                Ok(if arg < 0 { -mapped } else { mapped })
            };
            let x_of = |arg: i64, xm: &HashMap<u32, u32>| -> Result<i64, String> {
                let base = arg.unsigned_abs() as u32;
                let mapped = *xm
                    .get(&base)
                    .ok_or_else(|| format!("sec dual-rail ({side}): unmapped x node {base}"))?
                    as i64;
                Ok(mapped)
            };

            for l in m.lines() {
                match l.op {
                    Op::Bad | Op::Justice | Op::Fair => continue,
                    Op::Output => {
                        if let (Some(&arg), Some(sym)) = (l.args.first(), l.symbol.as_deref()) {
                            let rel = strip_top(sym, Some(top));
                            if !is_internal_helper(rel) {
                                if let Ok(mapped) = v_of(arg, &val_map) {
                                    self.trace_outputs.push((mapped, format!("{side}.{rel}")));
                                }
                            }
                        }
                        continue;
                    }
                    Op::Constraint => {
                        let is_svlang_reset = is_model_reset_constraint(l.symbol.as_deref());
                        if (!lec && !align_to_half) || !is_svlang_reset {
                            let cv = v_of(l.args[0], &val_map)?;
                            let cx = x_of(l.args[0], &x_map)?;
                            let c = if is_svlang_reset
                                || self.zeros.get(&1).copied().map(i64::from) == Some(cx)
                            {
                                cv
                            } else {
                                self.binop("or", self.sort1, cv, cx) as i64
                            };
                            if !self.constraints.contains(&c) {
                                self.constraints.push(c);
                            }
                        }
                        continue;
                    }
                    Op::Init => {
                        let st_orig = l.args[0].unsigned_abs() as u32;
                        if lec
                            && (kp_states_by_name.is_some_and(|kp| kp.contains_key(&st_orig))
                                || shared_kp.is_some_and(|kp| kp.contains_key(&st_orig)))
                        {
                            continue;
                        }
                        let w = l
                            .sort
                            .and_then(|s| m.width(s))
                            .ok_or_else(|| "sec dual-rail: non-bitvec init".to_string())?;
                        let srt = self.bv_sort(w);
                        let st_v = val_map[&st_orig];
                        let st_x = x_map[&st_orig];
                        let iv = v_of(l.args[1], &val_map)?;
                        let ix = x_of(l.args[1], &x_map)?;
                        let n1 = self.alloc();
                        let _ = writeln!(self.out, "{n1} init {srt} {st_v} {iv}");
                        let n2 = self.alloc();
                        let _ = writeln!(self.out, "{n2} init {srt} {st_x} {ix}");
                        continue;
                    }
                    Op::Next => {
                        let st_orig = l.args[0].unsigned_abs() as u32;
                        if lec
                            && (kp_states_by_name.is_some_and(|kp| kp.contains_key(&st_orig))
                                || shared_kp.is_some_and(|kp| kp.contains_key(&st_orig)))
                        {
                            continue;
                        }
                        let w = l
                            .sort
                            .and_then(|s| m.width(s))
                            .ok_or_else(|| "sec dual-rail: non-bitvec next".to_string())?;
                        let srt = self.bv_sort(w);
                        let st_v = val_map[&st_orig];
                        let st_x = x_map[&st_orig];
                        let mut nv = v_of(l.args[1], &val_map)?;
                        let mut nx = x_of(l.args[1], &x_map)?;
                        if align_to_half {
                            if let Some(en) = half_en {
                                nv = self.ite(srt, en as i64, nv, st_v as i64) as i64;
                                nx = self.ite(srt, en as i64, nx, st_x as i64) as i64;
                            }
                        }
                        self.pending_next.push((srt, st_v, nv));
                        self.pending_next.push((srt, st_x, nx));
                        continue;
                    }
                    _ => {}
                }

                let w = l.sort.and_then(|s| m.width(s)).ok_or_else(|| {
                    format!(
                        "sec dual-rail ({side}): unsupported non-bitvec op {:?}",
                        l.op
                    )
                })?;
                let srt = self.bv_sort(w);

                match l.op {
                    Op::Const | Op::Constd | Op::Consth | Op::Zero | Op::One | Op::Ones => {
                        let nid = self.alloc();
                        let _ = write!(self.out, "{nid} {} {srt}", l.op.name());
                        for num in &l.nums {
                            let _ = write!(self.out, " {num}");
                        }
                        self.out.push('\n');
                        val_map.insert(l.id, nid);
                        let zx = self.zero(w);
                        x_map.insert(l.id, zx);
                    }
                    Op::Input => {
                        let raw = l.symbol.as_deref().unwrap_or("in");
                        let rel = strip_top(raw, Some(top));
                        if is_x_source_input(rel) {
                            let nid = self.alloc();
                            let _ = writeln!(self.out, "{nid} input {srt} {side}.{rel}");
                            let ox = self.ones(w);
                            val_map.insert(l.id, nid);
                            x_map.insert(l.id, ox);
                        } else if let (Some(sh), Some(ov)) = (shared_in, other_val) {
                            if let Some(&spec_in) = sh.get(&l.id) {
                                val_map.insert(l.id, ov[&spec_in]);
                                let zx = self.zero(w);
                                x_map.insert(l.id, zx);
                            } else {
                                let nid = self.alloc();
                                let _ = writeln!(self.out, "{nid} input {srt} {side}.{rel}");
                                val_map.insert(l.id, nid);
                                let zx = self.zero(w);
                                x_map.insert(l.id, zx);
                            }
                        } else {
                            let sym = if let Some(snames) = shared_in_names {
                                if let Some(&srel) = snames.get(&l.id) {
                                    format!("shared.{srel}")
                                } else {
                                    format!("{side}.{rel}")
                                }
                            } else {
                                format!("{side}.{rel}")
                            };
                            let nid = self.alloc();
                            let _ = writeln!(self.out, "{nid} input {srt} {sym}");
                            val_map.insert(l.id, nid);
                            let zx = self.zero(w);
                            x_map.insert(l.id, zx);
                        }
                    }
                    Op::State => {
                        if lec {
                            if let Some(kp) = kp_states_by_name {
                                if let Some(&kp_rel) = kp.get(&l.id) {
                                    let nid = self.alloc();
                                    let _ =
                                        writeln!(self.out, "{nid} input {srt} keypoint.{kp_rel}");
                                    val_map.insert(l.id, nid);
                                    let zx = self.zero(w);
                                    x_map.insert(l.id, zx);
                                    continue;
                                }
                            }
                            if let (Some(skp), Some(ov)) = (shared_kp, other_val) {
                                if let Some(&spec_st) = skp.get(&l.id) {
                                    val_map.insert(l.id, ov[&spec_st]);
                                    let zx = self.zero(w);
                                    x_map.insert(l.id, zx);
                                    continue;
                                }
                            }
                        }
                        let raw = l.symbol.as_deref().unwrap_or("st");
                        let rel = strip_top(raw, Some(top));
                        let st_v = self.alloc();
                        let _ = writeln!(self.out, "{st_v} state {srt} {side}.{rel}");
                        let st_x = self.alloc();
                        let _ = writeln!(self.out, "{st_x} state {srt} {side}.{rel}_x");
                        if !init_states.contains(&l.id) {
                            let ix_val = if is_internal_helper(rel) {
                                self.zero(w)
                            } else {
                                self.ones(w)
                            };
                            let ix = self.alloc();
                            let _ = writeln!(self.out, "{ix} init {srt} {st_x} {ix_val}");
                        }
                        val_map.insert(l.id, st_v);
                        x_map.insert(l.id, st_x);
                    }
                    Op::Not => {
                        let av = v_of(l.args[0], &val_map)?;
                        let ax = x_of(l.args[0], &x_map)?;
                        let nv = self.unop("not", srt, av);
                        val_map.insert(l.id, nv);
                        x_map.insert(l.id, ax as u32);
                    }
                    Op::And | Op::Nand => {
                        let (av, bv) = (v_of(l.args[0], &val_map)?, v_of(l.args[1], &val_map)?);
                        let (ax, bx) = (x_of(l.args[0], &x_map)?, x_of(l.args[1], &x_map)?);
                        let nv = self.binop(l.op.name(), srt, av, bv);
                        let a_k0 = self.binop("and", srt, -av, -ax);
                        let b_k0 = self.binop("and", srt, -bv, -bx);
                        let any_k0 = self.binop("or", srt, a_k0 as i64, b_k0 as i64);
                        let any_x = self.binop("or", srt, ax, bx);
                        let nx = self.binop("and", srt, any_x as i64, -(any_k0 as i64));
                        val_map.insert(l.id, nv);
                        x_map.insert(l.id, nx);
                    }
                    Op::Or | Op::Nor => {
                        let (av, bv) = (v_of(l.args[0], &val_map)?, v_of(l.args[1], &val_map)?);
                        let (ax, bx) = (x_of(l.args[0], &x_map)?, x_of(l.args[1], &x_map)?);
                        let nv = self.binop(l.op.name(), srt, av, bv);
                        let a_k1 = self.binop("and", srt, av, -ax);
                        let b_k1 = self.binop("and", srt, bv, -bx);
                        let any_k1 = self.binop("or", srt, a_k1 as i64, b_k1 as i64);
                        let any_x = self.binop("or", srt, ax, bx);
                        let nx = self.binop("and", srt, any_x as i64, -(any_k1 as i64));
                        val_map.insert(l.id, nv);
                        x_map.insert(l.id, nx);
                    }
                    Op::Xor | Op::Xnor | Op::Iff => {
                        let (av, bv) = (v_of(l.args[0], &val_map)?, v_of(l.args[1], &val_map)?);
                        let (ax, bx) = (x_of(l.args[0], &x_map)?, x_of(l.args[1], &x_map)?);
                        let nv = self.binop(l.op.name(), srt, av, bv);
                        let nx = self.binop("or", srt, ax, bx);
                        val_map.insert(l.id, nv);
                        x_map.insert(l.id, nx);
                    }
                    Op::Implies => {
                        let (av, bv) = (v_of(l.args[0], &val_map)?, v_of(l.args[1], &val_map)?);
                        let (ax, bx) = (x_of(l.args[0], &x_map)?, x_of(l.args[1], &x_map)?);
                        let nv = self.binop("implies", srt, av, bv);
                        let a_k0 = self.binop("and", srt, -av, -ax);
                        let b_k1 = self.binop("and", srt, bv, -bx);
                        let dom = self.binop("or", srt, a_k0 as i64, b_k1 as i64);
                        let any_x = self.binop("or", srt, ax, bx);
                        let nx = self.binop("and", srt, any_x as i64, -(dom as i64));
                        val_map.insert(l.id, nv);
                        x_map.insert(l.id, nx);
                    }
                    Op::Ite => {
                        let (cv, tv, ev) = (
                            v_of(l.args[0], &val_map)?,
                            v_of(l.args[1], &val_map)?,
                            v_of(l.args[2], &val_map)?,
                        );
                        let (cx, tx, ex) = (
                            x_of(l.args[0], &x_map)?,
                            x_of(l.args[1], &x_map)?,
                            x_of(l.args[2], &x_map)?,
                        );
                        let nv_det = self.ite(srt, cv, tv, ev);
                        let nv = self.ite(srt, cx, tv, nv_det as i64);
                        let nx_det = self.ite(srt, cv, tx, ex);
                        let t_xor_e = self.binop("xor", srt, tv, ev);
                        let tx_or_ex = self.binop("or", srt, tx, ex);
                        let x_ambig = self.binop("or", srt, tx_or_ex as i64, t_xor_e as i64);
                        let nx = self.ite(srt, cx, x_ambig as i64, nx_det as i64);
                        val_map.insert(l.id, nv);
                        x_map.insert(l.id, nx);
                    }
                    Op::Slice => {
                        let av = v_of(l.args[0], &val_map)?;
                        let ax = x_of(l.args[0], &x_map)?;
                        let nv = self.alloc();
                        let _ = writeln!(
                            self.out,
                            "{nv} slice {srt} {av} {} {}",
                            l.nums[0], l.nums[1]
                        );
                        let nx = self.alloc();
                        let _ = writeln!(
                            self.out,
                            "{nx} slice {srt} {ax} {} {}",
                            l.nums[0], l.nums[1]
                        );
                        val_map.insert(l.id, nv);
                        x_map.insert(l.id, nx);
                    }
                    Op::Concat => {
                        let (av, bv) = (v_of(l.args[0], &val_map)?, v_of(l.args[1], &val_map)?);
                        let (ax, bx) = (x_of(l.args[0], &x_map)?, x_of(l.args[1], &x_map)?);
                        let nv = self.binop("concat", srt, av, bv);
                        let nx = self.binop("concat", srt, ax, bx);
                        val_map.insert(l.id, nv);
                        x_map.insert(l.id, nx);
                    }
                    Op::Uext | Op::Sext => {
                        let av = v_of(l.args[0], &val_map)?;
                        let ax = x_of(l.args[0], &x_map)?;
                        let nv = self.alloc();
                        let _ = writeln!(self.out, "{nv} {} {srt} {av} {}", l.op.name(), l.nums[0]);
                        let nx = self.alloc();
                        let _ = writeln!(self.out, "{nx} {} {srt} {ax} {}", l.op.name(), l.nums[0]);
                        val_map.insert(l.id, nv);
                        x_map.insert(l.id, nx);
                    }
                    Op::Eq | Op::Neq => {
                        let (av, bv) = (v_of(l.args[0], &val_map)?, v_of(l.args[1], &val_map)?);
                        let (ax, bx) = (x_of(l.args[0], &x_map)?, x_of(l.args[1], &x_map)?);
                        let aw = m
                            .line(l.args[0].unsigned_abs() as u32)
                            .and_then(|al| al.sort)
                            .and_then(|s| m.width(s))
                            .unwrap_or(1);
                        let asrt = self.bv_sort(aw);
                        let nv = self.binop(l.op.name(), srt, av, bv);
                        let ax_or_bx = self.binop("or", asrt, ax, bx);
                        // IEEE 1800-2023 §11.4.5: `==` / `!=` yield `1'bx` whenever any
                        // bit of either operand is X/Z, even if another known bit differs.
                        let nx = self.unop("redor", self.sort1, ax_or_bx as i64);
                        val_map.insert(l.id, nv);
                        x_map.insert(l.id, nx);
                    }
                    Op::Redor | Op::Redand | Op::Redxor => {
                        let av = v_of(l.args[0], &val_map)?;
                        let ax = x_of(l.args[0], &x_map)?;
                        let aw = m
                            .line(l.args[0].unsigned_abs() as u32)
                            .and_then(|al| al.sort)
                            .and_then(|s| m.width(s))
                            .unwrap_or(1);
                        let asrt = self.bv_sort(aw);
                        let nv = self.unop(l.op.name(), srt, av);
                        let any_x = self.unop("redor", self.sort1, ax);
                        let nx = match l.op {
                            Op::Redor => {
                                let k1 = self.binop("and", asrt, av, -ax);
                                let has_k1 = self.unop("redor", self.sort1, k1 as i64);
                                self.binop("and", self.sort1, any_x as i64, -(has_k1 as i64))
                            }
                            Op::Redand => {
                                let k0 = self.binop("and", asrt, -av, -ax);
                                let has_k0 = self.unop("redor", self.sort1, k0 as i64);
                                self.binop("and", self.sort1, any_x as i64, -(has_k0 as i64))
                            }
                            _ => any_x,
                        };
                        val_map.insert(l.id, nv);
                        x_map.insert(l.id, nx);
                    }
                    _ => {
                        // IEEE 1800 4-state arithmetic / shift / compare: any X bit on any operand
                        // turns the entire result into all-X (`ones(w)`).
                        let v_args: Result<Vec<i64>, String> =
                            l.args.iter().map(|&a| v_of(a, &val_map)).collect();
                        let v_args = v_args?;
                        let nv = self.alloc();
                        let _ = write!(self.out, "{nv} {} {srt}", l.op.name());
                        for a in &v_args {
                            let _ = write!(self.out, " {a}");
                        }
                        for num in &l.nums {
                            let _ = write!(self.out, " {num}");
                        }
                        self.out.push('\n');

                        let mut any_x: Option<u32> = None;
                        for &a in &l.args {
                            let ax = x_of(a, &x_map)?;
                            let r = self.unop("redor", self.sort1, ax);
                            any_x = Some(match any_x {
                                None => r,
                                Some(prev) => self.binop("or", self.sort1, prev as i64, r as i64),
                            });
                        }
                        if matches!(l.op, Op::Udiv | Op::Urem | Op::Sdiv | Op::Srem | Op::Smod) {
                            if let Some(&bv) = v_args.get(1) {
                                // IEEE 1800-2023 §11.4.3: division/modulo by zero produces all-X.
                                let div_nonzero = self.unop("redor", self.sort1, bv);
                                let div_zero = self.unop("not", self.sort1, div_nonzero as i64);
                                any_x = Some(match any_x {
                                    None => div_zero,
                                    Some(prev) => {
                                        self.binop("or", self.sort1, prev as i64, div_zero as i64)
                                    }
                                });
                            }
                        }
                        let nx = match any_x {
                            None => self.zero(w),
                            Some(ax1) => {
                                if w == 1 {
                                    ax1
                                } else {
                                    let ox = self.ones(w);
                                    let zx = self.zero(w);
                                    self.ite(srt, ax1 as i64, ox as i64, zx as i64)
                                }
                            }
                        };
                        val_map.insert(l.id, nv);
                        x_map.insert(l.id, nx);
                    }
                }
            }

            Ok((val_map, x_map))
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

    let mut b = DrBuilder::new();
    let align_spec_to_half = !lec && !spec_half_cycle && imp_half_cycle;
    let align_imp_to_half = !lec && spec_half_cycle && !imp_half_cycle;
    let any_half_cycle = !lec && (spec_half_cycle || imp_half_cycle);
    let half_en: Option<u32> = if any_half_cycle {
        let o1 = b.ones(1);
        let st = b.alloc();
        let _ = writeln!(b.out, "{st} state {} informal_sec_half_en", b.sort1);
        let ini = b.alloc();
        let _ = writeln!(b.out, "{ini} init {} {st} {o1}", b.sort1);
        let inv = b.unop("not", b.sort1, st as i64);
        b.pending_next.push((b.sort1, st, inv as i64));
        Some(st)
    } else {
        None
    };

    let (spec_vmap, spec_xmap) = b.emit_side(&DrEmitSideOpts {
        m: m_spec,
        top: spec_top,
        side: "spec",
        lec,
        align_to_half: align_spec_to_half,
        half_en,
        shared_in: None,
        shared_in_names: Some(&spec_shared_in_name),
        kp_states_by_name: Some(&spec_kp_state),
        shared_kp: None,
        other_val: None,
    })?;
    let (imp_vmap, imp_xmap) = b.emit_side(&DrEmitSideOpts {
        m: m_imp,
        top: imp_top,
        side: "imp",
        lec,
        align_to_half: align_imp_to_half,
        half_en,
        shared_in: Some(&imp_to_shared_in),
        shared_in_names: None,
        kp_states_by_name: None,
        shared_kp: Some(&imp_to_spec_state),
        other_val: Some(&spec_vmap),
    })?;

    let v_ref = |arg: i64, vm: &HashMap<u32, u32>| -> i64 {
        let base = arg.unsigned_abs() as u32;
        let mapped = vm[&base] as i64;
        if arg < 0 {
            -mapped
        } else {
            mapped
        }
    };
    let x_ref =
        |arg: i64, xm: &HashMap<u32, u32>| -> i64 { xm[&(arg.unsigned_abs() as u32)] as i64 };

    let mut spec_v = v_ref(target.spec_ref, &spec_vmap);
    let mut spec_x = x_ref(target.spec_ref, &spec_xmap);
    let imp_v = v_ref(target.imp_ref, &imp_vmap);
    let imp_x = x_ref(target.imp_ref, &imp_xmap);
    b.trace_outputs
        .push((spec_v, format!("spec.{}", target.spec_sig)));
    b.trace_outputs
        .push((spec_x, format!("spec.{}_x", target.spec_sig)));
    b.trace_outputs
        .push((imp_v, format!("imp.{}", target.imp_sig)));
    b.trace_outputs
        .push((imp_x, format!("imp.{}_x", target.imp_sig)));

    let sort_tgt = b.bv_sort(target.width);
    if !lec && target.latency > 0 {
        let z_tgt = b.zero(target.width);
        for stage in 0..target.latency {
            let st_v = b.alloc();
            let _ = writeln!(
                b.out,
                "{st_v} state {sort_tgt} spec._sec_dly_{}_{stage}",
                sanitize_ident(&target.spec_sig)
            );
            let iv = b.alloc();
            let _ = writeln!(b.out, "{iv} init {sort_tgt} {st_v} {z_tgt}");
            let st_x = b.alloc();
            let _ = writeln!(
                b.out,
                "{st_x} state {sort_tgt} spec._sec_dlyx_{}_{stage}",
                sanitize_ident(&target.spec_sig)
            );
            let ix = b.alloc();
            let _ = writeln!(b.out, "{ix} init {sort_tgt} {st_x} {z_tgt}");
            let (nv, nx) = if let Some(en) = half_en {
                (
                    b.ite(sort_tgt, en as i64, spec_v, st_v as i64) as i64,
                    b.ite(sort_tgt, en as i64, spec_x, st_x as i64) as i64,
                )
            } else {
                (spec_v, spec_x)
            };
            b.pending_next.push((sort_tgt, st_v, nv));
            b.pending_next.push((sort_tgt, st_x, nx));
            spec_v = st_v as i64;
            spec_x = st_x as i64;
        }
    }

    let latency_steps = if any_half_cycle {
        target.latency * 2
    } else {
        target.latency
    };
    let warmup = if lec { 0 } else { skip_steps + latency_steps };
    let mut gate_ref: Option<i64> = None;
    if warmup > 0 {
        let z1 = b.zero(1);
        let o1 = b.ones(1);
        let mut cur = o1 as i64;
        for step in 0..warmup {
            let st = b.alloc();
            let _ = writeln!(b.out, "{st} state {} informal_sec_warmup_{step}", b.sort1);
            let ini = b.alloc();
            let _ = writeln!(b.out, "{ini} init {} {st} {z1}", b.sort1);
            b.pending_next.push((b.sort1, st, cur));
            cur = st as i64;
        }
        gate_ref = Some(cur);
    }

    let spec_known = b.unop("not", sort_tgt, spec_x);
    let val_xor = b.binop("xor", sort_tgt, spec_v, imp_v);
    let diff = if strict_dual_rail {
        // Strict 4-state dual-rail: (spec_x != imp_x) || redor(~spec_x & (spec_v ^ imp_v))
        let x_diff = b.binop("neq", b.sort1, spec_x, imp_x);
        let known_diff_bits = b.binop("and", sort_tgt, spec_known as i64, val_xor as i64);
        let known_diff = b.unop("redor", b.sort1, known_diff_bits as i64);
        b.binop("or", b.sort1, x_diff as i64, known_diff as i64) as i64
    } else {
        // RTL X-as-don't-care (care-set): redor(~spec_x & (imp_x | (spec_v ^ imp_v)))
        let imp_bad = b.binop("or", sort_tgt, imp_x, val_xor as i64);
        let masked = b.binop("and", sort_tgt, spec_known as i64, imp_bad as i64);
        b.unop("redor", b.sort1, masked as i64) as i64
    };

    let bad_cond = match gate_ref {
        None => diff,
        Some(g) => b.binop("and", b.sort1, g, diff) as i64,
    };

    let pending_next = std::mem::take(&mut b.pending_next);
    for (srt, st, nxt) in pending_next {
        let nid = b.alloc();
        let _ = writeln!(b.out, "{nid} next {srt} {st} {nxt}");
    }
    let constraints = std::mem::take(&mut b.constraints);
    for c in constraints {
        let nid = b.alloc();
        let _ = writeln!(b.out, "{nid} constraint {c}");
    }
    let bad_id = b.alloc();
    let _ = writeln!(b.out, "{bad_id} bad {bad_cond} {}", target.name);

    let trace_outputs = std::mem::take(&mut b.trace_outputs);
    if !trace_outputs.is_empty() {
        let _ = writeln!(b.out, "{}", informal_svlang::TRACE_MARKER);
        let mut seen_out = HashSet::new();
        for (nref, name) in trace_outputs {
            if seen_out.insert(name.clone()) {
                let oid = b.alloc();
                let _ = writeln!(b.out, "{oid} output {nref} {name}");
            }
        }
    }

    Ok(b.out)
}
