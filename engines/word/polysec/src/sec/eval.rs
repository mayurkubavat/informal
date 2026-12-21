//! Independent concrete bit-vector evaluator for Btor2 combinational cones.
//!
//! Used to replay-verify every `NotEquivalent` counterexample directly on the
//! original un-rewritten Btor2 circuit before reporting `Unsafe`.

use super::{node_width, parse_const_u128, PolyCex};
use crate::poly::mod_mask;
use anyhow::{anyhow, bail, Result};
use informal_ir::{Model, Op};
use std::collections::{BTreeMap, HashMap};

/// Independent concrete bit-vector evaluator for Btor2 combinational cones to
/// replay-verify every `NotEquivalent` counterexample before reporting it.
pub fn eval_btor2_combinational(
    model: &Model,
    cone: &[u32],
    inputs: &BTreeMap<u32, u128>,
) -> Result<HashMap<u32, u128>> {
    let mut vals: HashMap<u32, u128> = HashMap::new();
    let get = |arg: i64, vals: &HashMap<u32, u128>| -> Result<u128> {
        let id = arg.unsigned_abs() as u32;
        let w = node_width(model, id)?;
        if w == 0 || w > 128 {
            bail!("operand n{id} width {w} out of 1..=128");
        }
        let mask = mod_mask(w);
        let v = vals
            .get(&id)
            .copied()
            .ok_or_else(|| anyhow!("uncomputed node {id}"))?
            & mask;
        Ok(if arg < 0 { (!v) & mask } else { v })
    };

    for &id in cone {
        let line = model.line(id).ok_or_else(|| anyhow!("missing node {id}"))?;
        let w = node_width(model, id)?;
        if w == 0 || w > 128 {
            bail!("node n{id} width {w} out of 1..=128");
        }
        let mask = mod_mask(w);
        let arg = |idx: usize| -> Result<i64> {
            line.args
                .get(idx)
                .copied()
                .ok_or_else(|| anyhow!("node n{id} ({}) missing arg {idx}", line.op.name()))
        };
        let v = match line.op {
            Op::Input => inputs.get(&id).copied().unwrap_or(0) & mask,
            Op::Zero | Op::One | Op::Ones | Op::Const | Op::Constd | Op::Consth => {
                parse_const_u128(line, w)?
            }
            Op::Not => (!get(arg(0)?, &vals)?) & mask,
            Op::Neg => 0u128.wrapping_sub(get(arg(0)?, &vals)?) & mask,
            Op::Inc => get(arg(0)?, &vals)?.wrapping_add(1) & mask,
            Op::Dec => get(arg(0)?, &vals)?.wrapping_sub(1) & mask,
            Op::Add => get(arg(0)?, &vals)?.wrapping_add(get(arg(1)?, &vals)?) & mask,
            Op::Sub => get(arg(0)?, &vals)?.wrapping_sub(get(arg(1)?, &vals)?) & mask,
            Op::Mul => get(arg(0)?, &vals)?.wrapping_mul(get(arg(1)?, &vals)?) & mask,
            Op::And => (get(arg(0)?, &vals)? & get(arg(1)?, &vals)?) & mask,
            Op::Or => (get(arg(0)?, &vals)? | get(arg(1)?, &vals)?) & mask,
            Op::Xor => (get(arg(0)?, &vals)? ^ get(arg(1)?, &vals)?) & mask,
            Op::Xnor => (!(get(arg(0)?, &vals)? ^ get(arg(1)?, &vals)?)) & mask,
            Op::Sll => {
                let a = get(arg(0)?, &vals)?;
                let sh = get(arg(1)?, &vals)?;
                if sh >= u128::from(w) {
                    0
                } else {
                    a.wrapping_shl(sh as u32) & mask
                }
            }
            Op::Ite => {
                if get(arg(0)?, &vals)? & 1 == 1 {
                    get(arg(1)?, &vals)? & mask
                } else {
                    get(arg(2)?, &vals)? & mask
                }
            }
            Op::Concat => {
                let hi = get(arg(0)?, &vals)?;
                let lo_arg = arg(1)?;
                let lo = get(lo_arg, &vals)?;
                let lo_w = node_width(model, lo_arg.unsigned_abs() as u32)?;
                if lo_w >= w || lo_w >= 128 {
                    lo & mask
                } else {
                    ((hi << lo_w) | lo) & mask
                }
            }
            Op::Uext => get(arg(0)?, &vals)? & mask,
            Op::Sext => {
                let a_arg = arg(0)?;
                let a = get(a_arg, &vals)?;
                let aw = node_width(model, a_arg.unsigned_abs() as u32)?;
                if aw == 0 || aw > 128 {
                    bail!("sext source width {aw} out of 1..=128 at n{id}");
                }
                let sign = (a >> (aw - 1)) & 1;
                if sign == 1 {
                    let ext_mask = mask ^ mod_mask(aw);
                    (a | ext_mask) & mask
                } else {
                    a & mask
                }
            }
            Op::Slice => {
                let a_arg = arg(0)?;
                let a = get(a_arg, &vals)?;
                let aw = node_width(model, a_arg.unsigned_abs() as u32)?;
                if line.nums.len() < 2 {
                    bail!("slice line n{id} missing bounds");
                }
                let hi: u32 = line.nums[0].parse()?;
                let lo: u32 = line.nums[1].parse()?;
                if lo > hi || hi >= aw || lo >= 128 {
                    bail!("slice line n{id} bounds [{hi}:{lo}] out of range for width {aw}");
                }
                (a >> lo) & mask
            }
            other => bail!("cannot concrete-eval op `{}` at n{id}", other.name()),
        };
        vals.insert(id, v);
    }
    Ok(vals)
}

/// Evaluate `spec_arg` and `impl_arg` concretely on `model` under `inputs` and
/// return a replay-verified [`PolyCex`].
pub(super) fn build_verified_btor2_cex(
    model: &Model,
    cone: &[u32],
    spec_arg: i64,
    impl_arg: i64,
    inputs: BTreeMap<u32, u128>,
) -> Result<PolyCex> {
    let vals = eval_btor2_combinational(model, cone, &inputs)?;
    let eval_signed = |arg: i64| -> Result<u128> {
        let id = arg.unsigned_abs() as u32;
        let w = node_width(model, id)?;
        let mask = mod_mask(w);
        let v = vals
            .get(&id)
            .copied()
            .ok_or_else(|| anyhow!("missing eval value for n{id}"))?
            & mask;
        Ok(if arg < 0 { (!v) & mask } else { v })
    };
    let spec_value = eval_signed(spec_arg)?;
    let impl_value = eval_signed(impl_arg)?;
    let mut named_inputs = BTreeMap::new();
    for (&id, &v) in &inputs {
        let name = model
            .line(id)
            .and_then(|l| l.symbol.clone())
            .unwrap_or_else(|| format!("in_{id}"));
        named_inputs.insert(name, v);
    }
    Ok(PolyCex {
        inputs,
        named_inputs,
        spec_value,
        impl_value,
        verified: spec_value != impl_value,
    })
}
