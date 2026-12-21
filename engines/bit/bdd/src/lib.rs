//! Exact symbolic ROBDD model checking engine (`informal-bdd`).
//!
//! Uses a zero-dependency pure-Rust complemented-edge ROBDD manager ([`bdd`])
//! with Burch–Clarke–Long partitioned transition clusters and early
//! quantification ([`reach`]). Excels on deep sequential reachability and
//! small-to-medium control/FSM cones (`<= 200` state bits), certifying every
//! `Safe` proof via Minato–Morreale ISOP + [`informal_bmc::certify_lemmas`]
//! and every `Unsafe` trace via [`informal_bmc::unsafe_certified_at`].

#![warn(missing_docs)]

pub mod bdd;
pub mod reach;

use informal_bmc::{
    certify_lemmas, fold_on, prepare_ctx_fold, result, unknown, unsafe_certified_at, FORMATS,
};
use informal_engine::{
    Capabilities, CheckRequest, Effort, Engine, EngineDomain, EngineKind, EngineResult, RunContext,
    Verdict,
};
use reach::{run_reachability, ReachOutcome, DEFAULT_MAX_ISOP_CUBES, DEFAULT_MAX_NODES};
use std::sync::Arc;
use std::time::Instant;

/// Maximum state-bit count routed to `informal-bdd` before handing off to
/// SAT/IC3 engines.
pub const MAX_STATE_BITS: u64 = 200;

/// Exact symbolic ROBDD reachability engine.
pub struct BddEngine {
    /// Maximum ROBDD node count allocated before aborting gracefully.
    pub max_nodes: usize,
    /// Maximum ISOP blocked cubes exported for safe invariant certification.
    pub max_isop_cubes: usize,
}

impl Default for BddEngine {
    fn default() -> Self {
        Self {
            max_nodes: std::env::var("INFORMAL_BDD_MAX_NODES")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(DEFAULT_MAX_NODES),
            max_isop_cubes: DEFAULT_MAX_ISOP_CUBES,
        }
    }
}

impl Engine for BddEngine {
    fn name(&self) -> &str {
        "informal-bdd"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            formats: FORMATS.to_vec(),
            proves: true,
            finds_bugs: true,
            liveness: true,
            lemma_export: true,
            domain: EngineDomain::BitLevel,
            kind: EngineKind::Bdd,
            min_effort: Effort::Standard,
            max_state_bits: Some(MAX_STATE_BITS),
            certifies: true,
            ..Default::default()
        }
    }

    /// Shed BDD before IC3/k-induction under memory pressure.
    fn shed_rank(&self) -> u32 {
        4
    }

    fn check(&self, req: &CheckRequest, ctx: &RunContext) -> anyhow::Result<EngineResult> {
        let t0 = Instant::now();
        let g = match prepare_ctx_fold(req, ctx, fold_on()) {
            Ok(g) => g,
            Err(e) => return Ok(result(self.name(), unknown(e), t0)),
        };
        if g.latches.len() > MAX_STATE_BITS as usize {
            return Ok(result(
                self.name(),
                unknown(format!(
                    "model has {} state bits (BDD cap {MAX_STATE_BITS})",
                    g.latches.len()
                )),
                t0,
            ));
        }

        let max_depth = req.max_depth.map(|d| d as usize);
        match run_reachability(&g, max_depth, self.max_nodes, self.max_isop_cubes, ctx) {
            ReachOutcome::Safe(lemmas) => {
                let checked = certify_lemmas(req, &g, &lemmas, ctx);
                Ok(result(self.name(), checked, t0))
            }
            ReachOutcome::Unsafe {
                depth,
                trace,
                witness,
            } => {
                let checked = unsafe_certified_at(
                    req,
                    Verdict::Unsafe {
                        depth: Some(depth as u32),
                    },
                    ctx,
                    Some((&g, trace)),
                    g.folded.is_some(),
                );
                let mut r = result(self.name(), checked, t0);
                if matches!(r.verdict, Verdict::Unsafe { .. }) && g.folded.is_none() {
                    r.witness = Some(witness);
                }
                Ok(r)
            }
            ReachOutcome::Aborted(reason) => Ok(result(self.name(), unknown(reason), t0)),
        }
    }
}

/// The in-house BDD engine fleet.
pub fn engines() -> Vec<Arc<dyn Engine>> {
    vec![Arc::new(BddEngine::default())]
}

#[cfg(test)]
mod tests {
    use super::*;
    use informal_engine::{Certificate, ModelFormat};
    use std::time::Duration;

    fn run_btor2(tag: &str, text: &str) -> EngineResult {
        let dir = std::env::temp_dir().join(format!("informal-bdd-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("m.btor2");
        std::fs::write(&path, text).unwrap();
        let req = CheckRequest::new(path, ModelFormat::Btor2, Duration::from_secs(15));
        BddEngine::default()
            .check(&req, &RunContext::new(req.timeout))
            .unwrap()
    }

    #[test]
    fn bdd_solves_deep_counter_bug_and_certifies_safe_invariants() {
        if informal_sat::Cadical::signature().is_none() {
            return;
        }
        // 1. Deep 10-bit counter bug at depth 500 (exact minimum depth!).
        let deep_bug = "\
1 sort bitvec 10
2 sort bitvec 1
3 zero 1
4 one 1
5 state 1 cnt
6 init 1 5 3
7 add 1 5 4
8 next 1 5 7
9 constd 1 500
10 eq 2 5 9
11 bad 10
";
        let r_bug = run_btor2("deep-500", deep_bug);
        assert_eq!(r_bug.verdict, Verdict::Unsafe { depth: Some(500) });
        assert!(matches!(
            r_bug.certificate,
            Some(Certificate::Trace { ref inputs, .. }) if inputs.len() == 501
        ));
        // `cnt[0]` toggles every cycle so `prepare_ctx_fold` folds it; folded models
        // must not attach a half-depth (`depth 250`) witness.
        assert!(r_bug.witness.is_none());

        // 1b. Unfolded enabled counter (input `en` prevents folding): emits an exact `depth 50` witness.
        let unfolded_bug = "\
1 sort bitvec 8
2 sort bitvec 1
3 zero 1
4 one 1
5 input 2 en
6 state 1 cnt
7 init 1 6 3
8 add 1 6 4
9 ite 1 5 8 6
10 next 1 6 9
11 constd 1 50
12 eq 2 6 11
13 bad 12
";
        let r_unfolded = run_btor2("unfolded-50", unfolded_bug);
        assert_eq!(r_unfolded.verdict, Verdict::Unsafe { depth: Some(50) });
        assert!(matches!(
            r_unfolded.certificate,
            Some(Certificate::Trace { ref inputs, .. }) if inputs.len() == 51
        ));
        assert!(r_unfolded
            .witness
            .as_deref()
            .is_some_and(|w| w.contains("\ndepth 50\n")));

        // 2. Safe 10-bit wrapping counter (0..=600, bad == 700): certified ISOP invariant!
        let safe_wrap = "\
1 sort bitvec 10
2 sort bitvec 1
3 zero 1
4 one 1
5 constd 1 600
6 state 1 cnt
7 init 1 6 3
8 eq 2 6 5
9 add 1 6 4
10 ite 1 8 3 9
11 next 1 6 10
12 constd 1 700
13 eq 2 6 12
14 bad 13
";
        let r_safe = run_btor2("safe-wrap-10", safe_wrap);
        assert_eq!(r_safe.verdict, Verdict::Safe);
        assert!(matches!(
            r_safe.certificate,
            Some(Certificate::Invariant { .. })
        ));

        // 3. 16-bit one-hot ring FSM: invariant is popcount == 1 (bad: bit 0 & bit 8).
        let one_hot_16 = "\
1 sort bitvec 16
2 sort bitvec 1
3 one 1
4 state 1 ring
5 init 1 4 3
6 slice 2 4 15 15
7 sort bitvec 15
8 slice 7 4 14 0
9 concat 1 8 6
10 next 1 4 9
11 slice 2 4 0 0
12 slice 2 4 8 8
13 and 2 11 12
14 bad 13
";
        let r_oh = run_btor2("onehot-16", one_hot_16);
        assert_eq!(r_oh.verdict, Verdict::Safe);
        assert!(matches!(
            r_oh.certificate,
            Some(Certificate::Invariant { .. })
        ));

        // 4. Constrained model with input constraint.
        let constrained = "\
1 sort bitvec 3
2 sort bitvec 1
3 zero 1
4 one 1
5 state 1 cnt
6 init 1 5 3
7 input 2 en
8 not 2 7
9 constraint 8
10 add 1 5 4
11 ite 1 7 10 5
12 next 1 5 11
13 constd 1 4
14 eq 2 5 13
15 bad 14
";
        let r_con = run_btor2("constrained", constrained);
        assert_eq!(r_con.verdict, Verdict::Safe);
        assert!(matches!(
            r_con.certificate,
            Some(Certificate::Invariant { .. })
        ));
    }

    #[test]
    fn bdd_honors_cancel_token_under_one_second() {
        let dir = std::env::temp_dir().join(format!("informal-bdd-cancel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("hard.btor2");
        std::fs::write(
            &path,
            "\
1 sort bitvec 24
2 sort bitvec 1
3 zero 1
4 one 1
5 state 1 cnt
6 init 1 5 3
7 add 1 5 4
8 next 1 5 7
9 ones 1
10 eq 2 5 9
11 bad 10
",
        )
        .unwrap();
        let req = CheckRequest::new(path, ModelFormat::Btor2, Duration::from_secs(30));
        let ctx = RunContext::new(req.timeout);
        let cancel = ctx.cancel.clone();
        let (t_cancel, res) = std::thread::scope(|s| {
            let h = s.spawn(move || {
                std::thread::sleep(Duration::from_millis(50));
                let at = Instant::now();
                cancel.cancel();
                at
            });
            let r = BddEngine::default().check(&req, &ctx).unwrap();
            (h.join().unwrap(), r)
        });
        let latency = Instant::now().saturating_duration_since(t_cancel);
        assert!(!res.verdict.is_definitive(), "{res:?}");
        assert!(latency < Duration::from_secs(1), "latency={latency:?}");
    }

    #[test]
    fn bdd_frame0_shared_input_init_expr_and_folded_witness() {
        if informal_sat::Cadical::signature().is_none() {
            return;
        }
        // 1. Frame-0 shared input between `Init::Expr` and `constraint`:
        //    `init s = i; constraint !i; next s = s; bad s` is Safe (never decoupled).
        let shared_init_constraint = "\
1 sort bitvec 1
2 input 1 i
3 state 1 s
4 init 1 3 2
5 next 1 3 3
6 not 1 2
7 constraint 6
8 bad 3
";
        let r_safe = run_btor2("frame0-shared-init-c", shared_init_constraint);
        assert_eq!(r_safe.verdict, Verdict::Safe);
        assert!(matches!(
            r_safe.certificate,
            Some(Certificate::Invariant { .. })
        ));

        // 2. Frame-0 shared input between `Init::Expr` and `next` at depth 0 -> depth 1:
        //    `init s1 = i; init s2 = 0; init step = 0; next s1 = s1; next s2 = step ? s2 : i;
        //     next step = 1; bad = step & (s1 ^ s2)` is reachable-safe (no spurious CEX at depth 1).
        let shared_init_next = "\
1 sort bitvec 1
2 zero 1
3 one 1
4 input 1 i
5 state 1 s1
6 init 1 5 4
7 next 1 5 5
8 state 1 s2
9 init 1 8 2
10 state 1 step
11 init 1 10 2
12 next 1 10 3
13 ite 1 10 8 4
14 next 1 8 13
15 xor 1 5 8
16 and 1 10 15
17 bad 16
";
        let dir = std::env::temp_dir().join(format!(
            "informal-bdd-frame0-shared-next-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("m.btor2");
        std::fs::write(&path, shared_init_next).unwrap();
        let req = CheckRequest::new(path, ModelFormat::Btor2, Duration::from_secs(15));
        let ctx = RunContext::new(req.timeout);
        let g = prepare_ctx_fold(&req, &ctx, false).unwrap();
        assert!(matches!(
            run_reachability(&g, None, DEFAULT_MAX_NODES, DEFAULT_MAX_ISOP_CUBES, &ctx),
            ReachOutcome::Safe(_)
        ));

        // 3. Clock-folded unsafe model: `clk` toggles every cycle, 3-bit counter increments on
        //    `clk == 1`, `bad = (cnt == 2)` hits at unfolded depth 4 (folded depth 2).
        //    `BddEngine` must report unfolded depth 4, a certified trace, and NO half-depth witness.
        let folded_bug = "\
1 sort bitvec 1
2 sort bitvec 3
3 zero 1
4 zero 2
5 one 2
6 state 1 clk
7 init 1 6 3
8 not 1 6
9 next 1 6 8
10 state 2 cnt
11 init 2 10 4
12 add 2 10 5
13 ite 2 6 12 10
14 next 2 10 13
15 constd 2 2
16 eq 1 10 15
17 bad 16
";
        let fdir =
            std::env::temp_dir().join(format!("informal-bdd-folded-bug-{}", std::process::id()));
        std::fs::create_dir_all(&fdir).unwrap();
        let fpath = fdir.join("m.btor2");
        std::fs::write(&fpath, folded_bug).unwrap();
        let freq = CheckRequest::new(fpath, ModelFormat::Btor2, Duration::from_secs(15));
        let fctx = RunContext::new(freq.timeout);
        let prepared = prepare_ctx_fold(&freq, &fctx, true).unwrap();
        assert!(
            prepared.folded.is_some(),
            "test model must trigger clock folding"
        );
        let r_folded = BddEngine::default().check(&freq, &fctx).unwrap();
        assert_eq!(r_folded.verdict, Verdict::Unsafe { depth: Some(4) });
        assert!(matches!(
            r_folded.certificate,
            Some(Certificate::Trace { ref inputs, .. }) if inputs.len() == 5
        ));
        assert!(
            r_folded.witness.is_none(),
            "folded model must not attach a half-depth witness: {:?}",
            r_folded.witness
        );
    }

    #[test]
    fn bdd_detects_depth1_and_depth2_cex_with_input_dependent_init_expr() {
        if informal_sat::Cadical::signature().is_none() {
            return;
        }
        // Depth-1 case: `init s = i; next s = s; bad = s & !i`.
        // At depth 0, `s == i` forbids `s & !i`; at depth 1, fresh `i_1 = 0`
        // with `s_1 = 1` hits `bad` even though `s = 1` was already in `r0`.
        let depth1_bug = "\
1 sort bitvec 1
2 input 1 i
3 state 1 s
4 init 1 3 2
5 next 1 3 3
6 not 1 2
7 and 1 3 6
8 bad 7
";
        let r1 = run_btor2("init-expr-d1", depth1_bug);
        assert_eq!(r1.verdict, Verdict::Unsafe { depth: Some(1) });
        assert!(matches!(r1.certificate, Some(Certificate::Trace { .. })));

        // Depth-2 case: 2-bit state `s` with `init s = {0, i}` (`r0 = {0, 1}`),
        // transitions `0 -> 2`, `1 -> 2`, `2 -> 1`, `3 -> 0`, and
        // `bad = (s == 1) & !i`. Safe at depth 0 (`s=1 => i=1`) and depth 1
        // (`s=2`), then hits `s=1` with `i=0` at depth 2!
        let depth2_bug = "\
1 sort bitvec 2
2 sort bitvec 1
3 zero 2
4 input 2 i
5 concat 1 3 4
6 state 1 s
7 init 1 6 5
8 constd 1 0
9 constd 1 1
10 constd 1 2
11 eq 2 6 10
12 ite 1 11 9 10
13 next 1 6 12
14 eq 2 6 9
15 not 2 4
16 and 2 14 15
17 bad 16
";
        let r2 = run_btor2("init-expr-d2", depth2_bug);
        assert_eq!(r2.verdict, Verdict::Unsafe { depth: Some(2) });
        assert!(matches!(r2.certificate, Some(Certificate::Trace { .. })));
    }
}
