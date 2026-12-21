//! Reverse-topological Gröbner-basis rewriting over `Z_{2^w}` (`1 <= w <= 128`).
//!
//! # Algorithm & Soundness Invariant
//! Starting from the miter polynomial `R_0 = spec - impl (mod 2^w)`, each gate
//! node `v` in reverse topological order defines a vanishing ideal generator
//! `v - P_v(inputs(v)) = 0 (mod 2^w)` whose leading term under reverse-topological
//! lexicographic ordering is `v`. Substituting `v -> P_v` reduces `R` modulo the
//! gate ideal; if the final remainder `R_k` over primary inputs is identically `0`,
//! then `spec === impl (mod 2^w)` for all input vectors.
//!
//! [`verify_btor2_certificate`] independently replays the recorded [`RewriteStep`]
//! sequence from `R_0` and verifies that the final polynomial remainder is `0`.

use super::eval::build_verified_btor2_cex;
use super::{
    fallback, node_width, parse_const_u128, AlgebraicDomain, PolyCertificate, PolySecConfig,
    PolySecResult, PolySecVerdict, RewriteStep,
};
use crate::poly::{mod_mask, Poly};
use anyhow::{anyhow, Result};
use informal_ir::{Line, Model, Op};
use std::collections::{BTreeMap, HashSet};

/// Build the `Z_{2^ring_w}` polynomial representing signed Btor2 argument `arg`.
fn signed_arg_poly(model: &Model, arg: i64, ring_w: u32) -> std::result::Result<Poly, String> {
    let id = arg.unsigned_abs() as u32;
    let aw = node_width(model, id).map_err(|e| e.to_string())?;
    if aw == 0 || aw > 128 {
        return Err(format!("operand n{id} width {aw} outside 1..=128"));
    }
    if arg < 0 {
        // Bitwise negation on width `aw` is `(2^aw - 1) - x`.
        let ones = Poly::constant(ring_w, mod_mask(aw));
        Ok(ones.sub(&Poly::var(ring_w, id)))
    } else {
        Ok(Poly::var(ring_w, id))
    }
}

/// Run reverse-topological `Z_{2^w}` Gröbner-basis reduction on `spec_arg - impl_arg`.
pub(super) fn run_btor2_zmod2w(
    model: &Model,
    cone: &[u32],
    spec_arg: i64,
    impl_arg: i64,
    width: u32,
    cfg: &PolySecConfig,
    stop: &dyn Fn() -> bool,
) -> Result<PolySecResult> {
    // Pre-collect boolean (1-bit) node IDs for idempotence `x^2 = x`.
    let mut bool_vars: HashSet<u32> = HashSet::new();
    for &id in cone {
        if node_width(model, id).ok() == Some(1) {
            bool_vars.insert(id);
        }
    }

    let domain = AlgebraicDomain::ZMod2W { width };
    // Start from specification polynomial: `spec_arg - impl_arg (mod 2^w)`.
    let spec_poly = signed_arg_poly(model, spec_arg, width).map_err(|e| anyhow!("{e}"))?;
    let impl_poly = signed_arg_poly(model, impl_arg, width).map_err(|e| anyhow!("{e}"))?;
    let mut rem = spec_poly.sub(&impl_poly);
    let mut steps = Vec::new();
    let mut peak_terms = rem.num_terms();
    let mask = mod_mask(width);

    // Reverse-topological Gröbner-basis rewriting from outputs back to primary inputs.
    for &id in cone.iter().rev() {
        if stop() {
            return Ok(fallback("cancelled", Some(domain), steps.len(), peak_terms));
        }
        if !rem.contains_var(id) {
            continue;
        }
        let line = model.line(id).ok_or_else(|| anyhow!("missing node {id}"))?;
        if line.op == Op::Input {
            continue;
        }
        let replacement = match gate_poly(model, line, width, &bool_vars, cfg.max_terms) {
            Ok(p) => p,
            Err(reason) => {
                return Ok(fallback(reason, Some(domain), steps.len(), peak_terms));
            }
        };
        rem = match rem.substitute_var(id, &replacement, &bool_vars, cfg.max_terms) {
            Ok(p) => p,
            Err(e) => {
                return Ok(fallback(
                    e.to_string(),
                    Some(domain),
                    steps.len(),
                    peak_terms,
                ));
            }
        };
        peak_terms = peak_terms.max(rem.num_terms());
        steps.push(RewriteStep {
            node_id: id,
            op: line.op.name().to_string(),
            remainder_terms: rem.num_terms(),
        });
    }

    if rem.is_zero() {
        // Soundness check: replay the certificate steps from `spec - impl` and confirm remainder == 0.
        let verify_ctx = CertReplayCtx {
            model,
            spec_arg,
            impl_arg,
            width,
            bool_vars: &bool_vars,
            max_terms: cfg.max_terms,
            stop,
        };
        let verified = verify_btor2_certificate(&verify_ctx, &steps);
        if !verified {
            return Ok(fallback(
                "Z_{2^w} certificate replay failed or was cancelled",
                Some(domain),
                steps.len(),
                peak_terms,
            ));
        }
        let cert = PolyCertificate {
            domain: domain.clone(),
            steps: steps.clone(),
            final_remainder_zero: true,
            verified: true,
        };
        return Ok(PolySecResult {
            verdict: PolySecVerdict::Equivalent,
            domain: Some(domain),
            rewrite_steps: steps.len(),
            peak_terms,
            certificate: Some(cert),
        });
    }

    // Non-zero remainder: extract a concrete witness and replay on the original circuit!
    if let Some(witness) = rem.find_nonzero_witness(&bool_vars) {
        let mut inputs: BTreeMap<u32, u128> = BTreeMap::new();
        for &id in cone {
            if model.line(id).is_some_and(|l| l.op == Op::Input) {
                let w = node_width(model, id)?;
                let v = witness.get(&id).copied().unwrap_or(0) & mod_mask(w) & mask;
                inputs.insert(id, v);
            }
        }
        let cex = build_verified_btor2_cex(model, cone, spec_arg, impl_arg, inputs)?;
        if cex.verified {
            return Ok(PolySecResult {
                verdict: PolySecVerdict::NotEquivalent(cex),
                domain: Some(domain),
                rewrite_steps: steps.len(),
                peak_terms,
                certificate: None,
            });
        }
    }

    Ok(fallback(
        "non-zero polynomial remainder did not yield a verified CEX",
        Some(domain),
        steps.len(),
        peak_terms,
    ))
}

/// Construct the exact vanishing-ideal replacement polynomial for a Btor2 node
/// inside `Z_{2^ring_w}`.
fn gate_poly(
    model: &Model,
    line: &Line,
    ring_w: u32,
    bool_vars: &HashSet<u32>,
    max_terms: usize,
) -> std::result::Result<Poly, String> {
    let w = node_width(model, line.id).map_err(|e| e.to_string())?;
    if w == 0 || w > 128 {
        return Err(format!("node n{} width {w} outside 1..=128", line.id));
    }
    let arg_poly = |idx: usize| -> std::result::Result<Poly, String> {
        let arg = *line
            .args
            .get(idx)
            .ok_or_else(|| format!("line n{} missing arg {idx}", line.id))?;
        signed_arg_poly(model, arg, ring_w)
    };

    match line.op {
        Op::Zero | Op::One | Op::Ones | Op::Const | Op::Constd | Op::Consth => {
            let c = parse_const_u128(line, w).map_err(|e| e.to_string())?;
            Ok(Poly::constant(ring_w, c))
        }
        Op::Add if w == ring_w => Ok(arg_poly(0)?.add(&arg_poly(1)?)),
        Op::Sub if w == ring_w => Ok(arg_poly(0)?.sub(&arg_poly(1)?)),
        Op::Mul if w == ring_w => arg_poly(0)?
            .mul(&arg_poly(1)?, bool_vars, max_terms)
            .map_err(|e| e.to_string()),
        Op::Neg if w == ring_w => Ok(arg_poly(0)?.neg()),
        Op::Inc if w == ring_w => Ok(arg_poly(0)?.add(&Poly::constant(ring_w, 1))),
        Op::Dec if w == ring_w => Ok(arg_poly(0)?.sub(&Poly::constant(ring_w, 1))),
        Op::Sll if w == ring_w => {
            // Constant left shift `a << k` == `2^k * a (mod 2^w)`, honoring negated shift arg.
            let shift_arg = *line
                .args
                .get(1)
                .ok_or_else(|| format!("sll line n{} missing shift arg", line.id))?;
            let shift_id = shift_arg.unsigned_abs() as u32;
            let shift_line = model
                .line(shift_id)
                .ok_or_else(|| format!("missing shift line {shift_id}"))?;
            let shift_w = node_width(model, shift_id).map_err(|e| e.to_string())?;
            let raw_k = parse_const_u128(shift_line, shift_w)
                .map_err(|_| format!("non-constant shift at n{}", line.id))?;
            let k = if shift_arg < 0 {
                (!raw_k) & mod_mask(shift_w)
            } else {
                raw_k
            };
            if k >= u128::from(ring_w) {
                Ok(Poly::zero(ring_w))
            } else {
                Ok(arg_poly(0)?.scale(1u128 << k))
            }
        }
        Op::Not => {
            let a = arg_poly(0)?;
            Ok(Poly::constant(ring_w, mod_mask(w)).sub(&a))
        }
        Op::And if w == 1 => arg_poly(0)?
            .mul(&arg_poly(1)?, bool_vars, max_terms)
            .map_err(|e| e.to_string()),
        Op::Or if w == 1 => {
            let a = arg_poly(0)?;
            let b = arg_poly(1)?;
            let ab = a.mul(&b, bool_vars, max_terms).map_err(|e| e.to_string())?;
            Ok(a.add(&b).sub(&ab))
        }
        Op::Xor if w == 1 => {
            let a = arg_poly(0)?;
            let b = arg_poly(1)?;
            let two_ab = a
                .mul(&b, bool_vars, max_terms)
                .map_err(|e| e.to_string())?
                .scale(2);
            Ok(a.add(&b).sub(&two_ab))
        }
        Op::Xnor if w == 1 => {
            let a = arg_poly(0)?;
            let b = arg_poly(1)?;
            let two_ab = a
                .mul(&b, bool_vars, max_terms)
                .map_err(|e| e.to_string())?
                .scale(2);
            Ok(Poly::constant(ring_w, 1).sub(&a).sub(&b).add(&two_ab))
        }
        Op::Ite => {
            let c = arg_poly(0)?;
            let t = arg_poly(1)?;
            let e = arg_poly(2)?;
            let ct = c
                .mul(&t, bool_vars, max_terms)
                .map_err(|err| err.to_string())?;
            let one_minus_c = Poly::constant(ring_w, 1).sub(&c);
            let oe = one_minus_c
                .mul(&e, bool_vars, max_terms)
                .map_err(|err| err.to_string())?;
            Ok(ct.add(&oe))
        }
        Op::Concat => {
            let hi = arg_poly(0)?;
            let lo_arg = *line
                .args
                .get(1)
                .ok_or_else(|| format!("concat line n{} missing lo arg", line.id))?;
            let lo_id = lo_arg.unsigned_abs() as u32;
            let lo_w = node_width(model, lo_id).map_err(|e| e.to_string())?;
            let lo = arg_poly(1)?;
            if lo_w >= ring_w || lo_w >= 128 {
                Ok(lo)
            } else {
                Ok(hi.scale(1u128 << lo_w).add(&lo))
            }
        }
        Op::Uext => arg_poly(0),
        Op::Slice if line.nums.len() == 2 => {
            let hi: u32 = line.nums[0].parse().map_err(|_| "bad slice hi")?;
            let lo: u32 = line.nums[1].parse().map_err(|_| "bad slice lo")?;
            let src_arg = *line
                .args
                .first()
                .ok_or_else(|| format!("slice line n{} missing operand", line.id))?;
            let src_w =
                node_width(model, src_arg.unsigned_abs() as u32).map_err(|e| e.to_string())?;
            if lo <= hi && hi < src_w && lo == 0 && hi.checked_add(1) == Some(ring_w) {
                arg_poly(0)
            } else {
                Err(format!("unsupported slice [{hi}:{lo}] in Z_{{2^{ring_w}}}"))
            }
        }
        other => Err(format!(
            "unsupported op `{}` (width {w}) in Z_{{2^{ring_w}}} at n{}",
            other.name(),
            line.id
        )),
    }
}

struct CertReplayCtx<'a> {
    model: &'a Model,
    spec_arg: i64,
    impl_arg: i64,
    width: u32,
    bool_vars: &'a HashSet<u32>,
    max_terms: usize,
    stop: &'a dyn Fn() -> bool,
}

/// Independently replay `steps` starting from `spec_arg - impl_arg (mod 2^width)`
/// and return `true` iff every gate rewrite succeeds and the final remainder is `0`.
fn verify_btor2_certificate(ctx: &CertReplayCtx<'_>, steps: &[RewriteStep]) -> bool {
    let Ok(spec_p) = signed_arg_poly(ctx.model, ctx.spec_arg, ctx.width) else {
        return false;
    };
    let Ok(impl_p) = signed_arg_poly(ctx.model, ctx.impl_arg, ctx.width) else {
        return false;
    };
    let mut rem = spec_p.sub(&impl_p);
    for s in steps {
        if (ctx.stop)() {
            return false;
        }
        let Some(line) = ctx.model.line(s.node_id) else {
            return false;
        };
        let Ok(repl) = gate_poly(ctx.model, line, ctx.width, ctx.bool_vars, ctx.max_terms) else {
            return false;
        };
        let Ok(next_rem) = rem.substitute_var(s.node_id, &repl, ctx.bool_vars, ctx.max_terms)
        else {
            return false;
        };
        rem = next_rem;
    }
    rem.is_zero()
}
