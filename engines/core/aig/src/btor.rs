//! Bit-blasting Btor2 into an AIG: states become latches (one per bit),
//! inputs become inputs, `bad` and `constraint` lines carry over. Liveness
//! (`justice` with `fair`) becomes a `bad` by liveness to safety
//! ([`crate::l2s`]). Arrays are not supported at bit level.

use crate::words::Word;
use crate::{neg, Aig, Init, Lit, FALSE, TRUE};
use anyhow::{anyhow, bail, Result};
use informal_ir::{Line, Model, Op, Sort};
use std::collections::{HashMap, HashSet};

/// Computes lines that transitively depend on `Sort::Array` / `Op::Read` / `Op::Write`.
/// Bails if any `bad`, `constraint`, `fair`, or `justice` cone reaches an array, or if
/// a model has arrays without any property lines; otherwise returns dead array-tainted
/// line IDs that can be skipped without affecting property semantics.
fn dead_array_lines(m: &Model) -> Result<HashSet<u32>> {
    let is_array_line = |l: &Line| -> bool {
        l.sort
            .and_then(|s| m.sort(s))
            .is_some_and(|s| matches!(s, Sort::Array { .. }))
            || matches!(l.op, Op::Read | Op::Write)
    };
    if !m.lines().any(is_array_line) {
        return Ok(HashSet::new());
    }
    let has_props = m
        .lines()
        .any(|l| matches!(l.op, Op::Bad | Op::Fair | Op::Justice));
    if !has_props {
        bail!("arrays are not supported at bit level yet");
    }

    let mut state_deps: HashMap<u32, Vec<u32>> = HashMap::new();
    for l in m.lines() {
        if matches!(l.op, Op::Init | Op::Next) && l.args.len() >= 2 {
            state_deps
                .entry(l.args[0].unsigned_abs() as u32)
                .or_default()
                .push(l.args[1].unsigned_abs() as u32);
        }
    }

    let mut prop_cone: HashSet<u32> = HashSet::new();
    let mut stack: Vec<u32> = Vec::new();
    for l in m.lines() {
        if matches!(l.op, Op::Bad | Op::Constraint | Op::Fair | Op::Justice)
            && prop_cone.insert(l.id)
        {
            stack.push(l.id);
        }
    }
    while let Some(id) = stack.pop() {
        let Some(l) = m.line(id) else { continue };
        if is_array_line(l) {
            bail!("arrays are not supported at bit level yet");
        }
        for &a in &l.args {
            let aid = a.unsigned_abs() as u32;
            if prop_cone.insert(aid) {
                stack.push(aid);
            }
        }
        if l.op == Op::State {
            if let Some(deps) = state_deps.get(&id) {
                for &dep in deps {
                    if prop_cone.insert(dep) {
                        stack.push(dep);
                    }
                }
            }
        }
    }

    let mut tainted: HashSet<u32> = m
        .lines()
        .filter(|l| is_array_line(l))
        .map(|l| l.id)
        .collect();
    let mut changed = true;
    while changed {
        changed = false;
        for l in m.lines() {
            if tainted.contains(&l.id) {
                continue;
            }
            if l.args
                .iter()
                .any(|a| tainted.contains(&(a.unsigned_abs() as u32)))
            {
                tainted.insert(l.id);
                changed = true;
                if matches!(l.op, Op::Init | Op::Next) && !l.args.is_empty() {
                    let st = l.args[0].unsigned_abs() as u32;
                    if tainted.insert(st) {
                        changed = true;
                    }
                }
            }
        }
    }
    Ok(tainted)
}

/// Bit positions of a Btor2 bit-vector `state` in the AIG returned by
/// [`from_btor2_raw`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Btor2StateBits {
    /// 0-based index among all `state` declarations in file order (`BtorSim` numbering).
    pub state_idx: usize,
    /// Btor2 line ID.
    pub line_id: u32,
    /// Optional symbol name from the Btor2 file (or `s<id>` fallback).
    pub name: String,
    /// Bit-vector width (`> 0`).
    pub width: usize,
    /// Whether the Btor2 file defines an `init` line for this state.
    pub has_init: bool,
    /// Starting index in `Aig::latches` (LSB-first: `latch_offset..latch_offset + width`).
    pub latch_offset: usize,
    /// If the state has no `next` line, [`from_btor2_raw`] models its free
    /// subsequent-cycle values as synthetic inputs starting here in `Aig::inputs`.
    pub free_next_input_offset: Option<usize>,
}

/// Bit positions of a Btor2 bit-vector `input` in the AIG returned by
/// [`from_btor2_raw`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Btor2InputBits {
    /// 0-based index among all `input` declarations in file order (`BtorSim` numbering).
    pub input_idx: usize,
    /// Btor2 line ID.
    pub line_id: u32,
    /// Optional symbol name from the Btor2 file (or `i<id>` fallback).
    pub name: String,
    /// Bit-vector width (`> 0`).
    pub width: usize,
    /// Starting index in `Aig::inputs` (LSB-first: `input_offset..input_offset + width`).
    pub input_offset: usize,
}

/// Exact mapping between a Btor2 model's `state`/`input` declarations and the
/// flat latch/input vectors produced by [`from_btor2_raw`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Btor2BitLayout {
    /// Bit-level layout for every kept bit-vector `state` in declaration order.
    pub states: Vec<Btor2StateBits>,
    /// Bit-level layout for every kept bit-vector `input` in declaration order.
    pub inputs: Vec<Btor2InputBits>,
    /// Total number of latches in the lowered AIG.
    pub total_latches: usize,
    /// Total number of primary inputs in the lowered AIG (including synthetic free-next inputs).
    pub total_inputs: usize,
}

/// Validate that `l` (`Op::Init` or `Op::Next`) targets a positive `Op::State` node.
fn state_target(m: &Model, l: &Line) -> Result<u32> {
    if l.args.len() < 2 {
        bail!("line {}: {} requires 2 arguments", l.id, l.op.name());
    }
    let raw = l.args[0];
    if raw <= 0 {
        bail!(
            "line {}: {} target {raw} must be a positive state id",
            l.id,
            l.op.name()
        );
    }
    let sid = raw as u32;
    match m.line(sid) {
        Some(target) if target.op == Op::State => Ok(sid),
        _ => bail!(
            "line {}: {} target {sid} does not refer to a state",
            l.id,
            l.op.name()
        ),
    }
}

/// Compute the bit layout matching [`from_btor2_raw`] so a bit-level counterexample
/// trace can be lifted back to a `BtorSim`-checkable Btor2 witness with zero drift.
pub fn bit_layout(m: &Model) -> Result<Btor2BitLayout> {
    let array_tainted = dead_array_lines(m)?;
    let bb = Blaster { m };
    let mut has_init: HashSet<u32> = HashSet::new();
    for l in m.with_op(Op::Init) {
        if !array_tainted.contains(&l.id) {
            has_init.insert(state_target(m, l)?);
        }
    }
    let mut has_next: HashSet<u32> = HashSet::new();
    for l in m.with_op(Op::Next) {
        if !array_tainted.contains(&l.id) {
            has_next.insert(state_target(m, l)?);
        }
    }

    let mut states = Vec::new();
    let mut state_idx = 0usize;
    let mut latch_offset = 0usize;
    for l in m.lines() {
        if l.op != Op::State {
            continue;
        }
        let idx = state_idx;
        state_idx += 1;
        if array_tainted.contains(&l.id) {
            continue;
        }
        let width = bb.width(l)? as usize;
        let name = l.symbol.clone().unwrap_or_else(|| format!("s{}", l.id));
        states.push(Btor2StateBits {
            state_idx: idx,
            line_id: l.id,
            name,
            width,
            has_init: has_init.contains(&l.id),
            latch_offset,
            free_next_input_offset: None,
        });
        latch_offset += width;
    }

    let mut inputs = Vec::new();
    let mut input_idx = 0usize;
    let mut input_offset = 0usize;
    for l in m.lines() {
        if l.op != Op::Input {
            continue;
        }
        let idx = input_idx;
        input_idx += 1;
        if array_tainted.contains(&l.id) {
            continue;
        }
        let width = bb.width(l)? as usize;
        let name = l.symbol.clone().unwrap_or_else(|| format!("i{}", l.id));
        inputs.push(Btor2InputBits {
            input_idx: idx,
            line_id: l.id,
            name,
            width,
            input_offset,
        });
        input_offset += width;
    }

    // Match lines 215-225 of `from_btor2_raw`: states without `next` receive
    // synthetic inputs appended in declaration order after all real inputs.
    for st in &mut states {
        if !has_next.contains(&st.line_id) {
            st.free_next_input_offset = Some(input_offset);
            input_offset += st.width;
        }
    }

    Ok(Btor2BitLayout {
        states,
        inputs,
        total_latches: latch_offset,
        total_inputs: input_offset,
    })
}

/// Bit-blast a Btor2 model, converting any liveness (`justice` / `fair`)
/// properties to safety via [`crate::l2s::to_safety`].
pub fn from_btor2(m: &Model) -> Result<Aig> {
    let mut g = from_btor2_raw(m)?;
    // Every safety engine, pass and certificate gets an ordinary safety model.
    crate::l2s::to_safety(&mut g);
    Ok(g)
}

/// Bit-blast a Btor2 model, keeping [`Aig::justice`] and [`Aig::fairness`]
/// untouched before liveness-to-safety conversion.
pub fn from_btor2_raw(m: &Model) -> Result<Aig> {
    let array_tainted = dead_array_lines(m)?;
    let bb = Blaster { m };
    let mut g = Aig::new();
    let mut f: HashMap<u32, Word> = HashMap::new();
    // Latches first: init and next expressions may refer to any line.
    for l in m.lines() {
        if array_tainted.contains(&l.id) {
            continue;
        }
        if l.op == Op::State {
            let w = bb.width(l)?;
            let bits: Word = (0..w).map(|_| g.latch(Init::Free)).collect();
            for (i, &b) in bits.iter().enumerate() {
                let name = l.symbol.clone().unwrap_or_else(|| format!("s{}", l.id));
                g.names
                    .insert(b >> 1, if w == 1 { name } else { format!("{name}[{i}]") });
            }
            f.insert(l.id, bits);
        }
    }
    for l in m.lines() {
        if array_tainted.contains(&l.id) {
            continue;
        }
        let w = match l.op {
            Op::State => continue,
            Op::Input => {
                let w = bb.width(l)?;
                let bits: Word = (0..w).map(|_| g.input()).collect();
                let name = l.symbol.clone().unwrap_or_else(|| format!("i{}", l.id));
                for (i, &b) in bits.iter().enumerate() {
                    g.names.insert(
                        b >> 1,
                        if w == 1 {
                            name.clone()
                        } else {
                            format!("{name}[{i}]")
                        },
                    );
                }
                bits
            }
            Op::Init | Op::Next => {
                let sid = state_target(m, l)?;
                let s = f
                    .get(&sid)
                    .ok_or_else(|| anyhow!("line {}: unknown state {sid}", l.id))?
                    .clone();
                let v = bb.get(&f, &g, l.args[1])?;
                if s.len() != v.len() || l.sort.is_some() && bb.width(l)? as usize != s.len() {
                    bail!(
                        "line {}: {} width mismatch (state {}, value {})",
                        l.id,
                        l.op.name(),
                        s.len(),
                        v.len()
                    );
                }
                for (b, x) in s.iter().zip(v) {
                    if l.op == Op::Init {
                        let init = match x {
                            FALSE => Init::Zero,
                            TRUE => Init::One,
                            e => Init::Expr(e),
                        };
                        g.set_init(*b, init);
                    } else {
                        g.set_next(*b, x);
                    }
                }
                continue;
            }
            Op::Bad => {
                let b = bb.get(&f, &g, l.args[0])?[0];
                g.bads.push(b);
                continue;
            }
            Op::Constraint => {
                let c = bb.get(&f, &g, l.args[0])?[0];
                g.constraints.push(c);
                continue;
            }
            Op::Output => {
                if let Some(name) = &l.symbol {
                    let bits = bb.get(&f, &g, l.args[0])?;
                    g.outputs.push((name.clone(), bits));
                }
                continue;
            }
            Op::Fair => {
                let c = bb.get(&f, &g, l.args[0])?[0];
                g.fairness.push(c);
                continue;
            }
            Op::Justice => {
                let mut conditions = Vec::with_capacity(l.args.len());
                for a in &l.args {
                    conditions.push(bb.get(&f, &g, *a)?[0]);
                }
                g.justice.push(conditions);
                continue;
            }
            _ => bb.encode(&mut g, &f, l)?,
        };
        f.insert(l.id, w);
    }
    // A state with no `next` keeps a free value every cycle: model it as a
    // latch fed by a named fresh input so named witnesses and replay preserve it.
    let missing: Vec<(Lit, String)> = {
        let mut has: HashSet<u32> = HashSet::new();
        for l in m.with_op(Op::Next) {
            if !array_tainted.contains(&l.id) {
                has.insert(state_target(m, l)?);
            }
        }
        m.with_op(Op::State)
            .filter(|l| !array_tainted.contains(&l.id) && !has.contains(&l.id))
            .flat_map(|l| {
                let sym = l.symbol.clone().unwrap_or_else(|| format!("s{}", l.id));
                let bits = &f[&l.id];
                let w = bits.len();
                bits.iter().enumerate().map(move |(bit, &b)| {
                    let name = if w == 1 {
                        format!("{sym}$next_free")
                    } else {
                        format!("{sym}[{bit}]$next_free")
                    };
                    (b, name)
                })
            })
            .collect()
    };
    for (b, name) in missing {
        let i = g.input();
        g.names.insert(i >> 1, name);
        g.set_next(b, i);
    }
    Ok(g)
}

struct Blaster<'m> {
    m: &'m Model,
}

impl Blaster<'_> {
    fn width(&self, l: &Line) -> Result<u32> {
        let s = l.sort.ok_or_else(|| anyhow!("line {} has no sort", l.id))?;
        self.m
            .width(s)
            .ok_or_else(|| anyhow!("line {} is not a bit-vector", l.id))
    }

    fn get(&self, f: &HashMap<u32, Word>, g: &Aig, a: i64) -> Result<Word> {
        let w = f
            .get(&(a.unsigned_abs() as u32))
            .ok_or_else(|| anyhow!("node {} used before it is defined", a.abs()))?;
        Ok(if a < 0 { g.not_w(w) } else { w.clone() })
    }

    fn encode(&self, g: &mut Aig, f: &HashMap<u32, Word>, l: &Line) -> Result<Word> {
        let w = self.width(l)? as usize;
        if w == 0 {
            bail!("line {}: zero-width bit-vector sort", l.id);
        }
        let arg = |i: usize| -> Result<Word> { self.get(f, g, l.args[i]) };
        let num = |i: usize| -> Result<usize> {
            l.nums
                .get(i)
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| anyhow!("line {}: bad number", l.id))
        };
        let a = (!l.args.is_empty()).then(|| arg(0)).transpose()?;
        let b = (l.args.len() > 1).then(|| arg(1)).transpose()?;
        let c = (l.args.len() > 2).then(|| arg(2)).transpose()?;
        fn req(opt: Option<&Word>, id: u32, idx: usize) -> Result<&Word> {
            opt.ok_or_else(|| anyhow!("line {id}: missing operand {idx}"))
        }
        let un = || -> Result<&Word> {
            let x = req(a.as_ref(), l.id, 1)?;
            if x.len() != w {
                bail!("line {}: {} width mismatch", l.id, l.op.name());
            }
            Ok(x)
        };
        let red = || -> Result<&Word> {
            if w != 1 {
                bail!("line {}: {} sort width must be 1", l.id, l.op.name());
            }
            req(a.as_ref(), l.id, 1)
        };
        let eq_pair = |exp: Option<usize>| -> Result<(&Word, &Word)> {
            let (x, y) = (req(a.as_ref(), l.id, 1)?, req(b.as_ref(), l.id, 2)?);
            if x.len() != y.len() || exp.is_some_and(|e| x.len() != e) {
                bail!("line {}: {} width mismatch", l.id, l.op.name());
            }
            Ok((x, y))
        };
        let bin = |g: &mut Aig, op: fn(&mut Aig, &Word, &Word) -> Word| -> Result<Word> {
            let (x, y) = eq_pair(Some(w))?;
            Ok(op(g, x, y))
        };
        let zip_op = |g: &mut Aig, op: fn(&mut Aig, Lit, Lit) -> Lit| -> Result<Word> {
            let (x, y) = eq_pair(Some(w))?;
            Ok(g.zip(x, y, op))
        };
        let cmp_raw = || -> Result<(&Word, &Word)> {
            if w != 1 {
                bail!("line {}: {} sort width must be 1", l.id, l.op.name());
            }
            eq_pair(None)
        };
        let cmp = |g: &mut Aig, op: fn(&mut Aig, &Word, &Word) -> Lit| -> Result<Word> {
            let (x, y) = cmp_raw()?;
            Ok(vec![op(g, x, y)])
        };
        let bit = |x: Lit| vec![x];
        let num0 = || {
            l.nums
                .first()
                .ok_or_else(|| anyhow!("line {}: missing constant", l.id))
        };
        Ok(match l.op {
            Op::Zero => g.konst((0..w).map(|_| false)),
            Op::One => g.konst((0..w).map(|i| i == 0)),
            Op::Ones => g.konst((0..w).map(|_| true)),
            Op::Const => {
                let s = num0()?;
                g.konst(
                    (0..w).map(|i| s.as_bytes().get(s.len().wrapping_sub(1 + i)) == Some(&b'1')),
                )
            }
            Op::Constd => g.konst(decimal_bits(num0()?, w)?),
            Op::Consth => g.konst(hex_bits(num0()?, w)?),
            Op::Sext | Op::Uext => {
                let mut v = req(a.as_ref(), l.id, 1)?.clone();
                if w < v.len() {
                    bail!(
                        "line {}: {} target width {w} is smaller than operand width {}",
                        l.id,
                        l.op.name(),
                        v.len()
                    );
                }
                let fill = if l.op == Op::Sext {
                    *v.last()
                        .ok_or_else(|| anyhow!("line {}: empty sext operand", l.id))?
                } else {
                    FALSE
                };
                v.resize(w, fill);
                v
            }
            Op::Slice => {
                let (hi, lo) = (num(0)?, num(1)?);
                let x = req(a.as_ref(), l.id, 1)?;
                if lo > hi || hi >= x.len() {
                    bail!(
                        "slice [{hi}:{lo}] out of range for a {}-bit operand",
                        x.len()
                    );
                }
                if hi - lo + 1 != w {
                    bail!("line {}: slice [{hi}:{lo}] width != sort width {w}", l.id);
                }
                x[lo..=hi].to_vec()
            }
            Op::Not => g.not_w(un()?),
            Op::Inc => g.add(un()?, &g.konst((0..w).map(|i| i == 0))),
            Op::Dec => g.sub_c(un()?, &g.konst((0..w).map(|i| i == 0))).0,
            Op::Neg => g.neg(un()?),
            Op::Redand => bit(g.and_all(red()?)),
            Op::Redor => bit(g.or_all(red()?)),
            Op::Redxor => bit(red()?.iter().fold(FALSE, |acc, &x| g.xor(acc, x))),
            Op::Iff | Op::Xnor => zip_op(g, |g, x, y| neg(g.xor(x, y)))?,
            Op::Implies => zip_op(g, |g, x, y| g.or(neg(x), y))?,
            Op::Eq => cmp(g, Aig::eq_w)?,
            Op::Neq => cmp(g, |g, x, y| neg(g.eq_w(x, y)))?,
            Op::Ult => cmp(g, Aig::ult)?,
            Op::Ulte => cmp(g, |g, x, y| neg(g.ult(y, x)))?,
            Op::Ugt => cmp(g, |g, x, y| g.ult(y, x))?,
            Op::Ugte => cmp(g, |g, x, y| neg(g.ult(x, y)))?,
            Op::Slt => cmp(g, Aig::slt)?,
            Op::Slte => cmp(g, |g, x, y| neg(g.slt(y, x)))?,
            Op::Sgt => cmp(g, |g, x, y| g.slt(y, x))?,
            Op::Sgte => cmp(g, |g, x, y| neg(g.slt(x, y)))?,
            Op::And => zip_op(g, Aig::and)?,
            Op::Nand => zip_op(g, |g, x, y| neg(g.and(x, y)))?,
            Op::Or => zip_op(g, Aig::or)?,
            Op::Nor => zip_op(g, |g, x, y| neg(g.or(x, y)))?,
            Op::Xor => zip_op(g, Aig::xor)?,
            Op::Add => bin(g, Aig::add)?,
            Op::Sub => bin(g, |g, x, y| g.sub_c(x, y).0)?,
            Op::Mul => bin(g, Aig::mul)?,
            Op::Udiv => bin(g, |g, x, y| g.udivrem(x, y).0)?,
            Op::Urem => bin(g, |g, x, y| g.udivrem(x, y).1)?,
            Op::Sdiv => bin(g, Aig::sdiv)?,
            Op::Srem => bin(g, Aig::srem)?,
            Op::Smod => bin(g, Aig::smod)?,
            Op::Sll => bin(g, |g, x, y| g.shift(x, y, true, FALSE))?,
            Op::Srl => bin(g, |g, x, y| g.shift(x, y, false, FALSE))?,
            Op::Sra => bin(g, |g, x, y| g.shift(x, y, false, *x.last().unwrap()))?,
            Op::Rol => bin(g, |g, x, y| g.rotate(x, y, true))?,
            Op::Ror => bin(g, |g, x, y| g.rotate(x, y, false))?,
            Op::Concat => {
                let (x, y) = (req(a.as_ref(), l.id, 1)?, req(b.as_ref(), l.id, 2)?);
                if x.len() + y.len() != w {
                    bail!("line {}: concat width mismatch", l.id);
                }
                let mut v = y.clone();
                v.extend_from_slice(x);
                v
            }
            Op::Ite => {
                let (cond, t, e) = (
                    req(a.as_ref(), l.id, 1)?,
                    req(b.as_ref(), l.id, 2)?,
                    req(c.as_ref(), l.id, 3)?,
                );
                if cond.len() != 1 || t.len() != w || e.len() != w {
                    bail!("line {}: ite width mismatch", l.id);
                }
                g.ite_w(cond[0], t, e)
            }
            Op::Uaddo => cmp(g, |g, x, y| g.add_c(x, y, FALSE).1)?,
            Op::Saddo => {
                let (x, y) = cmp_raw()?;
                let s = g.add(x, y);
                let (sa, sb, ss) = (*x.last().unwrap(), *y.last().unwrap(), *s.last().unwrap());
                let same = neg(g.xor(sa, sb));
                let flip = g.xor(ss, sa);
                bit(g.and(same, flip))
            }
            Op::Usubo => cmp(g, Aig::ult)?,
            Op::Ssubo => {
                let (x, y) = cmp_raw()?;
                let s = g.sub_c(x, y).0;
                let (sa, sb, ss) = (*x.last().unwrap(), *y.last().unwrap(), *s.last().unwrap());
                let differ = g.xor(sa, sb);
                let flip = g.xor(ss, sa);
                bit(g.and(differ, flip))
            }
            Op::Umulo => {
                let (xa, yb) = cmp_raw()?;
                let n = xa.len();
                let (mut x, mut y) = (xa.clone(), yb.clone());
                x.resize(2 * n, FALSE);
                y.resize(2 * n, FALSE);
                let p = g.mul(&x, &y);
                bit(g.or_all(&p[n..]))
            }
            Op::Smulo => {
                let (xa, yb) = cmp_raw()?;
                let n = xa.len();
                let (sa, sb) = (*xa.last().unwrap(), *yb.last().unwrap());
                let (mut x, mut y) = (xa.clone(), yb.clone());
                x.resize(2 * n, sa);
                y.resize(2 * n, sb);
                let p = g.mul(&x, &y);
                let top = p[n - 1];
                let diffs: Vec<_> = p[n..].iter().map(|&q| g.xor(q, top)).collect();
                bit(g.or_all(&diffs))
            }
            Op::Udivo => {
                let _ = cmp_raw()?;
                bit(FALSE)
            }
            Op::Sdivo => {
                let (xa, yb) = cmp_raw()?;
                let n = xa.len();
                let min = g.konst((0..n).map(|i| i == n - 1));
                let ones = g.konst((0..n).map(|_| true));
                let x = g.eq_w(xa, &min);
                let y = g.eq_w(yb, &ones);
                bit(g.and(x, y))
            }
            Op::Read | Op::Write => bail!("arrays are not supported by this engine yet"),
            op => bail!("unexpected operator {} in expression", op.name()),
        })
    }
}

/// Bits (LSB first) of a decimal literal, two's complement for negatives.
fn decimal_bits(s: &str, w: usize) -> Result<Vec<bool>> {
    let (neg, digits) = match s.strip_prefix('-') {
        Some(d) => (true, d),
        None => (false, s),
    };
    let mut mag = vec![false; w];
    for ch in digits.chars() {
        // mag = mag * 10 + d (mod 2^w), bit by bit with a carry
        let mut carry = ch
            .to_digit(10)
            .ok_or_else(|| anyhow!("bad decimal constant {s}"))? as u64;
        for b in mag.iter_mut() {
            let v = *b as u64 * 10 + carry;
            *b = v & 1 == 1;
            carry = v >> 1;
        }
    }
    if neg {
        let mut carry = true;
        for b in mag.iter_mut() {
            let v = !*b;
            *b = v ^ carry;
            carry = v && carry;
        }
    }
    Ok(mag)
}

fn hex_bits(s: &str, w: usize) -> Result<Vec<bool>> {
    let mut bits = Vec::with_capacity(s.len() * 4);
    for ch in s.chars().rev() {
        let d = ch
            .to_digit(16)
            .ok_or_else(|| anyhow!("bad hex constant {s}"))?;
        for i in 0..4 {
            bits.push((d >> i) & 1 == 1);
        }
    }
    bits.resize(w, false);
    Ok(bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn val(bits: &[bool]) -> u64 {
        bits.iter().enumerate().map(|(i, &b)| (b as u64) << i).sum()
    }

    #[test]
    fn constants() {
        assert_eq!(val(&decimal_bits("1234", 16).unwrap()), 1234);
        assert_eq!(val(&decimal_bits("-1", 8).unwrap()), 255);
        assert_eq!(val(&decimal_bits("300", 8).unwrap()), 300 % 256);
        assert_eq!(val(&hex_bits("ff", 12).unwrap()), 255);
    }

    #[test]
    fn rejects_bad_slices_and_huge_references() {
        // slice [2:5] (lo > hi) and [9:0] (past the width) are errors,
        // not panics.
        for line in ["4 slice 3 2 2 5", "4 slice 3 2 9 0"] {
            let text = format!("1 sort bitvec 8\n2 input 1\n3 sort bitvec 4\n{line}\n");
            let m = informal_ir::parse(&text);
            if let Ok(m) = m {
                assert!(from_btor2(&m).is_err(), "{line}");
            }
        }
        // A reference past u32 must not wrap onto node 1.
        let big = format!("1 sort bitvec 1\n2 input 1\n3 not 1 {}\n", (1u64 << 32) + 2);
        assert!(informal_ir::parse(&big).is_err());
    }

    #[test]
    fn skips_dead_arrays_but_rejects_live_arrays() {
        let dead_arr = "\
1 sort bitvec 1
2 sort bitvec 8
3 sort array 2 2
4 input 2 din
5 state 2 q
6 next 2 5 4
7 state 3 ram
8 write 3 7 4 4
9 next 3 7 8
10 read 2 7 4
11 output 10 mem_rdata
12 eq 1 5 4
13 bad 12 p_bv
";
        let m_dead = informal_ir::parse(dead_arr).unwrap();
        let aig = from_btor2(&m_dead).expect("dead array outside bad cone must bit-blast");
        assert_eq!(aig.bads.len(), 1);
        assert!(
            aig.outputs.is_empty(),
            "array-tainted output must be omitted"
        );

        let live_arr = "\
1 sort bitvec 1
2 sort bitvec 8
3 sort array 2 2
4 input 2 din
5 state 3 ram
6 read 2 5 4
7 eq 1 6 4
8 bad 7 p_arr
";
        let m_live = informal_ir::parse(live_arr).unwrap();
        assert!(from_btor2(&m_live).is_err());
    }

    #[test]
    fn rejects_invalid_init_next_targets_and_shrinking_extensions() {
        // Negative target on init.
        let neg_init = "1 sort bitvec 1\n2 state 1 s\n3 zero 1\n4 init 1 -2 3\n";
        assert!(from_btor2(&informal_ir::parse(neg_init).unwrap()).is_err());

        // Non-state target on next.
        let non_state_next = "1 sort bitvec 1\n2 input 1 i\n3 zero 1\n4 next 1 2 3\n";
        assert!(from_btor2(&informal_ir::parse(non_state_next).unwrap()).is_err());

        // Uext whose result sort is narrower than the operand.
        let bad_uext = "1 sort bitvec 8\n2 sort bitvec 4\n3 input 1 x\n4 uext 2 3 0\n";
        assert!(from_btor2(&informal_ir::parse(bad_uext).unwrap()).is_err());
    }
}
