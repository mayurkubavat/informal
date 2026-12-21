//! What an engine hands back with a definitive verdict, so that a program
//! that shares no code with InFormal can check the verdict.
//!
//! Everything here is in terms of the bit-level model as loaded from the
//! file (AIGER as is, Btor2 bit-blasted), before any preprocessing: AIGER
//! literals (`2 * var + negated`) of its latches, and its latches and
//! inputs by index. `informal-bmc` turns a certificate into the files the
//! outside checkers read (`informal_bmc::certificate`).

use serde::{Deserialize, Serialize};

/// A clause over AIGER literals of the loaded model's latches.
pub type Clause = Vec<u32>;

/// Machine-checkable proof or counterexample witness emitted alongside a
/// definitive verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Certificate {
    /// SAFE: the conjunction of the clauses holds in every initial state,
    /// is kept by every step, and excludes every bad state (states and
    /// steps that meet the constraints).
    Invariant {
        /// Clauses over loaded-model latch literals forming an inductive invariant.
        clauses: Vec<Clause>,
    },
    /// SAFE by k-induction: `clauses` is an inductive invariant as above
    /// (but need not exclude the bad states); no bad state is reachable in
    /// fewer than `k` steps; and after `k` consecutive good states that
    /// satisfy it, the next state is good. `simple_path` is set when the
    /// last part only holds for paths without a repeated state: such a
    /// proof has no witness circuit yet.
    KInduction {
        /// Induction depth `k`.
        k: u32,
        /// Optional strengthening inductive invariant clauses.
        clauses: Vec<Clause>,
        /// Whether the induction step relies on simple-path uniqueness constraints.
        simple_path: bool,
    },
    /// SAFE, proved on a clock-folded model (one step is two of the loaded
    /// model): the clauses hold in every initial state and again after
    /// every two steps; such a state is not bad and neither is the one
    /// after it.
    TwoStep {
        /// Clauses holding on every even (initial-clock-phase) reachable state.
        clauses: Vec<Clause>,
    },
    /// SAFE by k-induction on a clock-folded model (one folded step is two
    /// loaded steps; folded states are the loaded states of the clock's
    /// initial phase): `clauses` is a two-step invariant as in
    /// [`Certificate::TwoStep`] (but need not exclude the bad states); no
    /// bad state is reachable in fewer than `2k` steps; and on a path of
    /// `2k + 2` states that starts in that phase, meets the constraints
    /// and the clauses on every other state and has no bad state in the
    /// first `2k`, neither of the last two is bad (the last one while it
    /// meets the constraints). `simple_path` as for
    /// [`Certificate::KInduction`].
    TwoStepKInduction {
        /// Folded induction depth `k` (corresponding to `2k` loaded steps).
        k: u32,
        /// Optional two-step strengthening invariant clauses.
        clauses: Vec<Clause>,
        /// Whether the induction step relies on simple-path uniqueness constraints.
        simple_path: bool,
    },
    /// SAFE: an inductive invariant (or two-step invariant when `two_step`)
    /// whose clauses may reference pure-state combinational AND gates
    /// `aux_ands` over the loaded model's latches (virtual node indices
    /// `orig.nodes.len() .. orig.nodes.len() + aux_ands.len()`). Emitted by
    /// IC3 with internal signals (`informal-ic3-inn`) for zero-extra-latch
    /// Certifaiger witness circuits.
    CircuitInvariant {
        /// Pure-state auxiliary AND gates `(lhs, rhs)` appended after `orig.nodes`.
        aux_ands: Vec<(u32, u32)>,
        /// Inductive clauses referencing loaded latches and `aux_ands`.
        clauses: Vec<Clause>,
        /// Whether the invariant holds on every two-step clock-folded phase.
        two_step: bool,
    },
    /// UNSAFE: a path to a bad state. `init` has one character (`0` or
    /// `1`) per latch, used for the latches without a constant initial
    /// value; `inputs` has one string per step, one character per input.
    /// The bad state is in the last step.
    Trace {
        /// Initial latch assignment string (`0`/`1`, one char per loaded latch).
        init: String,
        /// Per-cycle primary input assignment strings (`0`/`1`, one char per loaded input).
        inputs: Vec<String>,
    },
}

impl Certificate {
    /// A short name for reports.
    pub fn kind(&self) -> &'static str {
        match self {
            Certificate::Invariant { .. } => "invariant",
            Certificate::KInduction { .. } => "k-induction",
            Certificate::TwoStep { .. } => "two-step",
            Certificate::CircuitInvariant {
                two_step: false, ..
            } => "circuit-invariant",
            Certificate::CircuitInvariant { two_step: true, .. } => "two-step-circuit",
            Certificate::TwoStepKInduction { .. } => "two-step-k-induction",
            Certificate::Trace { .. } => "trace",
        }
    }

    /// True when `informal_bmc::certificate` can emit an external Certifaiger
    /// witness circuit or AIGER/Btor2 counterexample witness for this proof.
    /// (Only `k >= 2` simple-path k-induction currently lacks a witness circuit;
    /// `k = 1` simple-path proofs use stutter-collapsed witness circuits.)
    pub fn is_externally_certifiable(&self) -> bool {
        match self {
            Certificate::Invariant { .. }
            | Certificate::TwoStep { .. }
            | Certificate::CircuitInvariant { .. }
            | Certificate::Trace { .. } => true,
            Certificate::KInduction { k, simple_path, .. }
            | Certificate::TwoStepKInduction { k, simple_path, .. } => !simple_path || *k == 1,
        }
    }
}

/// `0` / `1` characters for a row of values.
pub fn bits(values: impl IntoIterator<Item = bool>) -> String {
    values
        .into_iter()
        .map(|b| if b { '1' } else { '0' })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn certificates_round_trip_as_json() {
        let all = [
            Certificate::Invariant {
                clauses: vec![vec![2, 5], vec![]],
            },
            Certificate::KInduction {
                k: 3,
                clauses: vec![vec![4]],
                simple_path: true,
            },
            Certificate::TwoStep { clauses: vec![] },
            Certificate::CircuitInvariant {
                aux_ands: vec![(2, 4)],
                clauses: vec![vec![7]],
                two_step: false,
            },
            Certificate::TwoStepKInduction {
                k: 2,
                clauses: vec![vec![3]],
                simple_path: false,
            },
            Certificate::Trace {
                init: bits([false, true]),
                inputs: vec!["10".into(), "".into()],
            },
        ];
        for c in all {
            let s = serde_json::to_string(&c).unwrap();
            assert_eq!(serde_json::from_str::<Certificate>(&s).unwrap(), c, "{s}");
        }
        let s = serde_json::to_string(&Certificate::TwoStep { clauses: vec![] }).unwrap();
        assert_eq!(s, r#"{"kind":"two-step","clauses":[]}"#);
    }
}
