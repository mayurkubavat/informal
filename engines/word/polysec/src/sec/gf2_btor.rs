//! Exact `GF(2)` affine-linear equivalence checker over Btor2 combinational cones.
//!
//! # Dense Variable Allocation Invariant
//! Each `(input_node_id, bit_index)` pair is assigned a unique sequential `u32`
//! variable ID via `bit_to_var: HashMap<(u32, u32), u32>` rather than bit-packing
//! `(id << 8) | b`, preventing variable collisions on large node IDs or wide words.

use super::eval::build_verified_btor2_cex;
use super::{
    fallback, node_width, parse_const_u128, AlgebraicDomain, PolyCertificate, PolySecResult,
    PolySecVerdict, RewriteStep,
};
use crate::gf2::{check_gf2_equiv, Gf2Expr};
use anyhow::{anyhow, bail, Result};
use informal_ir::{Model, Op};
use std::collections::{BTreeMap, HashMap};

/// Return `true` iff every node in `cone` belongs to the pure `GF(2)` affine-linear fragment.
pub(super) fn is_pure_gf2_cone(model: &Model, cone: &[u32]) -> bool {
    cone.iter().all(|&id| {
        model.line(id).is_some_and(|l| {
            matches!(
                l.op,
                Op::Input
                    | Op::Zero
                    | Op::One
                    | Op::Ones
                    | Op::Const
                    | Op::Constd
                    | Op::Consth
                    | Op::Not
                    | Op::Xor
                    | Op::Xnor
                    | Op::Slice
                    | Op::Concat
                    | Op::Uext
                    | Op::Sext
            )
        })
    })
}

/// Evaluate `cone` symbolically over `GF(2)` and compare `spec_arg` against `impl_arg`.
pub(super) fn run_btor2_gf2(
    model: &Model,
    cone: &[u32],
    spec_arg: i64,
    impl_arg: i64,
    width: u32,
    stop: &dyn Fn() -> bool,
) -> Result<PolySecResult> {
    let mut bits_map: HashMap<u32, Vec<Gf2Expr>> = HashMap::new();
    let mut bit_to_var: HashMap<(u32, u32), u32> = HashMap::new();
    let mut bit_var_origin: HashMap<u32, (u32, u32)> = HashMap::new();
    let mut next_vid: u32 = 0;
    let mut steps = Vec::new();
    let domain = AlgebraicDomain::Gf2 { width };

    let get_arg = |arg: i64, map: &HashMap<u32, Vec<Gf2Expr>>| -> Result<Vec<Gf2Expr>> {
        let id = arg.unsigned_abs() as u32;
        let base = map
            .get(&id)
            .ok_or_else(|| anyhow!("missing gf2 node {id}"))?;
        if arg < 0 {
            Ok(base.iter().map(Gf2Expr::not).collect())
        } else {
            Ok(base.clone())
        }
    };

    for &id in cone {
        if stop() {
            return Ok(fallback("cancelled", Some(domain), steps.len(), 0));
        }
        let line = model.line(id).ok_or_else(|| anyhow!("missing node {id}"))?;
        let w = node_width(model, id)?;
        let vec_bits = match line.op {
            Op::Input => (0..w)
                .map(|b| {
                    let vid = *bit_to_var.entry((id, b)).or_insert_with(|| {
                        let v = next_vid;
                        next_vid += 1;
                        bit_var_origin.insert(v, (id, b));
                        v
                    });
                    Gf2Expr::var(vid)
                })
                .collect(),
            Op::Zero | Op::One | Op::Ones | Op::Const | Op::Constd | Op::Consth => {
                let c = parse_const_u128(line, w)?;
                (0..w)
                    .map(|b| {
                        if (c >> b) & 1 == 1 {
                            Gf2Expr::one()
                        } else {
                            Gf2Expr::zero()
                        }
                    })
                    .collect()
            }
            Op::Not => {
                if line.args.is_empty() {
                    bail!("not line {id} missing operand");
                }
                get_arg(line.args[0], &bits_map)?
                    .iter()
                    .map(Gf2Expr::not)
                    .collect()
            }
            Op::Xor => {
                if line.args.len() < 2 {
                    bail!("xor line {id} missing operands");
                }
                let a = get_arg(line.args[0], &bits_map)?;
                let b = get_arg(line.args[1], &bits_map)?;
                a.iter().zip(b.iter()).map(|(x, y)| x.xor(y)).collect()
            }
            Op::Xnor => {
                if line.args.len() < 2 {
                    bail!("xnor line {id} missing operands");
                }
                let a = get_arg(line.args[0], &bits_map)?;
                let b = get_arg(line.args[1], &bits_map)?;
                a.iter().zip(b.iter()).map(|(x, y)| x.xnor(y)).collect()
            }
            Op::Slice => {
                if line.args.is_empty() || line.nums.len() < 2 {
                    bail!("slice line {id} missing operand or bounds");
                }
                let a = get_arg(line.args[0], &bits_map)?;
                let hi: usize = line.nums[0].parse()?;
                let lo: usize = line.nums[1].parse()?;
                if lo > hi || hi >= a.len() {
                    bail!(
                        "slice line {id} bounds [{hi}:{lo}] out of range for width {}",
                        a.len()
                    );
                }
                a[lo..=hi].to_vec()
            }
            Op::Concat => {
                if line.args.len() < 2 {
                    bail!("concat line {id} missing operands");
                }
                let hi = get_arg(line.args[0], &bits_map)?;
                let lo = get_arg(line.args[1], &bits_map)?;
                let mut res = lo;
                res.extend(hi);
                res
            }
            Op::Uext => {
                if line.args.is_empty() || line.nums.is_empty() {
                    bail!("uext line {id} missing operand or extension width");
                }
                let mut a = get_arg(line.args[0], &bits_map)?;
                let ext: usize = line.nums[0].parse()?;
                a.extend((0..ext).map(|_| Gf2Expr::zero()));
                a
            }
            Op::Sext => {
                if line.args.is_empty() || line.nums.is_empty() {
                    bail!("sext line {id} missing operand or extension width");
                }
                let mut a = get_arg(line.args[0], &bits_map)?;
                let ext: usize = line.nums[0].parse()?;
                let sign = a.last().cloned().unwrap_or_else(Gf2Expr::zero);
                a.extend((0..ext).map(|_| sign.clone()));
                a
            }
            other => {
                return Ok(fallback(
                    format!("non-GF(2) op `{}` at n{id}", other.name()),
                    None,
                    steps.len(),
                    0,
                ));
            }
        };
        steps.push(RewriteStep {
            node_id: id,
            op: line.op.name().to_string(),
            remainder_terms: vec_bits.iter().map(|b| b.vars.len()).sum(),
        });
        bits_map.insert(id, vec_bits);
    }

    let spec_bits = get_arg(spec_arg, &bits_map)?;
    let impl_bits = get_arg(impl_arg, &bits_map)?;
    let peak_terms = steps.iter().map(|s| s.remainder_terms).max().unwrap_or(0);
    match check_gf2_equiv(&spec_bits, &impl_bits) {
        Ok(()) => {
            let cert = PolyCertificate {
                domain: domain.clone(),
                steps: steps.clone(),
                final_remainder_zero: true,
                verified: true,
            };
            Ok(PolySecResult {
                verdict: PolySecVerdict::Equivalent,
                domain: Some(domain),
                rewrite_steps: steps.len(),
                peak_terms,
                certificate: Some(cert),
            })
        }
        Err((_bit_idx, bit_env)) => {
            let mut inputs: BTreeMap<u32, u128> = BTreeMap::new();
            for &id in cone {
                if model.line(id).is_some_and(|l| l.op == Op::Input) {
                    inputs.insert(id, 0);
                }
            }
            for (vid, val) in bit_env {
                if val {
                    if let Some(&(in_id, bit)) = bit_var_origin.get(&vid) {
                        if bit < 128 {
                            *inputs.entry(in_id).or_insert(0) |= 1u128 << bit;
                        }
                    }
                }
            }
            let cex = build_verified_btor2_cex(model, cone, spec_arg, impl_arg, inputs)?;
            Ok(PolySecResult {
                verdict: PolySecVerdict::NotEquivalent(cex),
                domain: Some(domain),
                rewrite_steps: steps.len(),
                peak_terms,
                certificate: None,
            })
        }
    }
}
