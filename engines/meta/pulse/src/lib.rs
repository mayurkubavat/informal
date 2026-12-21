//! `informal-pulse`: Online progress-telemetry portfolio controller (RFC-006).
//!
//! Tracks per-worker bound velocity, proof-obligation growth, and RSS slope so
//! formal verification portfolios can dynamically suspend stalled/ballooning
//! engines and promote reserve specialists onto reclaimed CPU slots.

#![warn(missing_docs)]

pub mod controller;
pub mod telemetry;

pub use controller::{PulseAction, PulseController, PulseEvent, PulsePolicy, PulseReason};
pub use telemetry::{EngineRole, WorkerTelemetry};
