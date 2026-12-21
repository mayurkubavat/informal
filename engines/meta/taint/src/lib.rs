//! `informal-taint`: Static forward taint-cone slicer for X-Prop & SPV (RFC-007a).

#![warn(missing_docs)]

pub mod analyze;
pub mod slice;

pub use analyze::{analyze_taint_cone, verify_cone_closure, TaintCone, TaintReport, TaintSpec};
pub use slice::{build_full_two_copy, build_selective_two_copy, SlicedMiter, TaintError};
