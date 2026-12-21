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
            Op::Init => {
                let sid = state_target(m, l)?;
                let s = f
                    .get(&sid)
                    .ok_or_else(|| anyhow!("line {}: unknown state {sid}", l.id))?
                    .clone();
                let v = bb.get(&f, &g, l.args[1])?;
                for (b, x) in s.iter().zip(v) {
                    let init = match x {
                        FALSE => Init::Zero,
                        TRUE => Init::One,
                        e => Init::Expr(e),
                    };
                    g.set_init(*b, init);
                }
                continue;
            }
            Op::Next => {
                let sid = state_target(m, l)?;
                let s = f
                    .get(&sid)
                    .ok_or_else(|| anyhow!("line {}: unknown state {sid}", l.id))?
                    .clone();
                let v = bb.get(&f, &g, l.args[1])?;
                for (b, x) in s.iter().zip(v) {
                    g.set_next(*b, x);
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
    // latch fed by a fresh input.
    let missing: Vec<Lit> = {
        let mut has: HashSet<u32> = HashSet::new();
        for l in m.with_op(Op::Next) {
            if !array_tainted.contains(&l.id) {
                has.insert(state_target(m, l)?);
            }
        }
        m.with_op(Op::State)
            .filter(|l| !array_tainted.contains(&l.id) && !has.contains(&l.id))
            .flat_map(|l| f[&l.id].clone())
            .collect()
    };
    for b in missing {
        let i = g.input();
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
        let arg = |i: usize| -> Result<Word> { self.get(f, g, l.args[i]) };
        let num = |i: usize| -> Result<usize> {
            l.nums
                .get(i)
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| anyhow!("line {}: bad number", l.id))
        };
        let a = if !l.args.is_empty() {
            Some(arg(0)?)
        } else {
            None
        };
        let b = if l.args.len() > 1 {
            Some(arg(1)?)
        } else {
            None
        };
        let c = if l.args.len() > 2 {
            Some(arg(2)?)
        } else {
            None
        };
        let (a_, b_) = (a.as_ref(), b.as_ref());
        let a1 = || a_.unwrap();
        let b1 = || b_.unwrap();
        let bit = |x: Lit1| vec![x];
        type Lit1 = Lit;
        Ok(match l.op {
            Op::Zero => g.konst((0..w).map(|_| false)),
            Op::One => g.konst((0..w).map(|i| i == 0)),
            Op::Ones => g.konst((0..w).map(|_| true)),
            Op::Const => {
                let s = &l.nums[0];
                g.konst(
                    (0..w).map(|i| s.as_bytes().get(s.len().wrapping_sub(1 + i)) == Some(&b'1')),
                )
            }
            Op::Constd => g.konst(decimal_bits(&l.nums[0], w)?),
            Op::Consth => g.konst(hex_bits(&l.nums[0], w)?),
            Op::Sext | Op::Uext => {
                let mut v = a1().clone();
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
                let x = a1();
                if lo > hi || hi >= x.len() {
                    bail!(
                        "slice [{hi}:{lo}] out of range for a {}-bit operand",
                        x.len()
                    );
                }
                x[lo..=hi].to_vec()
            }
            Op::Not => g.not_w(a1()),
            Op::Inc => {
                let one = g.konst((0..w).map(|i| i == 0));
                g.add(a1(), &one)
            }
            Op::Dec => {
                let one = g.konst((0..w).map(|i| i == 0));
                g.sub_c(a1(), &one).0
            }
            Op::Neg => g.neg(a1()),
            Op::Redand => bit(g.and_all(a1())),
            Op::Redor => bit(g.or_all(a1())),
            Op::Redxor => bit(a1().iter().fold(FALSE, |acc, &x| g.xor(acc, x))),
            Op::Iff | Op::Xnor => g.zip(a1(), b1(), |g, x, y| neg(g.xor(x, y))),
            Op::Implies => g.zip(a1(), b1(), |g, x, y| g.or(neg(x), y)),
            Op::Eq => bit(g.eq_w(a1(), b1())),
            Op::Neq => bit(neg(g.eq_w(a1(), b1()))),
            Op::Ult => bit(g.ult(a1(), b1())),
            Op::Ulte => bit(neg(g.ult(b1(), a1()))),
            Op::Ugt => bit(g.ult(b1(), a1())),
            Op::Ugte => bit(neg(g.ult(a1(), b1()))),
            Op::Slt => bit(g.slt(a1(), b1())),
            Op::Slte => bit(neg(g.slt(b1(), a1()))),
            Op::Sgt => bit(g.slt(b1(), a1())),
            Op::Sgte => bit(neg(g.slt(a1(), b1()))),
            Op::And => g.zip(a1(), b1(), Aig::and),
            Op::Nand => g.zip(a1(), b1(), |g, x, y| neg(g.and(x, y))),
            Op::Or => g.zip(a1(), b1(), Aig::or),
            Op::Nor => g.zip(a1(), b1(), |g, x, y| neg(g.or(x, y))),
            Op::Xor => g.zip(a1(), b1(), Aig::xor),
            Op::Add => g.add(a1(), b1()),
            Op::Sub => g.sub_c(a1(), b1()).0,
            Op::Mul => g.mul(a1(), b1()),
            Op::Udiv => g.udivrem(a1(), b1()).0,
            Op::Urem => g.udivrem(a1(), b1()).1,
            Op::Sdiv => g.sdiv(a1(), b1()),
            Op::Srem => g.srem(a1(), b1()),
            Op::Smod => g.smod(a1(), b1()),
            Op::Sll => g.shift(a1(), b1(), true, FALSE),
            Op::Srl => g.shift(a1(), b1(), false, FALSE),
            Op::Sra => {
                let s = *a1().last().unwrap();
                g.shift(a1(), b1(), false, s)
            }
            Op::Rol => g.rotate(a1(), b1(), true),
            Op::Ror => g.rotate(a1(), b1(), false),
            Op::Concat => {
                // `concat a b`: a is the high part.
                let mut v = b1().clone();
                v.extend_from_slice(a1());
                v
            }
            Op::Ite => {
                let c = c.as_ref().unwrap();
                g.ite_w(a1()[0], b1(), c)
            }
            Op::Uaddo => bit(g.add_c(a1(), b1(), FALSE).1),
            Op::Saddo => {
                let s = g.add(a1(), b1());
                let (sa, sb, ss) = (
                    *a1().last().unwrap(),
                    *b1().last().unwrap(),
                    *s.last().unwrap(),
                );
                let same = neg(g.xor(sa, sb));
                let flip = g.xor(ss, sa);
                bit(g.and(same, flip))
            }
            Op::Usubo => bit(g.ult(a1(), b1())),
            Op::Ssubo => {
                let s = g.sub_c(a1(), b1()).0;
                let (sa, sb, ss) = (
                    *a1().last().unwrap(),
                    *b1().last().unwrap(),
                    *s.last().unwrap(),
                );
                let differ = g.xor(sa, sb);
                let flip = g.xor(ss, sa);
                bit(g.and(differ, flip))
            }
            Op::Umulo => {
                let n = a1().len();
                let mut x = a1().clone();
                let mut y = b1().clone();
                x.resize(2 * n, FALSE);
                y.resize(2 * n, FALSE);
                let p = g.mul(&x, &y);
                bit(g.or_all(&p[n..]))
            }
            Op::Smulo => {
                let n = a1().len();
                let (sa, sb) = (*a1().last().unwrap(), *b1().last().unwrap());
                let mut x = a1().clone();
                let mut y = b1().clone();
                x.resize(2 * n, sa);
                y.resize(2 * n, sb);
                let p = g.mul(&x, &y);
                // Overflow unless bits n-1 .. 2n-1 all equal.
                let top = p[n - 1];
                let diffs: Vec<_> = p[n..].iter().map(|&q| g.xor(q, top)).collect();
                bit(g.or_all(&diffs))
            }
            Op::Udivo => bit(FALSE),
            Op::Sdivo => {
                let n = a1().len();
                let min = g.konst((0..n).map(|i| i == n - 1));
                let ones = g.konst((0..n).map(|_| true));
                let x = g.eq_w(a1(), &min);
                let y = g.eq_w(b1(), &ones);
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
