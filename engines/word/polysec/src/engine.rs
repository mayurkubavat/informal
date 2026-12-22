//! `informal_engine::Engine` adapter for `PolySEC` (`polysec`).

use crate::sec::{check_btor2_miter_until, PolySecConfig, PolySecVerdict};
use informal_engine::{
    Capabilities, CheckRequest, Effort, Engine, EngineDomain, EngineKind, EngineResult,
    ModelFormat, RunContext, Verdict,
};
use std::sync::Arc;
use std::time::Instant;

/// Computer-algebra (`Z_{2^w}` / `GF(2)`) combinational datapath SEC engine (`polysec`).
pub struct PolySecEngine;

impl Engine for PolySecEngine {
    fn name(&self) -> &str {
        "polysec"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            formats: vec![ModelFormat::Btor2],
            proves: true,
            finds_bugs: true,
            liveness: false,
            domain: EngineDomain::WordLevel,
            kind: EngineKind::Hybrid,
            min_effort: Effort::Low,
            certifies: false,
            ..Default::default()
        }
    }

    fn check(&self, req: &CheckRequest, ctx: &RunContext) -> anyhow::Result<EngineResult> {
        let t0 = Instant::now();
        let make_res = |verdict: Verdict, witness: Option<String>| EngineResult {
            engine: self.name().into(),
            verdict,
            wall_ms: t0.elapsed().as_millis(),
            witness,
            certificate: None,
        };
        if ctx.should_stop() {
            return Ok(make_res(
                Verdict::Unknown {
                    reason: ctx.stop_reason().into(),
                },
                None,
            ));
        }
        let text = match std::fs::read_to_string(&req.model) {
            Ok(t) => t,
            Err(e) => {
                return Ok(make_res(
                    Verdict::Unknown {
                        reason: format!("{e}"),
                    },
                    None,
                ))
            }
        };
        if ctx.should_stop() {
            return Ok(make_res(
                Verdict::Unknown {
                    reason: ctx.stop_reason().into(),
                },
                None,
            ));
        }
        let model = match informal_ir::parse(&text) {
            Ok(m) => m,
            Err(e) => {
                return Ok(make_res(
                    Verdict::Unknown {
                        reason: format!("{e}"),
                    },
                    None,
                ))
            }
        };
        match check_btor2_miter_until(&model, &PolySecConfig::default(), &|| ctx.should_stop()) {
            Ok(res) => match res.verdict {
                PolySecVerdict::Equivalent if res.certificate.is_some_and(|c| c.verified) => {
                    Ok(make_res(Verdict::Safe, None))
                }
                PolySecVerdict::Equivalent => Ok(make_res(
                    Verdict::Unknown {
                        reason: "polysec certificate failed verification".into(),
                    },
                    None,
                )),
                PolySecVerdict::NotEquivalent(cex) if cex.verified => {
                    let witness = format!(
                        "polysec cex: spec=0x{:x} impl=0x{:x} inputs={:?}",
                        cex.spec_value, cex.impl_value, cex.named_inputs
                    );
                    Ok(make_res(Verdict::Unsafe { depth: Some(0) }, Some(witness)))
                }
                PolySecVerdict::NotEquivalent(_) => Ok(make_res(
                    Verdict::Unknown {
                        reason: "polysec counterexample failed replay".into(),
                    },
                    None,
                )),
                PolySecVerdict::FallbackNeeded { reason } => {
                    let reason = if ctx.should_stop() {
                        ctx.stop_reason().into()
                    } else {
                        reason
                    };
                    Ok(make_res(Verdict::Unknown { reason }, None))
                }
            },
            Err(e) => Ok(make_res(
                Verdict::Unknown {
                    reason: format!("{e:#}"),
                },
                None,
            )),
        }
    }
}

/// Standalone `PolySEC` engine entry (`polysec`).
pub fn engines() -> Vec<Arc<dyn Engine>> {
    vec![Arc::new(PolySecEngine)]
}
