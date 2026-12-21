//! `informal-phase`: Symbolic phase splitting and generalized period-p folding (RFC-004).

#![warn(missing_docs)]

pub mod engine;
pub mod fold;
pub mod split;

pub use engine::{engines, PhaseEngine};

pub use fold::{fold_p_steps, solve_period_p, verify_p_step_invariant, PeriodFoldOutcome};
pub use split::{
    detect_monotone_latches, find_completion_depth, solve_phase_split, MonotoneLatch,
    PhaseSplitConfig, PhaseSplitOutcome, PhaseSplitStats,
};
