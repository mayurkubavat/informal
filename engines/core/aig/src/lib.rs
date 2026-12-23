//! The bit-level model every bit-level engine runs on: an and-inverter
//! graph (AIG) with latches, bad-state and constraint outputs.
//!
//! Models come from AIGER files ([`aiger`]) or from Btor2 by bit-blasting
//! ([`btor`]), and are simplified by [`preprocess`] (cone of influence,
//! sequential constant propagation, structural hashing) before an engine
//! sees them, the way rIC3 does its own simplification in Rust.
//!
//! Literals are AIGER-style: `2 * var + negated`; variable 0 is constant
//! false, so literal 0 is false and 1 is true. Every AND node's inputs are
//! smaller variables, so node order is a topological order.

#![warn(missing_docs)]

pub mod aiger;
pub mod btor;
pub mod l2s;
pub mod passes;
pub mod preprocess;
pub mod reduce;
pub mod split;
pub mod words;

use std::collections::HashMap;
use std::hash::BuildHasherDefault;

/// AIGER-encoded literal: `2 * var + negated`, with `0` = false and `1` = true.
pub type Lit = u32;
/// Constant-false AIGER literal (`0`).
pub const FALSE: Lit = 0;
/// Constant-true AIGER literal (`1`).
pub const TRUE: Lit = 1;

/// Extract the variable index (`l >> 1`) of an AIGER literal.
#[inline]
pub fn var(l: Lit) -> u32 {
    l >> 1
}
/// Flip the polarity bit (`l ^ 1`) of an AIGER literal.
#[inline]
pub fn neg(l: Lit) -> Lit {
    l ^ 1
}
/// Return `true` if `l` is complemented (`l & 1 == 1`).
#[inline]
pub fn is_neg(l: Lit) -> bool {
    l & 1 == 1
}

/// Deterministic fast 64-bit xorshift PRNG shared across bit-level engines
/// and AIG passes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct XorShift64(u64);

impl XorShift64 {
    /// Default non-zero fallback seed when `0` is passed.
    const DEFAULT_SEED: u64 = 0x9E37_79B9_7F4A_7C15;

    /// Construct a PRNG from `seed` (mapping `0` to a fixed non-zero constant).
    #[inline]
    pub const fn new(seed: u64) -> Self {
        Self(if seed == 0 { Self::DEFAULT_SEED } else { seed })
    }

    /// Advance the state and return the next pseudo-random `u64`.
    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    /// Return a pseudo-random integer in `0..bound` (panics if `bound == 0`).
    #[inline]
    pub fn next_usize(&mut self, bound: usize) -> usize {
        (self.next_u64() % bound as u64) as usize
    }

    /// Return a pseudo-random boolean bit.
    #[inline]
    pub fn next_bool(&mut self) -> bool {
        (self.next_u64() & 1) != 0
    }
}

/// Node kind in an [`Aig`] graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Node {
    /// Variable 0 constant false.
    Const,
    /// Primary combinational input.
    Input,
    /// Sequential state-holding latch.
    Latch,
    /// Two-input AND gate over smaller variable indices.
    And(Lit, Lit),
}

/// A latch's value in the first frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Init {
    /// Constant `0` at cycle 0.
    Zero,
    /// Constant `1` at cycle 0.
    One,
    /// Any value (AIGER 1.9 uninitialized latch).
    Free,
    /// The value of a combinational literal in frame 0 (Btor2 `init` with a
    /// non-constant value); not expressible in AIGER.
    Expr(Lit),
}

/// Sequential latch descriptor in [`Aig::latches`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Latch {
    /// The latch's own (positive) literal.
    pub lit: Lit,
    /// Next-state combinational literal driven into the latch.
    pub next: Lit,
    /// Initial-state constraint at cycle 0.
    pub init: Init,
}

/// One rewrite step of [`Aig::and`]'s two-level rules.
enum Step {
    Done(Lit),
    Again(Lit, Lit),
}

/// Deterministic hashing (fixed keys), so runs are reproducible.
type Fixed = BuildHasherDefault<std::collections::hash_map::DefaultHasher>;

/// Sequential And-Inverter Graph (AIG) with structural hashing, safety/liveness
/// properties, and optional signal names.
#[derive(Debug, Clone, Default)]
pub struct Aig {
    /// All AIG nodes in topological order (`nodes[0] == Node::Const`).
    pub nodes: Vec<Node>,
    /// Positive literals of primary inputs in declaration order.
    pub inputs: Vec<Lit>,
    /// Sequential latches with their `next` and `init` definitions.
    pub latches: Vec<Latch>,
    /// Bad-state safety property literals (a trace hitting any bad is unsafe).
    pub bads: Vec<Lit>,
    /// Global invariant constraints that must hold at every cycle of a trace.
    pub constraints: Vec<Lit>,
    /// Optional symbol names for [`Self::bads`] (`b<k>` in AIGER 1.9).
    pub bad_names: Vec<Option<String>>,
    /// Optional symbol names for [`Self::constraints`] (`c<k>` in AIGER 1.9).
    pub constraint_names: Vec<Option<String>>,
    /// Optional symbol names for [`Self::justice`] (`j<k>` in AIGER 1.9).
    pub justice_names: Vec<Option<String>>,
    /// Optional symbol names for [`Self::fairness`] (`f<k>` in AIGER 1.9).
    pub fairness_names: Vec<Option<String>>,
    /// Names for inputs and latches, by variable (when known).
    pub names: HashMap<u32, String, Fixed>,
    /// Named Btor2 `output` lines (bits LSB first), kept only so a trace
    /// replay can show combinational nets; engines and preprocessing
    /// ignore them.
    pub outputs: Vec<(String, Vec<Lit>)>,
    /// Justice properties (Btor2 `justice`): an infinite trace on which
    /// every condition of one is true infinitely often is a counterexample.
    /// Loading a model turns them into bads ([`l2s::to_safety`]), so the
    /// engines see none; they are here for that pass and for checking a
    /// lasso on the model as it was.
    pub justice: Vec<Vec<Lit>>,
    /// Fairness conditions (Btor2 `fair`): only traces on which each is
    /// true infinitely often count for a justice property.
    pub fairness: Vec<Lit>,
    strash: HashMap<(Lit, Lit), Lit, Fixed>,
    /// Fast `var(latch.lit) -> index in self.latches` cache for O(1) `set_next`/`set_init`.
    latch_pos: HashMap<u32, usize, Fixed>,
}

impl Aig {
    /// Create an empty AIG containing only `Node::Const` at variable 0.
    pub fn new() -> Self {
        Aig {
            nodes: vec![Node::Const],
            ..Default::default()
        }
    }

    /// Total number of variables (`nodes.len()`, including constant 0).
    pub fn num_vars(&self) -> u32 {
        self.nodes.len() as u32
    }

    /// Number of [`Node::And`] gates in the graph.
    pub fn num_ands(&self) -> usize {
        self.nodes
            .iter()
            .filter(|n| matches!(n, Node::And(..)))
            .count()
    }

    /// Append a new primary input and return its positive literal.
    pub fn input(&mut self) -> Lit {
        let l = 2 * self.num_vars();
        self.nodes.push(Node::Input);
        self.inputs.push(l);
        l
    }

    /// A new latch; set its next state with [`Aig::set_next`].
    pub fn latch(&mut self, init: Init) -> Lit {
        let l = 2 * self.num_vars();
        self.nodes.push(Node::Latch);
        let idx = self.latches.len();
        self.latches.push(Latch {
            lit: l,
            next: FALSE,
            init,
        });
        self.latch_pos.insert(var(l), idx);
        l
    }

    #[inline]
    fn find_latch_idx(&mut self, latch: Lit) -> usize {
        let v = var(latch);
        if let Some(&idx) = self.latch_pos.get(&v) {
            if self.latches.get(idx).is_some_and(|x| x.lit == latch) {
                return idx;
            }
        }
        let idx = self
            .latches
            .iter()
            .position(|x| x.lit == latch)
            .expect("not a latch");
        self.latch_pos.insert(v, idx);
        idx
    }

    /// Set the next-state literal of `latch` (O(1) via internal latch index).
    pub fn set_next(&mut self, latch: Lit, next: Lit) {
        let idx = self.find_latch_idx(latch);
        self.latches[idx].next = next;
    }

    /// Set the initial-state descriptor of `latch` (O(1) via internal latch index).
    pub fn set_init(&mut self, latch: Lit, init: Init) {
        let idx = self.find_latch_idx(latch);
        self.latches[idx].init = init;
    }

    /// AND with constant folding and structural hashing.
    pub fn and(&mut self, mut a: Lit, mut b: Lit) -> Lit {
        loop {
            if a == FALSE || b == FALSE || a == neg(b) {
                return FALSE;
            }
            if a == TRUE || a == b {
                return b;
            }
            if b == TRUE {
                return a;
            }
            // Two-level rules (as rIC3's aig-rs comb_simplify), with `o`
            // one fanin and `i = (x & y)` or `!(x & y)` the other:
            //   o & (o & y) = (o & y)      o & !(o & y) = o & !y
            //   o & (!o & y) = 0           o & !(!o & y) = o
            match self.two_level(a, b).or_else(|| self.two_level(b, a)) {
                Some(Step::Done(l)) => return l,
                Some(Step::Again(x, y)) => (a, b) = (x, y),
                None => break,
            }
        }
        let key = if a < b { (a, b) } else { (b, a) };
        if let Some(&l) = self.strash.get(&key) {
            return l;
        }
        let l = 2 * self.num_vars();
        self.nodes.push(Node::And(key.0, key.1));
        self.strash.insert(key, l);
        l
    }

    fn two_level(&self, o: Lit, i: Lit) -> Option<Step> {
        let Node::And(x, y) = self.nodes[var(i) as usize] else {
            return None;
        };
        let positive = !is_neg(i);
        if x == o || y == o {
            let other = if x == o { y } else { x };
            return Some(if positive {
                Step::Done(i)
            } else {
                Step::Again(o, neg(other))
            });
        }
        if x == neg(o) || y == neg(o) {
            return Some(Step::Done(if positive { FALSE } else { o }));
        }
        None
    }

    /// Add an AND node exactly as given (readers that must keep variable
    /// numbering, and copies that must keep a model's structure); still
    /// recorded for structural hashing.
    pub fn raw_and(&mut self, a: Lit, b: Lit) -> Lit {
        let l = 2 * self.num_vars();
        self.nodes.push(Node::And(a, b));
        self.strash
            .entry(if a < b { (a, b) } else { (b, a) })
            .or_insert(l);
        l
    }

    /// Logical OR (`!(!a & !b)`).
    pub fn or(&mut self, a: Lit, b: Lit) -> Lit {
        neg(self.and(neg(a), neg(b)))
    }

    /// Logical XOR (`(a & !b) | (!a & b)`) with constant folding.
    pub fn xor(&mut self, a: Lit, b: Lit) -> Lit {
        if a == FALSE {
            return b;
        }
        if b == FALSE {
            return a;
        }
        if a == TRUE {
            return neg(b);
        }
        if b == TRUE {
            return neg(a);
        }
        if a == b {
            return FALSE;
        }
        if a == neg(b) {
            return TRUE;
        }
        let x = self.and(a, neg(b));
        let y = self.and(neg(a), b);
        self.or(x, y)
    }

    /// If-then-else multiplexer (`if c { a } else { b }`).
    pub fn ite(&mut self, c: Lit, a: Lit, b: Lit) -> Lit {
        if c == TRUE || a == b {
            return a;
        }
        if c == FALSE {
            return b;
        }
        let x = self.and(c, a);
        let y = self.and(neg(c), b);
        self.or(x, y)
    }

    /// Conjunction of all literals in `ls` (`TRUE` when empty).
    pub fn and_all(&mut self, ls: &[Lit]) -> Lit {
        ls.iter().fold(TRUE, |acc, &l| self.and(acc, l))
    }

    /// Disjunction of all literals in `ls` (`FALSE` when empty).
    pub fn or_all(&mut self, ls: &[Lit]) -> Lit {
        ls.iter().fold(FALSE, |acc, &l| self.or(acc, l))
    }

    /// Return `true` when `l` refers to a [`Node::Latch`].
    pub fn is_latch(&self, l: Lit) -> bool {
        matches!(self.nodes.get(var(l) as usize), Some(Node::Latch))
    }

    /// Format a one-line summary of input, latch, AND, bad, and constraint counts.
    pub fn summary(&self) -> String {
        format!(
            "inputs {} latches {} ands {} bads {} constraints {}",
            self.inputs.len(),
            self.latches.len(),
            self.num_ands(),
            self.bads.len(),
            self.constraints.len()
        )
    }

    /// Evaluate every node for one frame, given input and latch values.
    pub fn eval(&self, mut leaf: impl FnMut(Lit) -> bool) -> Vec<bool> {
        let mut v = vec![false; self.nodes.len()];
        for (i, n) in self.nodes.iter().enumerate() {
            v[i] = match *n {
                Node::Const => false,
                Node::Input | Node::Latch => leaf(2 * i as u32),
                Node::And(a, b) => lit_val(&v, a) && lit_val(&v, b),
            };
        }
        v
    }
}

/// Load a model at bit level by its extension: AIGER (`.aig`, `.aag`) as
/// is, Btor2 (`.btor2`, `.btor`) bit-blasted, with any liveness properties
/// converted to safety via [`l2s::to_safety`].
pub fn load(path: &std::path::Path) -> anyhow::Result<Aig> {
    match path.extension().and_then(|e| e.to_str()) {
        Some("aig" | "aag") => aiger::read_file(path),
        Some("btor2" | "btor") => {
            let text = std::fs::read_to_string(path)?;
            btor::from_btor2(&informal_ir::parse(&text)?)
        }
        _ => anyhow::bail!("unknown model format: {}", path.display()),
    }
}

/// Load a model at bit level keeping [`Aig::justice`] and [`Aig::fairness`]
/// untouched before liveness-to-safety conversion.
pub fn load_raw(path: &std::path::Path) -> anyhow::Result<Aig> {
    match path.extension().and_then(|e| e.to_str()) {
        Some("aig" | "aag") => aiger::read_file_raw(path),
        Some("btor2" | "btor") => {
            let text = std::fs::read_to_string(path)?;
            btor::from_btor2_raw(&informal_ir::parse(&text)?)
        }
        _ => anyhow::bail!("unknown model format: {}", path.display()),
    }
}

/// Read the boolean value of literal `l` from a per-variable valuation slice.
#[inline]
pub fn lit_val(vals: &[bool], l: Lit) -> bool {
    vals[var(l) as usize] ^ is_neg(l)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folding_and_hashing() {
        let mut g = Aig::new();
        let (a, b) = (g.input(), g.input());
        let x = g.and(a, b);
        assert_eq!(g.and(b, a), x);
        assert_eq!(g.and(a, neg(a)), FALSE);
        assert_eq!(g.and(a, TRUE), a);
        let y = g.xor(a, b);
        let vals = g.eval(|l| l == a);
        assert!(lit_val(&vals, y) && !lit_val(&vals, x));
    }
}
