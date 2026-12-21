//! k-Induction (`informal-kind`) and IC3-strengthened k-induction (`informal-kind-ic3`).

use crate::hub::{seed_from_hub, HubBridge};
use crate::prep::{fold_on, prepare_ctx_fold, result, solver, unknown, Checked, Prepared, FORMATS};
use crate::unroll::Unroll;
use crate::verify::{certified, kind_certified, kind_unsafe, unsafe_certified_at, PreparedTrace};
use crate::{ic3, invariant};
use informal_engine::{
    Capabilities, CheckRequest, Effort, Engine, EngineDomain, EngineKind, EngineResult, Progress,
    RunContext, Verdict,
};
use informal_sat::Answer;
use std::time::{Duration, Instant};

/// k-induction with lazy simple-path constraints: alongside BMC, checks
/// whether k consecutive good states always lead to a good state. When the
/// step finds a path that repeats a state, only that pair is constrained
/// to differ and the step is retried (lazy, as the round-2 research
/// recommends). Sound, and complete for finite-state systems.
pub struct KInduction {
    /// Optional maximum induction depth `k`.
    pub max_depth: Option<usize>,
}

impl Engine for KInduction {
    fn name(&self) -> &str {
        "informal-kind"
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            formats: FORMATS.to_vec(),
            proves: true,
            finds_bugs: true,
            liveness: true,
            lemma_import: true,
            domain: EngineDomain::BitLevel,
            kind: EngineKind::KInduction,
            min_effort: Effort::Low,
            certifies: true,
            ..Default::default()
        }
    }
    fn shed_rank(&self) -> u32 {
        2
    }
    fn check(&self, req: &CheckRequest, ctx: &RunContext) -> anyhow::Result<EngineResult> {
        let t0 = Instant::now();
        let g = match prepare_ctx_fold(req, ctx, fold_on()) {
            Ok(g) => g,
            Err(e) => return Ok(result(self.name(), unknown(e), t0)),
        };
        let (hub, initial_inv) = seed_from_hub(&g, ctx, self.name());
        let (v, k, tr, inv) = kind(&g, ctx, self.name(), self.max_depth, initial_inv, hub);
        let v = kind_certified(req, &g, (v, k), &inv, ctx);
        Ok(result(self.name(), kind_unsafe(req, &g, v, ctx, tr), t0))
    }
}

/// The k-induction loop of [`KInduction`]; `invariants` (cubes whose
/// negation holds in every reachable state) strengthen every step frame,
/// augmented live with Houdini-verified standing invariants from `hub`.
pub(crate) fn kind(
    g: &Prepared,
    ctx: &RunContext,
    name: &str,
    max_depth: Option<usize>,
    mut invariants: Vec<ic3::Cube>,
    mut hub: Option<HubBridge>,
) -> (
    Verdict,
    Option<usize>,
    Option<PreparedTrace>,
    Vec<ic3::Cube>,
) {
    let mut base = Unroll::new(g, solver(ctx), false);
    let mut step = Unroll::new(g, solver(ctx), true);
    let mut k = 0;
    let mut proved_at = None;
    let mut trace = None;
    let v = 'outer: loop {
        if ctx.should_stop() {
            break unknown(ctx.stop_reason());
        }
        if max_depth.is_some_and(|m| k > m) {
            break unknown(format!("bound {} reached", k - 1));
        }
        // Base: no counterexample of length k.
        if base.add_frame_until(true, &|| ctx.should_stop()).is_none() {
            break unknown(ctx.stop_reason());
        }
        let bad = base.bad(k);
        if ctx.should_stop() {
            break unknown(ctx.stop_reason());
        }
        match base.sat.solve(&[bad]) {
            Answer::Sat => {
                trace = Some(PreparedTrace::from_unroll(g, &base, k));
                break Verdict::Unsafe {
                    depth: Some(k as u32),
                };
            }
            Answer::Unsat => base.sat.add_clause(&[-bad]),
            Answer::Unknown => break unknown(ctx.stop_reason()),
        }
        // Step: good frames 0..k-1, then bad at k?
        if step.add_frame_until(true, &|| ctx.should_stop()).is_none() {
            break unknown(ctx.stop_reason());
        }
        if let Some(h) = &mut hub {
            if h.has_new_standing() {
                let added =
                    h.poll_standing_verified(g, &invariants, ctx, Duration::from_millis(50));
                for c in &added {
                    for f in 0..k {
                        step.block_cube(f, c);
                    }
                }
                invariants.extend(added);
            }
        }
        for c in &invariants {
            step.block_cube(k, c);
        }
        let bad = step.bad(k);
        // Under `require_cert`, `k = 1` simple-path is certifiable while
        // `k >= 2` is not: guard `k = 1` simple-path clauses with a temporary
        // activation literal and retire it before advancing to `k >= 2` so
        // `k >= 2` plain k-induction queries are never contaminated.
        let sp_act = (ctx.require_cert && k == 1).then(|| step.new_var());
        loop {
            if ctx.should_stop() {
                break 'outer unknown(ctx.stop_reason());
            }
            let ans = if let Some(act) = sp_act {
                step.sat.solve(&[bad, act])
            } else {
                step.sat.solve(&[bad])
            };
            match ans {
                Answer::Unsat => {
                    proved_at = Some(k);
                    break 'outer Verdict::Safe;
                }
                Answer::Unknown => break 'outer unknown(ctx.stop_reason()),
                Answer::Sat => {
                    if ctx.require_cert && k >= 2 {
                        break;
                    }
                    match step.repeated_states(k) {
                        Some((i, j)) => {
                            let ok = if let Some(act) = sp_act {
                                step.differ_guarded_until(i, j, act, &|| ctx.should_stop())
                            } else {
                                step.differ_until(i, j, &|| ctx.should_stop())
                            };
                            if !ok {
                                break 'outer unknown(ctx.stop_reason());
                            }
                        }
                        None => break,
                    }
                }
            }
        }
        if let Some(act) = sp_act {
            step.sat.add_clause(&[-act]);
        }
        step.sat.add_clause(&[-bad]);
        ctx.report(Progress {
            engine: name.into(),
            bound: Some(k as u32),
            note: String::new(),
            output: None,
        });
        k += 1;
    };
    (v, proved_at, trace, invariants)
}

/// IC3 for a share of the time, then k-induction strengthened by IC3's
/// lemmas once Houdini has cut them down to a proved invariant. IC3's
/// frames often hold most of an invariant that IC3 itself has not closed
/// yet; k-induction can finish the proof from there.
pub struct KindIc3 {
    /// Share of the time budget given to IC3 first.
    pub ic3_share: f64,
}

impl Engine for KindIc3 {
    fn name(&self) -> &str {
        "informal-kind-ic3"
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            formats: FORMATS.to_vec(),
            proves: true,
            finds_bugs: true,
            liveness: true,
            lemma_export: true,
            lemma_import: true,
            domain: EngineDomain::BitLevel,
            kind: EngineKind::Hybrid,
            min_effort: Effort::High,
            certifies: true,
            ..Default::default()
        }
    }
    fn check(&self, req: &CheckRequest, ctx: &RunContext) -> anyhow::Result<EngineResult> {
        let t0 = Instant::now();
        let g = match prepare_ctx_fold(req, ctx, fold_on()) {
            Ok(g) => g,
            Err(e) => return Ok(result(self.name(), unknown(e), t0)),
        };
        let left = ctx.deadline.saturating_duration_since(t0);
        let share = if self.ic3_share.is_finite() {
            self.ic3_share.clamp(0.0, 1.0)
        } else {
            0.5
        };
        let mut phase = ctx.clone();
        phase.deadline = t0 + left.mul_f64(share);
        let (mut hub_bridge, mut inv) = seed_from_hub(&g, ctx, self.name());
        let c = phase.clone();
        if let Some(mut ic3) = ic3::Ic3::new(&g, Box::new(move || solver(&c))) {
            ic3.assume_invariant(inv.clone());
            if let Some(h) = hub_bridge.take() {
                ic3.attach_hub(h);
            }
            // A SAFE whose certificate fails is withdrawn; k-induction
            // still gets its turn.
            let v = ic3.check(&phase);
            match certified(req, &g, &ic3, v, ctx) {
                Checked {
                    verdict: Verdict::Unknown { .. },
                    ..
                } => {}
                v => {
                    return Ok(result(
                        self.name(),
                        unsafe_certified_at(req, v, ctx, None, g.folded.is_some()),
                        t0,
                    ))
                }
            }
            hub_bridge = ic3.take_hub();
            // Houdini gets up to half of what is left.
            let mut h = ctx.clone();
            let rest = ctx.deadline.saturating_duration_since(Instant::now());
            h.deadline = Instant::now() + rest / 2;
            let mut cands = ic3.lemmas();
            cands.extend(ic3.standing_invariant());
            inv = invariant::houdini(&g, cands, || solver(&h), &h).unwrap_or(inv);
            if let Some(hub) = &hub_bridge {
                hub.publish_standing(&inv);
            }
        }
        if std::env::var_os("INFORMAL_IC3_STATS").is_some() {
            eprintln!("{}: invariant of {} clauses", self.name(), inv.len());
        }
        let (v, k, tr, inv) = kind(&g, ctx, self.name(), None, inv, hub_bridge);
        let v = kind_certified(req, &g, (v, k), &inv, ctx);
        Ok(result(self.name(), kind_unsafe(req, &g, v, ctx, tr), t0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prep::prepare_ctx_fold;
    use informal_engine::ModelFormat;

    #[test]
    fn require_cert_k1_simple_path_does_not_contaminate_k2() {
        // 3-bit state `s` (init 0; reachable safe cycle `0 -> 1 -> 2 -> 4 -> 0`
        // keeps all 3 latches non-constant and non-equivalent under `simplify`/`scorr`):
        //   `s == 5`: `inp ? 6 : 5`
        //   `s == 6`: `0` (bad unconditionally)
        //   `s == 7`: `7` (bad when `inp == 1`)
        // At `k = 1`, `7 -> 7` triggers a simple-path clause on `(0, 1)`, while
        // `5 -> 6` still witnesses SAT. At `k = 2`, every CTI (`5 -> 5 -> 6` or
        // `7 -> 7 -> 7`) repeats `state(0) == state(1)`, so a leaked `k = 1`
        // `differ(0, 1)` clause would falsely report `Safe` at `k = 2` (which
        // fails plain k-induction certification under `require_cert`).
        let btor = "\
1 sort bitvec 3
2 sort bitvec 1
3 zero 1
4 state 1 s
5 init 1 4 3
6 input 2 inp
7 constd 1 1
8 constd 1 2
9 constd 1 4
10 constd 1 5
11 constd 1 6
12 constd 1 7
13 eq 2 4 3
14 eq 2 4 7
15 eq 2 4 8
16 eq 2 4 10
17 eq 2 4 11
18 eq 2 4 12
19 ite 1 6 11 10
20 ite 1 18 12 3
21 ite 1 16 19 20
22 ite 1 15 9 21
23 ite 1 14 8 22
24 ite 1 13 7 23
25 next 1 4 24
26 and 2 18 6
27 or 2 17 26
28 bad 27
";
        let dir = std::env::temp_dir().join(format!("informal-kind-cert-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sp_leak.btor2");
        std::fs::write(&path, btor).unwrap();
        let mut req = CheckRequest::new(path, ModelFormat::Btor2, Duration::from_secs(10));
        req.effort = Effort::Low;
        let mut ctx = RunContext::new(req.timeout);
        ctx.require_cert = true;
        let p = prepare_ctx_fold(&req, &ctx, false).unwrap();
        let (v, proved_at, _, _) = kind(&p, &ctx, "test-kind", Some(2), Vec::new(), None);
        assert!(
            matches!(v, Verdict::Unknown { .. }) && proved_at.is_none(),
            "k=1 simple-path must not contaminate k=2 under require_cert: v={v:?}, k={proved_at:?}"
        );
    }
}
