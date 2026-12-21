//! Standalone Trusted Computing Base (TCB) certification and external
//! witness-export kernel (`informal-cert`, `RFC-000`).
//!
//! Every definitive `Safe` or `Unsafe` verdict produced by an in-house engine
//! is independently re-verified on the **un-preprocessed** loaded [`informal_aig::Aig`]
//! using fresh SAT queries or direct AIG simulation in [`certify`], and can be
//! serialized into externally checkable Certifaiger witness circuits, `aigsim`
//! AIGER witnesses, or `BtorSim` Btor2 witnesses by [`certificate`].
//!
//! # Soundness boundary
//! - [`certify`] uses its own plain Tseitin encoding and cone-of-influence
//!   traversal, independent of engine CNF templates and preprocessing passes.
//! - [`certify::lift`] carries lemmas and pure-state internal-signal circuits
//!   back from preprocessed/clock-folded models to the loaded model.
//! - [`certificate`] builds Certifaiger-compatible witness circuits (1-step
//!   invariants, pure-state `CircuitInvariant`, two-step folded invariants,
//!   k-induction history circuits, and `k = 1` stutter-collapsed circuits) and
//!   replayed counterexample witnesses.

#![warn(missing_docs)]

pub mod certificate;
pub mod certify;
