//! `informal-repair`: Semantic-diff invariant repair across RTL commits (RFC-003).

#![warn(missing_docs)]

pub mod format;
pub mod repair;

pub use format::{capture_from_aig, PathCube, PathLit, SvInvError, SvInvariant, SVINV_SCHEMA_V1};
pub use repair::{remap_to_aig, repair_invariant, RemapResult, RepairOutcome, RepairStats};
