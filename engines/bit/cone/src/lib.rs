//! `informal-cone`: COI-clustered multi-property IC3 for bulk coverage and
//! unreachability analysis (`RFC-007b`).
//!
//! # Architecture
//! - [`cluster`]: computes each target's backward cone-of-influence latches
//!   ([`coi_latches`]) and partitions `Aig::bads` into high-overlap
//!   [`ConeCluster`] groups via Jaccard similarity ([`cluster_targets`]).
//! - [`sim`]: Phase-0 64-lane bit-parallel simulation sweep
//!   ([`sim_sweep_cluster`]) that retires easily reachable targets before SAT.
//! - [`solver`]: Phase-1 multi-target IC3 driver ([`solve_multi_target`]) that
//!   reuses certified inductive invariants across sibling targets sharing
//!   `(I, T, C)` while propagating parent cancellation and deadline limits.

#![warn(missing_docs)]

pub mod cluster;
pub mod sim;
pub mod solver;

pub use cluster::{cluster_targets, coi_latches, jaccard, ConeCluster};
pub use sim::sim_sweep_cluster;
pub use solver::{solve_multi_target, ConeConfig, ConeOutcome, TargetResult, TargetStatus};
