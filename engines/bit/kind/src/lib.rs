//! Standalone bit-level $k$-induction engine family (`informal-kind` and
//! `informal-kind-ic3`, `RFC-000`).
//!
//! Re-exports [`KInduction`] (lazy simple-path $k$-induction with certified
//! witness generation) and [`KindIc3`] (IC3 invariant seeding followed by
//! strengthened $k$-induction) from `informal-bmc`, and exposes [`engines`] for
//! portfolio registration.

#![warn(missing_docs)]

use informal_engine::Engine;
use std::sync::Arc;

pub use informal_bmc::kind::{KInduction, KindIc3};

/// Standalone $k$-induction engine family (`informal-kind`, `informal-kind-ic3`).
///
/// Returns an empty list when CaDiCaL is not linked into this build.
pub fn engines() -> Vec<Arc<dyn Engine>> {
    if informal_sat::Cadical::signature().is_none() {
        return Vec::new();
    }
    vec![
        Arc::new(KInduction { max_depth: None }),
        Arc::new(KindIc3 { ic3_share: 0.5 }),
    ]
}
