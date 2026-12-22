//! Pure-Rust sparse multivariate polynomial ring engine over `Z_{2^w}`
//! (`1 <= w <= 128`) with boolean idempotence (`x^2 = x`), reverse-topological
//! Groebner-basis rewriting, concrete evaluation, and non-zero witness extraction.

use anyhow::{bail, Result};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Binary exponentiation `base^exp mod 2^w` (`mask = 2^w - 1`) in `O(log exp)` steps.
#[inline]
fn pow_mod(mut base: u128, mut exp: u32, mask: u128) -> u128 {
    let mut acc = 1u128 & mask;
    base &= mask;
    while exp > 0 {
        if exp & 1 == 1 {
            acc = acc.wrapping_mul(base) & mask;
        }
        exp >>= 1;
        if exp > 0 {
            base = base.wrapping_mul(base) & mask;
        }
    }
    acc
}

/// Bitmask for arithmetic modulo `2^w` (`1 <= w <= 128`).
#[inline]
pub fn mod_mask(width: u32) -> u128 {
    assert!((1..=128).contains(&width), "width {width} out of 1..=128");
    if width == 128 {
        u128::MAX
    } else {
        (1u128 << width) - 1
    }
}

/// Maximum allowed variable exponent in a single [`Monomial`] before cleanly
/// yielding a term/degree overflow error to trigger SAT/SMT fallback.
pub const MAX_MONOMIAL_EXP: u32 = 65_536;

/// Canonical product of `(var_id, exponent)` sorted strictly by `var_id`.
/// Empty `factors` represents the constant monomial `1`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Monomial {
    /// Strictly ascending `(var_id, exponent)` pairs with non-zero exponents.
    pub factors: Vec<(u32, u32)>,
}

impl Monomial {
    /// Construct the unit constant monomial `1`.
    pub fn one() -> Self {
        Self {
            factors: Vec::new(),
        }
    }

    /// Construct the degree-1 monomial `x_id`.
    pub fn var(id: u32) -> Self {
        Self {
            factors: vec![(id, 1)],
        }
    }

    /// Total degree of this monomial (sum of variable exponents).
    pub fn degree(&self) -> u64 {
        self.factors
            .iter()
            .fold(0u64, |acc, &(_, e)| acc.saturating_add(u64::from(e)))
    }

    /// Return the exponent of `id` in this monomial (`0` if absent).
    pub fn exponent_of(&self, id: u32) -> u32 {
        self.factors
            .binary_search_by_key(&id, |&(v, _)| v)
            .map(|i| self.factors[i].1)
            .unwrap_or(0)
    }

    /// Return `(exponent_of(id), self / id^e)`.
    pub fn split_var(&self, id: u32) -> (u32, Monomial) {
        match self.factors.binary_search_by_key(&id, |&(v, _)| v) {
            Ok(idx) => {
                let exp = self.factors[idx].1;
                let mut rest = Vec::with_capacity(self.factors.len() - 1);
                rest.extend_from_slice(&self.factors[..idx]);
                rest.extend_from_slice(&self.factors[idx + 1..]);
                (exp, Monomial { factors: rest })
            }
            Err(_) => (0, self.clone()),
        }
    }

    /// Multiply two monomials, collapsing `x^k -> x` for every variable in `bool_vars`.
    /// Returns an error if any variable exponent overflows `u32` or exceeds [`MAX_MONOMIAL_EXP`].
    pub fn mul(&self, other: &Monomial, bool_vars: &HashSet<u32>) -> Result<Monomial> {
        let mut out = Vec::with_capacity(self.factors.len() + other.factors.len());
        let (mut i, mut j) = (0, 0);
        while i < self.factors.len() && j < other.factors.len() {
            let (va, ea) = self.factors[i];
            let (vb, eb) = other.factors[j];
            if va < vb {
                out.push((va, ea));
                i += 1;
            } else if vb < va {
                out.push((vb, eb));
                j += 1;
            } else {
                let e = if bool_vars.contains(&va) {
                    1
                } else {
                    let sum = ea
                        .checked_add(eb)
                        .ok_or_else(|| anyhow::anyhow!("monomial exponent overflow on var {va}"))?;
                    if sum > MAX_MONOMIAL_EXP {
                        bail!(
                            "monomial exponent {sum} exceeds cap ({MAX_MONOMIAL_EXP}) on var {va}"
                        );
                    }
                    sum
                };
                out.push((va, e));
                i += 1;
                j += 1;
            }
        }
        out.extend_from_slice(&self.factors[i..]);
        out.extend_from_slice(&other.factors[j..]);
        Ok(Monomial { factors: out })
    }
}

/// Sparse polynomial over `Z_{2^w}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Poly {
    /// Bit-width `w` defining modulus `2^w` (`1 <= w <= 128`).
    pub width: u32,
    /// Non-zero `(monomial, coefficient mod 2^w)` terms in canonical order.
    pub terms: BTreeMap<Monomial, u128>,
}

impl Poly {
    /// Construct the zero polynomial in `Z_{2^width}`.
    pub fn zero(width: u32) -> Self {
        let _ = mod_mask(width);
        Self {
            width,
            terms: BTreeMap::new(),
        }
    }

    /// Construct the constant polynomial `c mod 2^width`.
    pub fn constant(width: u32, c: u128) -> Self {
        let mask = mod_mask(width);
        let v = c & mask;
        let mut p = Self::zero(width);
        if v != 0 {
            p.terms.insert(Monomial::one(), v);
        }
        p
    }

    /// Construct the single-variable polynomial `x_id` in `Z_{2^width}`.
    pub fn var(width: u32, id: u32) -> Self {
        let mut p = Self::zero(width);
        p.terms.insert(Monomial::var(id), 1);
        p
    }

    /// Return `true` iff this polynomial has no non-zero terms.
    pub fn is_zero(&self) -> bool {
        self.terms.is_empty()
    }

    /// Return the number of non-zero monomial terms in `self`.
    pub fn num_terms(&self) -> usize {
        self.terms.len()
    }

    /// Accumulate `coeff * m (mod 2^width)` into `self`, pruning zero cancellations.
    pub fn add_term(&mut self, m: Monomial, coeff: u128) {
        let mask = mod_mask(self.width);
        let c = coeff & mask;
        if c == 0 {
            return;
        }
        let next = self.terms.get(&m).copied().unwrap_or(0).wrapping_add(c) & mask;
        if next == 0 {
            self.terms.remove(&m);
        } else {
            self.terms.insert(m, next);
        }
    }

    /// Return `self + other (mod 2^width)`.
    pub fn add(&self, other: &Poly) -> Poly {
        assert_eq!(self.width, other.width);
        let mut out = self.clone();
        for (m, &c) in &other.terms {
            out.add_term(m.clone(), c);
        }
        out
    }

    /// Return `-self (mod 2^width)`.
    pub fn neg(&self) -> Poly {
        let mask = mod_mask(self.width);
        let mut out = Poly::zero(self.width);
        for (m, &c) in &self.terms {
            let nc = 0u128.wrapping_sub(c) & mask;
            if nc != 0 {
                out.terms.insert(m.clone(), nc);
            }
        }
        out
    }

    /// Return `self - other (mod 2^width)`.
    pub fn sub(&self, other: &Poly) -> Poly {
        assert_eq!(self.width, other.width);
        let mask = mod_mask(self.width);
        let mut out = self.clone();
        for (m, &c) in &other.terms {
            out.add_term(m.clone(), 0u128.wrapping_sub(c) & mask);
        }
        out
    }

    /// Return `factor * self (mod 2^width)`.
    pub fn scale(&self, factor: u128) -> Poly {
        let mask = mod_mask(self.width);
        let f = factor & mask;
        let mut out = Poly::zero(self.width);
        if f == 0 {
            return out;
        }
        for (m, &c) in &self.terms {
            let nc = c.wrapping_mul(f) & mask;
            if nc != 0 {
                out.terms.insert(m.clone(), nc);
            }
        }
        out
    }

    /// Multiply `self * other (mod 2^width)` with boolean idempotence (`x^2 = x`)
    /// for variables in `bool_vars`, failing if terms exceed `max_terms`.
    pub fn mul(&self, other: &Poly, bool_vars: &HashSet<u32>, max_terms: usize) -> Result<Poly> {
        assert_eq!(self.width, other.width);
        let mask = mod_mask(self.width);
        let mut out = Poly::zero(self.width);
        for (ma, &ca) in &self.terms {
            for (mb, &cb) in &other.terms {
                let c = ca.wrapping_mul(cb) & mask;
                if c != 0 {
                    out.add_term(ma.mul(mb, bool_vars)?, c);
                    if out.terms.len() > max_terms {
                        bail!("polynomial term limit ({max_terms}) exceeded");
                    }
                }
            }
        }
        Ok(out)
    }

    /// Raise `self` to power `exp` modulo `2^width` via binary exponentiation.
    pub fn pow(&self, exp: u32, bool_vars: &HashSet<u32>, max_terms: usize) -> Result<Poly> {
        if exp == 0 {
            return Ok(Poly::constant(self.width, 1));
        }
        if exp == 1 {
            return Ok(self.clone());
        }
        let mut base = self.clone();
        let mut acc = Poly::constant(self.width, 1);
        let mut e = exp;
        while e > 0 {
            if e & 1 == 1 {
                acc = acc.mul(&base, bool_vars, max_terms)?;
            }
            e >>= 1;
            if e > 0 {
                base = base.mul(&base, bool_vars, max_terms)?;
            }
        }
        Ok(acc)
    }

    /// True if variable `id` occurs in any monomial of `self`.
    pub fn contains_var(&self, id: u32) -> bool {
        self.terms.keys().any(|m| m.exponent_of(id) > 0)
    }

    /// Replace every occurrence of `var_id` with `replacement` in `self`.
    pub fn substitute_var(
        &self,
        var_id: u32,
        replacement: &Poly,
        bool_vars: &HashSet<u32>,
        max_terms: usize,
    ) -> Result<Poly> {
        if !self.contains_var(var_id) {
            return Ok(self.clone());
        }
        let mask = mod_mask(self.width);
        let mut out = Poly::zero(self.width);
        let mut pow_cache: HashMap<u32, Poly> = HashMap::new();
        for (m, &c) in &self.terms {
            let (exp, rest) = m.split_var(var_id);
            if exp == 0 {
                out.add_term(rest, c);
                continue;
            }
            let r_pow = if let Some(p) = pow_cache.get(&exp) {
                p
            } else {
                let p = replacement.pow(exp, bool_vars, max_terms)?;
                pow_cache.entry(exp).or_insert(p)
            };
            for (rm, &rc) in &r_pow.terms {
                let prod_c = c.wrapping_mul(rc) & mask;
                if prod_c != 0 {
                    out.add_term(rest.mul(rm, bool_vars)?, prod_c);
                    if out.terms.len() > max_terms {
                        bail!("polynomial term limit ({max_terms}) exceeded during substitution");
                    }
                }
            }
        }
        Ok(out)
    }

    /// Evaluate `self` modulo `2^w` under concrete assignment `env` (unassigned vars default to 0).
    pub fn eval(&self, env: &HashMap<u32, u128>) -> u128 {
        let mask = mod_mask(self.width);
        let mut sum = 0u128;
        for (m, &c) in &self.terms {
            let mut term = c & mask;
            for &(v, e) in &m.factors {
                let val = env.get(&v).copied().unwrap_or(0) & mask;
                let p = pow_mod(val, e, mask);
                term = term.wrapping_mul(p) & mask;
                if term == 0 {
                    break;
                }
            }
            sum = sum.wrapping_add(term) & mask;
        }
        sum
    }

    /// Extract a concrete variable assignment where `self.eval(&env) != 0 (mod 2^w)`.
    ///
    /// For multilinear boolean polynomials (`bool_vars`), setting the variables
    /// of a minimal-degree monomial to `1` and all others to `0` is guaranteed
    /// to yield a non-zero evaluation in `O(|self|)` time. For word-level
    /// polynomials with higher-degree terms, probes small deterministic residues.
    pub fn find_nonzero_witness(&self, bool_vars: &HashSet<u32>) -> Option<HashMap<u32, u128>> {
        if self.is_zero() {
            return None;
        }
        // 1. Minimal-degree monomial witness (always exact for boolean/multilinear polys).
        let min_m = self
            .terms
            .keys()
            .min_by_key(|m| (m.degree(), m.factors.len()))?;
        let mut env: HashMap<u32, u128> = HashMap::new();
        for &(v, _) in &min_m.factors {
            env.insert(v, 1);
        }
        if self.eval(&env) != 0 {
            return Some(env);
        }

        // 2. Collect all variables in `self` and probe deterministic small residues.
        let mut vars: Vec<u32> = self
            .terms
            .keys()
            .flat_map(|m| m.factors.iter().map(|&(v, _)| v))
            .collect();
        vars.sort_unstable();
        vars.dedup();

        let mask = mod_mask(self.width);
        let probes: [u128; 8] = [0, 1, 2, 3, 5, 7, 13, mask];

        // Single-variable probes on top of minimal-monomial assignment.
        for &v in &vars {
            let candidates: &[u128] = if bool_vars.contains(&v) {
                &[0, 1]
            } else {
                &probes
            };
            for &val in candidates {
                let mut e = env.clone();
                e.insert(v, val & mask);
                if self.eval(&e) != 0 {
                    return Some(e);
                }
            }
        }

        // Deterministic pseudo-random multi-variable probes (xorshift64).
        let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
        for _ in 0..256 {
            let mut e = HashMap::with_capacity(vars.len());
            for &v in &vars {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                let val = if bool_vars.contains(&v) {
                    u128::from(seed & 1)
                } else {
                    u128::from(seed) & mask
                };
                e.insert(v, val);
            }
            if self.eval(&e) != 0 {
                return Some(e);
            }
        }
        None
    }
}
