//! `informal_engine::Engine` adapter for `PhaseFold` (`phase`).

use crate::split::{solve_phase_split, PhaseSplitConfig};
use informal_bmc::{load_aig, result, unknown, FORMATS};
use informal_engine::{
    Capabilities, CheckRequest, Effort, Engine, EngineDomain, EngineKind, EngineResult, RunContext,
};
use std::sync::Arc;
use std::time::Instant;

/// Symbolic phase-splitting IC3 engine (`phase`).
pub struct PhaseEngine;

impl Engine for PhaseEngine {
    fn name(&self) -> &str {
        "phase"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            formats: FORMATS.to_vec(),
            proves: true,
            finds_bugs: true,
            liveness: false,
            domain: EngineDomain::BitLevel,
            kind: EngineKind::Ic3,
            min_effort: Effort::Standard,
            certifies: false,
            ..Default::default()
        }
    }

    fn check(&self, req: &CheckRequest, ctx: &RunContext) -> anyhow::Result<EngineResult> {
        let t0 = Instant::now();
        let g = match load_aig(&req.model) {
            Ok(g) => g,
            Err(e) => return Ok(result(self.name(), unknown(format!("{e:#}")), t0)),
        };
        let outcome = solve_phase_split(&g, &PhaseSplitConfig::default(), informal_sat::best, ctx);
        Ok(result(self.name(), outcome.verdict, t0))
    }
}

/// Standalone `PhaseFold` engine entry (`phase`).
pub fn engines() -> Vec<Arc<dyn Engine>> {
    vec![Arc::new(PhaseEngine)]
}
