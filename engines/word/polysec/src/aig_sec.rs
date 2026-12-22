//! Bit-level `Aig` combinational word-miter algebraic SEC over `Z_{2^w}`.

use crate::poly::Poly;
use crate::sec::{
    AlgebraicDomain, PolyCertificate, PolyCex, PolySecConfig, PolySecResult, PolySecVerdict,
    RewriteStep,
};
use anyhow::{anyhow, bail, Result};
use informal_aig::{is_neg, var, Aig, Lit, Node};
use std::collections::{BTreeMap, HashSet};

fn lit_poly(l: Lit, width: u32) -> Poly {
    let v = var(l);
    if v == 0 {
        return Poly::constant(width, u128::from(is_neg(l)));
    }
    let p = Poly::var(width, v);
    if is_neg(l) {
        Poly::constant(width, 1).sub(&p)
    } else {
        p
    }
}

fn build_aig_miter_poly(spec_bits: &[Lit], impl_bits: &[Lit], width: u32) -> Poly {
    let mut rem = Poly::zero(width);
    for (bit, (&sb, &ib)) in spec_bits.iter().zip(impl_bits.iter()).enumerate() {
        let weight = 1u128 << bit;
        let diff = lit_poly(sb, width).sub(&lit_poly(ib, width)).scale(weight);
        rem = rem.add(&diff);
    }
    rem
}

/// Independently replay `steps` from `spec_bits - impl_bits (mod 2^w)` and confirm
/// every gate rewrite succeeds and the final remainder is identically `0`.
pub fn verify_aig_certificate(
    g: &Aig,
    spec_bits: &[Lit],
    impl_bits: &[Lit],
    width: u32,
    bool_vars: &HashSet<u32>,
    max_terms: usize,
    steps: &[RewriteStep],
) -> bool {
    let mut rem = build_aig_miter_poly(spec_bits, impl_bits, width);
    for step in steps {
        let v = step.node_id as usize;
        let Some(&Node::And(a, b)) = g.nodes.get(v) else {
            return false;
        };
        let Ok(repl) = lit_poly(a, width).mul(&lit_poly(b, width), bool_vars, max_terms) else {
            return false;
        };
        let Ok(next_rem) = rem.substitute_var(step.node_id, &repl, bool_vars, max_terms) else {
            return false;
        };
        rem = next_rem;
    }
    rem.is_zero()
}

/// Check bit-level combinational word equivalence directly on an `Aig`
/// (`sum_i 2^i * spec_bits[i] == sum_i 2^i * impl_bits[i] (mod 2^w)`) via
/// reverse-topological Groebner-basis rewriting over `Z_{2^w}`.
pub fn check_aig_word_miter(
    g: &Aig,
    spec_bits: &[Lit],
    impl_bits: &[Lit],
    cfg: &PolySecConfig,
) -> Result<PolySecResult> {
    if spec_bits.len() != impl_bits.len() || spec_bits.is_empty() || spec_bits.len() > 128 {
        bail!("spec/impl bit-vectors must have matching width in 1..=128");
    }
    if !g.constraints.is_empty() {
        return Ok(PolySecResult {
            verdict: PolySecVerdict::FallbackNeeded {
                reason: "AIG contains constraints (unsupported by unconstrained PolySEC)".into(),
            },
            domain: None,
            rewrite_steps: 0,
            peak_terms: 0,
            certificate: None,
        });
    }
    let width = spec_bits.len() as u32;
    let bool_vars: HashSet<u32> = (1..g.nodes.len() as u32).collect();

    let mut rem = build_aig_miter_poly(spec_bits, impl_bits, width);

    let mut steps = Vec::new();
    let mut peak_terms = rem.num_terms();
    for v in (1..g.nodes.len() as u32).rev() {
        if !rem.contains_var(v) {
            continue;
        }
        match g.nodes[v as usize] {
            Node::And(a, b) => {
                let pa = lit_poly(a, width);
                let pb = lit_poly(b, width);
                let repl = match pa.mul(&pb, &bool_vars, cfg.max_terms) {
                    Ok(p) => p,
                    Err(e) => {
                        return Ok(PolySecResult {
                            verdict: PolySecVerdict::FallbackNeeded {
                                reason: e.to_string(),
                            },
                            domain: Some(AlgebraicDomain::ZMod2W { width }),
                            rewrite_steps: steps.len(),
                            peak_terms,
                            certificate: None,
                        });
                    }
                };
                rem = match rem.substitute_var(v, &repl, &bool_vars, cfg.max_terms) {
                    Ok(p) => p,
                    Err(e) => {
                        return Ok(PolySecResult {
                            verdict: PolySecVerdict::FallbackNeeded {
                                reason: e.to_string(),
                            },
                            domain: Some(AlgebraicDomain::ZMod2W { width }),
                            rewrite_steps: steps.len(),
                            peak_terms,
                            certificate: None,
                        });
                    }
                };
                peak_terms = peak_terms.max(rem.num_terms());
                steps.push(RewriteStep {
                    node_id: v,
                    op: "and".into(),
                    remainder_terms: rem.num_terms(),
                });
            }
            Node::Input | Node::Latch | Node::Const => {}
        }
    }

    let domain = AlgebraicDomain::ZMod2W { width };
    if rem.is_zero() {
        let verified = verify_aig_certificate(
            g,
            spec_bits,
            impl_bits,
            width,
            &bool_vars,
            cfg.max_terms,
            &steps,
        );
        if !verified {
            return Ok(PolySecResult {
                verdict: PolySecVerdict::FallbackNeeded {
                    reason: "AIG Z_{2^w} certificate replay failed".into(),
                },
                domain: Some(domain),
                rewrite_steps: steps.len(),
                peak_terms,
                certificate: None,
            });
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

    // Extract concrete boolean input witness and replay directly on `g`.
    let witness = rem
        .find_nonzero_witness(&bool_vars)
        .ok_or_else(|| anyhow!("non-zero boolean polynomial failed witness extraction"))?;
    let mut node_vals = vec![false; g.nodes.len()];
    for v in 1..g.nodes.len() {
        node_vals[v] = match g.nodes[v] {
            Node::Const => false,
            Node::Input | Node::Latch => witness.get(&(v as u32)).copied().unwrap_or(0) & 1 == 1,
            Node::And(a, b) => {
                let va = node_vals[var(a) as usize] ^ is_neg(a);
                let vb = node_vals[var(b) as usize] ^ is_neg(b);
                va && vb
            }
        };
    }
    let eval_word = |bits: &[Lit]| -> u128 {
        let mut acc = 0u128;
        for (i, &l) in bits.iter().enumerate() {
            if node_vals[var(l) as usize] ^ is_neg(l) {
                acc |= 1u128 << i;
            }
        }
        acc
    };
    let spec_value = eval_word(spec_bits);
    let impl_value = eval_word(impl_bits);
    let mut inputs = BTreeMap::new();
    let mut named_inputs = BTreeMap::new();
    for (idx, &inp) in g.inputs.iter().enumerate() {
        let v = var(inp);
        let val = u128::from(node_vals[v as usize]);
        inputs.insert(idx as u32, val);
        let name = g
            .names
            .get(&v)
            .cloned()
            .unwrap_or_else(|| format!("in_{idx}"));
        named_inputs.insert(name, val);
    }
    // Include `Node::Latch` cutpoint assignments so sequential AIG miters
    // carry a complete concrete counterexample assignment.
    let latch_base = g.inputs.len() as u32;
    for (idx, latch) in g.latches.iter().enumerate() {
        let v = var(latch.lit);
        let val = u128::from(node_vals[v as usize]);
        inputs.insert(latch_base + idx as u32, val);
        let name = g
            .names
            .get(&v)
            .cloned()
            .unwrap_or_else(|| format!("latch_{idx}"));
        named_inputs.insert(name, val);
    }
    Ok(PolySecResult {
        verdict: PolySecVerdict::NotEquivalent(PolyCex {
            inputs,
            named_inputs,
            spec_value,
            impl_value,
            verified: spec_value != impl_value,
        }),
        domain: Some(domain),
        rewrite_steps: steps.len(),
        peak_terms,
        certificate: None,
    })
}
