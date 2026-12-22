//! `informal_engine::Engine` adapter for `Split-IC3` (`split`).

use crate::solver::{solve_split_ic3_ctx, SplitConfig};
use informal_bmc::{result, unknown};
use informal_engine::{
    Capabilities, CheckRequest, Effort, Engine, EngineDomain, EngineKind, EngineResult,
    ModelFormat, RunContext, Verdict,
};
use std::sync::Arc;
use std::time::Instant;

/// Coupled control-bit / datapath-word co-proving IC3 engine (`split`).
pub struct SplitEngine;

impl Engine for SplitEngine {
    fn name(&self) -> &str {
        "split"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            formats: vec![ModelFormat::Btor2],
            proves: true,
            finds_bugs: true,
            liveness: false,
            domain: EngineDomain::WordLevel,
            kind: EngineKind::Hybrid,
            min_effort: Effort::Standard,
            certifies: false,
            ..Default::default()
        }
    }

    fn check(&self, req: &CheckRequest, ctx: &RunContext) -> anyhow::Result<EngineResult> {
        let t0 = Instant::now();
        if ctx.should_stop() {
            return Ok(result(self.name(), unknown(ctx.stop_reason()), t0));
        }
        let text = match std::fs::read_to_string(&req.model) {
            Ok(t) => t,
            Err(e) => return Ok(result(self.name(), unknown(format!("{e}")), t0)),
        };
        let model = match informal_ir::parse(&text) {
            Ok(m) => m,
            Err(e) => return Ok(result(self.name(), unknown(format!("{e}")), t0)),
        };
        let cfg = SplitConfig {
            timeout: req.timeout,
            ..SplitConfig::default()
        };
        match solve_split_ic3_ctx(&model, &cfg, informal_sat::best, ctx) {
            Ok(res) if res.report.certified => Ok(result(self.name(), res.verdict, t0)),
            Ok(res) => Ok(result(
                self.name(),
                match res.verdict {
                    Verdict::Unknown { reason } => Verdict::Unknown { reason },
                    _ => Verdict::Unknown {
                        reason: "split-ic3 verdict was not certified".into(),
                    },
                },
                t0,
            )),
            Err(e) => Ok(result(self.name(), unknown(format!("{e:#}")), t0)),
        }
    }
}

/// Standalone `Split-IC3` engine entry (`split`).
pub fn engines() -> Vec<Arc<dyn Engine>> {
    vec![Arc::new(SplitEngine)]
}
