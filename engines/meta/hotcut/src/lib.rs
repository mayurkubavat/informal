//! `informal-hotcut` (`HotCut`): CTI hot-cut register ranking, CEGIS
//! helper-lemma synthesis, and diverse CEX clustering for environment debug
//! (RFC-008).

#![warn(missing_docs)]

pub mod cegis;
pub mod cex_cluster;
pub mod hotcut;

pub use cegis::{
    generate_candidates, prove_with_hotcut, synthesize_helpers, verify_inductive_cubes,
    HelperLemma, HotCutProofResult,
};
pub use cex_cluster::{
    cluster_diverse_cex, cluster_diverse_cex_ctx, CexClusterReport, ProposedAssume,
};
pub use hotcut::{rank_hot_cut, HotLatch};
