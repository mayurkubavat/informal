//! `informal-orbit`: Symmetry-quotiented and orbit-projecting IC3 (`RFC-001`).
//!
//! # Architecture
//! - [`automorphism`]: discovers candidate indexed-array permutations
//!   ([`discover_indexed_candidates`]) and proves exact semantic invariance of
//!   `(I, T, C, B)` via a fresh SAT equivalence miter ([`verify_automorphism`]).
//! - [`orbit`]: computes BFS symmetry orbits and canonical representatives of
//!   IC3 blocked cubes under verified generators ([`OrbitProjector`]).
//! - [`solver`]: solves a representative slot, projects its proved invariant
//!   orbit across all symmetric slots, closes the final invariant under the
//!   symmetry group, and certifies every verdict via `informal_bmc::certify`.
//! - [`engine`]: exposes [`OrbitEngine`] behind [`informal_engine::Engine`],
//!   emitting independent proof/trace certificates and named witnesses.

#![warn(missing_docs)]

pub mod automorphism;
pub mod engine;
pub mod orbit;
pub mod solver;

pub use automorphism::{
    discover_indexed_candidates, verify_automorphism, AigPermutation, AutomorphismAudit,
};
pub use engine::{engines, OrbitEngine};
pub use orbit::OrbitProjector;
pub use solver::{solve_orbit, OrbitConfig, OrbitOutcome, OrbitStats};
