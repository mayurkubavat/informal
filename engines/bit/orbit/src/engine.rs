//! `informal_engine::Engine` adapter for `Orbit-IC3` (`orbit`).

use crate::solver::{solve_orbit, OrbitConfig};
use informal_bmc::{format_named_witness, load_aig, result, unknown, Checked, FORMATS};
use informal_engine::{
    Capabilities, Certificate, CheckRequest, Effort, Engine, EngineDomain, EngineKind,
    EngineResult, RunContext, Verdict,
};
use std::sync::Arc;
use std::time::Instant;

/// Symmetry-quotiented / orbit-projecting IC3 engine (`orbit`).
pub struct OrbitEngine;

impl Engine for OrbitEngine {
    fn name(&self) -> &str {
        "orbit"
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
            certifies: true,
            ..Default::default()
        }
    }

    fn check(&self, req: &CheckRequest, ctx: &RunContext) -> anyhow::Result<EngineResult> {
        let t0 = Instant::now();
        let g = match load_aig(&req.model) {
            Ok(g) => g,
            Err(e) => return Ok(result(self.name(), unknown(format!("{e:#}")), t0)),
        };
        let outcome = solve_orbit(&g, &OrbitConfig::default(), informal_sat::best, ctx);
        let (cert, witness) = match (&outcome.verdict, outcome.invariant_cubes, outcome.trace) {
            (Verdict::Safe, Some(cubes), _) => {
                let clauses = cubes
                    .into_iter()
                    .map(|c| c.into_iter().map(informal_aig::neg).collect())
                    .collect();
                (Some(Certificate::Invariant { clauses }), None)
            }
            (Verdict::Unsafe { .. }, _, Some(tr)) => {
                let w = format_named_witness(&g, &tr.init, &tr.inputs);
                let c = Certificate::Trace {
                    init: informal_engine::certificate::bits(tr.init),
                    inputs: tr
                        .inputs
                        .into_iter()
                        .map(informal_engine::certificate::bits)
                        .collect(),
                };
                (Some(c), Some(w))
            }
            _ => (None, None),
        };
        let mut r = result(self.name(), Checked::new(outcome.verdict, cert), t0);
        r.witness = witness;
        Ok(r)
    }
}

/// Standalone `Orbit-IC3` engine entry (`orbit`).
pub fn engines() -> Vec<Arc<dyn Engine>> {
    vec![Arc::new(OrbitEngine)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use informal_engine::ModelFormat;
    use std::time::Duration;

    #[test]
    fn orbit_engine_emits_certificates_and_witnesses() {
        let dir = std::env::temp_dir().join(format!("informal-orbit-eng-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let safe_path = dir.join("safe.btor2");
        std::fs::write(
            &safe_path,
            "\
1 sort bitvec 3
2 sort bitvec 1
3 zero 1
4 one 1
5 constd 1 5
6 state 1 cnt
7 init 1 6 3
8 eq 2 6 5
9 add 1 6 4
10 ite 1 8 3 9
11 next 1 6 10
12 constd 1 7
13 eq 2 6 12
14 bad 13
",
        )
        .unwrap();
        let safe_req = CheckRequest::new(safe_path, ModelFormat::Btor2, Duration::from_secs(10));
        let rs = OrbitEngine
            .check(&safe_req, &RunContext::new(safe_req.timeout))
            .unwrap();
        assert_eq!(rs.verdict, Verdict::Safe);
        assert!(matches!(
            rs.certificate,
            Some(Certificate::Invariant { .. })
        ));

        let bug_path = dir.join("bug.btor2");
        std::fs::write(
            &bug_path,
            "\
1 sort bitvec 3
2 sort bitvec 1
3 zero 1
4 one 1
5 state 1 cnt
6 init 1 5 3
7 add 1 5 4
8 next 1 5 7
9 constd 1 3
10 eq 2 5 9
11 bad 10
",
        )
        .unwrap();
        let bug_req = CheckRequest::new(bug_path, ModelFormat::Btor2, Duration::from_secs(10));
        let rb = OrbitEngine
            .check(&bug_req, &RunContext::new(bug_req.timeout))
            .unwrap();
        assert_eq!(rb.verdict, Verdict::Unsafe { depth: Some(3) });
        assert!(matches!(rb.certificate, Some(Certificate::Trace { .. })));
        assert!(rb.witness.is_some());
    }
}
