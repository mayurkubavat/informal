//! `informal-split` (`Split-IC3`): Coupled control-bit / datapath-word
//! co-proving IC3 with lazy relational predicate synthesis (RFC-002).

#![warn(missing_docs)]

pub mod engine;
pub mod partition;
pub mod refine;
pub mod solver;

pub use engine::{engines, SplitEngine};

pub use partition::{
    build_control_abstraction, partition_model, AbstractModel, InterfacePred, PartitionConfig,
    ProvedAxiom, SplitPartition,
};
pub use refine::{
    check_concrete_cex, check_concrete_cex_until, synthesize_interface_axioms,
    synthesize_interface_axioms_until, synthesize_word_invariants,
    synthesize_word_invariants_until, WordInvariant,
};
pub use solver::{solve_split_ic3, solve_split_ic3_ctx, SplitConfig, SplitReport, SplitResult};
