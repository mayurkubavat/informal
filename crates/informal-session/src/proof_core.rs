//! Minimal proof-core & needed-assumption extraction
//! (`prove -with_proof_core`, `get_property_info -proof_core`).
//!
//! Given a `Proven` assertion (or `Unreachable` cover), identifies:
//! 1. Which named assumptions (`assume` / RTL `assume property`) are actually
//!    needed for the proof vs. redundant (`unused_assumptions`), via structural
//!    target-cone pruning followed by two-tier greedy assumption-deletion checks:
//!    - **Tier 1 (Millisecond Certificate Replay):** Remaps the winning proof
//!      [`Certificate`] by latch alignment onto the reduced Btor2 model's AIG
//!      and independently re-verifies it via `informal_bmc::certify` without
//!      launching any verification engine.
//!    - **Tier 2 (Scheduled Portfolio Fallback):** When Tier 1 is unavailable or
//!      the existing invariant relies on the dropped assumption, runs the staged
//!      portfolio (`plan_for_model` + `run_scheduled`) with the original winning
//!      engine prioritized at the front of Wave 0.
//! 2. The tight state and input support of `(target + needed_assumptions)`.

use crate::session::{drop_assumptions, only_target, Session, Status};
use informal_aig::{var, Aig, Lit};
use informal_bmc::certify;
use informal_engine::portfolio::ScheduledEngine;
use informal_engine::{
    portfolio, CancelToken, Certificate, CheckRequest, Engine, ModelFormat, RunContext, Verdict,
};
use informal_ir::Op;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

static PC_SEQ: AtomicUsize = AtomicUsize::new(0);

/// Minimal proof-core summary for a proven assertion or unreachable cover.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ProofCore {
    /// State register symbols in the tight backward support cone.
    pub states: Vec<String>,
    /// Primary input symbols in the tight backward support cone.
    pub inputs: Vec<String>,
    /// Named assumptions required to preserve the proof.
    pub needed_assumptions: Vec<String>,
    /// Named assumptions that were pruned without invalidating the proof.
    pub unused_assumptions: Vec<String>,
}

/// Computes the backward cone of `(roots)` in `m`, returning
/// `(reached_state_syms, reached_input_syms, reached_node_ids)`.
fn cone_from_roots(
    m: &informal_ir::Model,
    roots: &[u32],
    state_deps: &HashMap<u32, Vec<u32>>,
) -> (Vec<String>, Vec<String>, HashSet<u32>) {
    let mut todo: Vec<u32> = roots.to_vec();
    let mut seen: HashSet<u32> = HashSet::new();
    let mut states = Vec::new();
    let mut inputs = Vec::new();
    while let Some(id) = todo.pop() {
        if !seen.insert(id) {
            continue;
        }
        let Some(l) = m.line(id) else { continue };
        match l.op {
            Op::State => {
                if let Some(sym) = &l.symbol {
                    if !sym.starts_with("informal_") && !states.contains(sym) {
                        states.push(sym.clone());
                    }
                }
                todo.extend(state_deps.get(&id).into_iter().flatten().copied());
            }
            Op::Input => {
                if let Some(sym) = &l.symbol {
                    if !sym.starts_with("informal_") && !inputs.contains(sym) {
                        inputs.push(sym.clone());
                    }
                }
            }
            _ => todo.extend(l.args.iter().map(|a| a.unsigned_abs() as u32)),
        }
    }
    states.sort();
    inputs.sort();
    (states, inputs, seen)
}

/// Aligns latches between `orig` and `trial` by latch index and Btor2 state name,
/// returning a map from `orig` latch variable -> `trial` positive latch literal.
fn build_latch_map(orig: &Aig, trial: &Aig) -> Option<HashMap<u32, Lit>> {
    if orig.bads.is_empty()
        || orig.bads.len() != trial.bads.len()
        || orig.latches.len() != trial.latches.len()
    {
        return None;
    }
    let mut map = HashMap::with_capacity(orig.latches.len());
    for (o, t) in orig.latches.iter().zip(&trial.latches) {
        let ov = var(o.lit);
        let tv = var(t.lit);
        if orig.names.get(&ov) != trial.names.get(&tv) {
            return None;
        }
        map.insert(ov, t.lit);
    }
    Some(map)
}

fn remap_latch_lit(l: Lit, latch_map: &HashMap<u32, Lit>, allow_ok: bool) -> Option<Lit> {
    if allow_ok && (l | 1 == certify::OK | 1) {
        return Some(l);
    }
    if var(l) == 0 {
        return Some(l);
    }
    latch_map.get(&var(l)).map(|&tl| tl ^ (l & 1))
}

fn remap_clauses(
    clauses: &[Vec<u32>],
    latch_map: &HashMap<u32, Lit>,
    allow_ok: bool,
) -> Option<Vec<certify::Clause>> {
    clauses
        .iter()
        .map(|cl| {
            cl.iter()
                .map(|&l| remap_latch_lit(l, latch_map, allow_ok))
                .collect()
        })
        .collect()
}

fn remap_circuit_lit(
    l: Lit,
    orig_base: usize,
    trial_base: usize,
    aux_limit: usize,
    latch_map: &HashMap<u32, Lit>,
    allow_ok: bool,
) -> Option<Lit> {
    if allow_ok && (l | 1 == certify::OK | 1) {
        return Some(l);
    }
    if var(l) == 0 {
        return Some(l);
    }
    if let Some(&tl) = latch_map.get(&var(l)) {
        return Some(tl ^ (l & 1));
    }
    let v = var(l) as usize;
    if v >= orig_base && v < orig_base + aux_limit {
        let new_v = u32::try_from(trial_base + (v - orig_base)).ok()?;
        return Some((2 * new_v) ^ (l & 1));
    }
    None
}

fn remap_circuit(
    aux_ands: &[(u32, u32)],
    clauses: &[Vec<u32>],
    orig_base: usize,
    trial_base: usize,
    latch_map: &HashMap<u32, Lit>,
    allow_ok: bool,
) -> Option<certify::LiftedCircuit> {
    let mut remapped_aux = Vec::with_capacity(aux_ands.len());
    for (k, &(a, b)) in aux_ands.iter().enumerate() {
        let ra = remap_circuit_lit(a, orig_base, trial_base, k, latch_map, allow_ok)?;
        let rb = remap_circuit_lit(b, orig_base, trial_base, k, latch_map, allow_ok)?;
        remapped_aux.push((ra, rb));
    }
    let mut remapped_clauses = Vec::with_capacity(clauses.len());
    for cl in clauses {
        let mut out = Vec::with_capacity(cl.len());
        for &l in cl {
            out.push(remap_circuit_lit(
                l,
                orig_base,
                trial_base,
                aux_ands.len(),
                latch_map,
                allow_ok,
            )?);
        }
        remapped_clauses.push(out);
    }
    Some((remapped_aux, remapped_clauses))
}

/// Independently replays `cert` (over `orig_aig`) onto `trial_aig` via SAT
/// certification. Returns `Ok(())` only when the remapped invariant/proof is
/// formally verified on `trial_aig` with zero trust in `orig_aig`.
fn try_replay_certificate(
    cert: &Certificate,
    orig_aig: &Aig,
    trial_aig: &Aig,
    timeout: Duration,
    stop: &Arc<AtomicBool>,
) -> Result<(), String> {
    if stop.load(Ordering::SeqCst) {
        return Err("stopped".into());
    }
    let latch_map =
        build_latch_map(orig_aig, trial_aig).ok_or_else(|| "latch layout mismatch".to_string())?;
    let mut ctx = RunContext::new(timeout);
    ctx.cancel = CancelToken::from_shared(stop.clone());
    let new_sat = || informal_bmc::solver(&ctx);
    let stop_fn = || ctx.should_stop();

    match cert {
        Certificate::Invariant { clauses } => {
            let inv = remap_clauses(clauses, &latch_map, false)
                .ok_or_else(|| "invariant remap failed".to_string())?;
            certify::check(trial_aig, &inv, &new_sat)
        }
        Certificate::TwoStep { clauses } => {
            let inv = remap_clauses(clauses, &latch_map, true)
                .ok_or_else(|| "two-step invariant remap failed".to_string())?;
            certify::check_folded(trial_aig, &inv, &new_sat)
        }
        Certificate::CircuitInvariant {
            aux_ands,
            clauses,
            two_step,
        } => {
            let (aux, inv) = remap_circuit(
                aux_ands,
                clauses,
                orig_aig.nodes.len(),
                trial_aig.nodes.len(),
                &latch_map,
                *two_step,
            )
            .ok_or_else(|| "circuit invariant remap failed".to_string())?;
            if *two_step {
                certify::check_folded_circuit(trial_aig, &aux, &inv, &new_sat)
            } else {
                certify::check_circuit(trial_aig, &aux, &inv, &new_sat)
            }
        }
        Certificate::KInduction {
            k,
            clauses,
            simple_path,
        } => {
            if *k == 0 || *k > 32 {
                return Err("k-induction depth out of fast-replay range".into());
            }
            let inv = remap_clauses(clauses, &latch_map, false)
                .ok_or_else(|| "k-induction invariant remap failed".to_string())?;
            certify::check_kind_paths(
                trial_aig,
                &inv,
                *simple_path,
                *k as usize,
                &new_sat,
                &stop_fn,
            )
            .map(|_| ())
        }
        Certificate::TwoStepKInduction {
            k,
            clauses,
            simple_path,
        } => {
            if *k == 0 || *k > 16 {
                return Err("folded k-induction depth out of fast-replay range".into());
            }
            let inv = remap_clauses(clauses, &latch_map, true)
                .ok_or_else(|| "folded k-induction invariant remap failed".to_string())?;
            certify::check_kind_folded_paths(
                trial_aig,
                &inv,
                *simple_path,
                *k as usize,
                &new_sat,
                &stop_fn,
            )
            .map(|_| ())
        }
        Certificate::Trace { .. } => Err("trace certificate is not a safety proof".into()),
    }
}

/// Moves the original winning engine to the front of Wave 0 (`delay == 0`) so
/// Tier 2 assumption-deletion trials reuse the proven strategy immediately.
fn prioritize_winner(
    schedule: &mut Vec<ScheduledEngine>,
    active_engines: &[Arc<dyn Engine>],
    winner: Option<&str>,
) {
    let Some(win) = winner.filter(|w| !w.is_empty()) else {
        return;
    };
    if let Some(pos) = schedule.iter().position(|e| e.engine.name() == win) {
        let mut entry = schedule.remove(pos);
        entry.delay = Duration::ZERO;
        entry.time_cap = None;
        schedule.insert(0, entry);
    } else if let Some(eng) = active_engines
        .iter()
        .find(|e| e.name() == win && e.capabilities().formats.contains(&ModelFormat::Btor2))
    {
        schedule.insert(0, ScheduledEngine::immediate(eng.clone()));
    }
}

/// Computes the minimal [`ProofCore`] (needed/unused assumptions and tight
/// state/input cone) for property `prop_idx` in session `s`.
pub fn compute_proof_core(s: &Session, prop_idx: usize) -> Result<ProofCore, String> {
    let p = s
        .props
        .get(prop_idx)
        .ok_or_else(|| "invalid property index".to_string())?;
    let task = &p.task;
    let check_sym = s.check_name(prop_idx);
    let btor = s.task_model(task)?;
    let isolated = only_target(&btor, &check_sym);
    let m = informal_ir::parse(&isolated).map_err(|e| format!("proof_core parse: {e}"))?;

    let mut state_deps: HashMap<u32, Vec<u32>> = HashMap::new();
    for l in m.lines().filter(|l| matches!(l.op, Op::Next | Op::Init)) {
        if let [st, rest @ ..] = l.args.as_slice() {
            state_deps
                .entry(st.unsigned_abs() as u32)
                .or_default()
                .extend(rest.iter().map(|a| a.unsigned_abs() as u32));
        }
    }

    let mut target_roots: Vec<u32> = Vec::new();
    let mut user_constraints: Vec<(String, u32)> = Vec::new();
    let mut system_constraint_roots: Vec<u32> = Vec::new();

    for l in m.lines() {
        match l.op {
            Op::Bad | Op::Justice => {
                target_roots.extend(l.args.iter().map(|a| a.unsigned_abs() as u32));
            }
            Op::Constraint | Op::Fair => {
                let arg = l.args.first().map(|a| a.unsigned_abs() as u32).unwrap_or(0);
                match l.symbol.as_deref() {
                    Some(sym) if !sym.starts_with("informal_") => {
                        if !user_constraints.iter().any(|(n, _)| n == sym) {
                            user_constraints.push((sym.to_string(), arg));
                        }
                    }
                    _ => system_constraint_roots.push(arg),
                }
            }
            _ => {}
        }
    }

    // 1. Target + system (reset/clock) cone without user assumptions.
    let mut base_roots = target_roots.clone();
    base_roots.extend(&system_constraint_roots);
    let (_, _, target_cone_nodes) = cone_from_roots(&m, &base_roots, &state_deps);

    let mut unused_assumptions: Vec<String> = Vec::new();
    let mut candidates: Vec<(String, u32)> = Vec::new();
    for (sym, arg) in user_constraints {
        let (_, _, assump_nodes) = cone_from_roots(&m, &[arg], &state_deps);
        let intersects = assump_nodes.iter().any(|id| target_cone_nodes.contains(id));
        if !intersects {
            unused_assumptions.push(sym);
        } else {
            candidates.push((sym, arg));
        }
    }

    // 2. Two-tier greedy deletion check on intersecting user assumptions.
    let mut dropped: Vec<String> = unused_assumptions.clone();
    let mut needed_assumptions: Vec<String> = Vec::new();
    let mut needed_roots: Vec<u32> = Vec::new();

    if !candidates.is_empty() {
        let mut active_cert: Option<Certificate> = p.certificate.clone();
        let mut active_aig: Option<Aig> = if active_cert.is_some() {
            informal_aig::btor::from_btor2(&m).ok()
        } else {
            None
        };
        let active_engines = s.active_engines();
        let winner_engine: Option<String> = match &p.status {
            Status::Proven { engine, .. } | Status::Unreachable { engine, .. }
                if !engine.is_empty() =>
            {
                Some(engine.clone())
            }
            _ => None,
        };
        let trial_timeout = s.time_limit.min(Duration::from_secs(3));
        let replay_timeout = trial_timeout.min(Duration::from_secs(1));
        let _ = std::fs::create_dir_all(&s.workdir);

        for (sym, arg) in candidates {
            if s.stop.load(Ordering::SeqCst) {
                needed_assumptions.push(sym);
                needed_roots.push(arg);
                continue;
            }
            let mut trial_drop = dropped.clone();
            trial_drop.push(sym.clone());
            let reduced_btor = drop_assumptions(&isolated, &trial_drop);
            let mut trial_aig_cache: Option<Aig> = None;

            // Tier 1: Millisecond certificate replay on the reduced AIG.
            if let (Some(cert), Some(orig_aig)) = (active_cert.as_ref(), active_aig.as_ref()) {
                if let Ok(trial_m) = informal_ir::parse(&reduced_btor) {
                    if let Ok(trial_aig) = informal_aig::btor::from_btor2(&trial_m) {
                        if try_replay_certificate(
                            cert,
                            orig_aig,
                            &trial_aig,
                            replay_timeout,
                            &s.stop,
                        )
                        .is_ok()
                        {
                            dropped.push(sym.clone());
                            unused_assumptions.push(sym);
                            continue;
                        }
                        trial_aig_cache = Some(trial_aig);
                    }
                }
            }

            // Tier 2: Scheduled portfolio fallback prioritizing the original winner.
            if !active_engines.is_empty() && !s.stop.load(Ordering::SeqCst) {
                let seq = PC_SEQ.fetch_add(1, Ordering::Relaxed);
                let path = s
                    .workdir
                    .join(format!("pcore_{}_{seq}.btor2", std::process::id()));
                if std::fs::write(&path, &reduced_btor).is_ok() {
                    let mut plan = informal_engine::selector::plan_for_model(
                        &active_engines,
                        &path,
                        ModelFormat::Btor2,
                        !s.engine_filter.is_empty(),
                        s.effort,
                        trial_timeout,
                    );
                    prioritize_winner(
                        &mut plan.schedule,
                        &active_engines,
                        winner_engine.as_deref(),
                    );
                    let req = CheckRequest {
                        model: path.clone(),
                        format: ModelFormat::Btor2,
                        timeout: trial_timeout,
                        effort: s.effort,
                        max_depth: None,
                    };
                    let run = portfolio::run_scheduled(
                        &plan.schedule,
                        &req,
                        None,
                        Some(s.stop.as_ref()),
                        None,
                        plan.config,
                    );
                    let _ = std::fs::remove_file(&path);
                    if matches!(portfolio::verdict(&run), Verdict::Safe) {
                        if let Some(new_cert) =
                            run.winner.as_ref().and_then(|w| w.certificate.clone())
                        {
                            let new_aig = trial_aig_cache.or_else(|| {
                                informal_ir::parse(&reduced_btor)
                                    .ok()
                                    .and_then(|tm| informal_aig::btor::from_btor2(&tm).ok())
                            });
                            if let Some(aig) = new_aig {
                                active_cert = Some(new_cert);
                                active_aig = Some(aig);
                            }
                        }
                        dropped.push(sym.clone());
                        unused_assumptions.push(sym);
                        continue;
                    }
                }
            }
            needed_assumptions.push(sym);
            needed_roots.push(arg);
        }
    }

    // 3. Tight cone of `(target + system constraints + needed assumptions)`.
    base_roots.extend(needed_roots);
    let (states, inputs, _) = cone_from_roots(&m, &base_roots, &state_deps);

    let top_prefix = s
        .design
        .top
        .as_deref()
        .map(|t| format!("{t}."))
        .unwrap_or_default();
    let clocks: HashSet<String> = s
        .clocks
        .iter()
        .flat_map(|c| [c.signal.clone(), format!("{top_prefix}{}", c.signal)])
        .collect();
    let states = states
        .into_iter()
        .filter(|st| {
            !st.contains("._sva_")
                && !st.contains("._past_")
                && !st.contains("._was_")
                && !st.contains("._clk_")
        })
        .collect();
    let inputs = inputs.into_iter().filter(|i| !clocks.contains(i)).collect();

    Ok(ProofCore {
        states,
        inputs,
        needed_assumptions,
        unused_assumptions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{Clock, Kind, EMBEDDED};
    use informal_engine::{Capabilities, EngineResult};

    fn make_session_without_engines(tag: &str) -> (Session, usize, std::path::PathBuf) {
        let seq = PC_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("informal-pcore-{tag}-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sv = dir.join("dut.sv");
        std::fs::write(
            &sv,
            "\
module pcore_dut(
    input  logic clk,
    input  logic a,
    input  logic b,
    output logic q
);
    logic q_r = 1'b0;
    always_ff @(posedge clk) begin
        if (a && b)
            q_r <= 1'b1;
    end
    assign q = q_r;
endmodule
",
        )
        .unwrap();

        let mut s = Session::new(Vec::new(), dir.join("work"));
        s.design.files.push(sv);
        s.clocks.push(Clock {
            signal: "clk".into(),
            edge: "posedge",
            factor: 1,
            phase: 0,
        });
        s.elaborate(Some("pcore_dut".into())).unwrap();
        s.add_property(Kind::Assume, Some("m_no_a".into()), "!a")
            .unwrap();
        s.add_property(Kind::Assume, Some("m_redundant_b".into()), "b")
            .unwrap();
        s.add_property(Kind::Assert, Some("a_q_zero".into()), "q == 1'b0")
            .unwrap();

        let prop_idx = s
            .props
            .iter()
            .position(|p| p.name == "a_q_zero")
            .expect("a_q_zero present");
        let btor = s.task_model(EMBEDDED).unwrap();
        let isolated = only_target(&btor, &s.check_name(prop_idx));
        let orig_aig =
            informal_aig::btor::from_btor2(&informal_ir::parse(&isolated).unwrap()).unwrap();
        let q_latch = orig_aig
            .latches
            .iter()
            .find(|l| {
                orig_aig
                    .names
                    .get(&var(l.lit))
                    .is_some_and(|n| n.ends_with("q_r"))
            })
            .expect("q_r latch in AIG");

        s.props[prop_idx].status = Status::Proven {
            engine: "informal-ic3".into(),
            ms: 1,
        };
        s.props[prop_idx].certificate = Some(Certificate::Invariant {
            clauses: vec![vec![informal_aig::neg(q_latch.lit)]],
        });
        (s, prop_idx, dir)
    }

    #[test]
    fn certificate_replay_prunes_redundant_assumption_without_engines_and_keeps_needed() {
        let (mut s, prop_idx, dir) = make_session_without_engines("fast-replay");
        assert!(
            s.engines.is_empty(),
            "Tier 1 replay must succeed with zero engines"
        );

        // Sanity check: both assumptions structurally intersect the target cone, so
        // without a certificate and with zero engines neither can be pruned.
        let saved_cert = s.props[prop_idx].certificate.take();
        let pc_no_cert = compute_proof_core(&s, prop_idx).unwrap();
        assert!(
            pc_no_cert
                .needed_assumptions
                .iter()
                .any(|a| a == "m_redundant_b")
                && pc_no_cert.needed_assumptions.iter().any(|a| a == "m_no_a"),
            "both assumptions must structurally intersect the target cone: {pc_no_cert:?}"
        );

        // With the certificate present, Tier 1 SAT replay prunes `m_redundant_b`
        // in milliseconds with zero engines while keeping genuinely needed `m_no_a`.
        s.props[prop_idx].certificate = saved_cert;
        let pc = compute_proof_core(&s, prop_idx).unwrap();
        assert!(
            pc.unused_assumptions.iter().any(|a| a == "m_redundant_b"),
            "expected m_redundant_b pruned via certificate replay, got {pc:?}"
        );
        assert!(
            pc.needed_assumptions.iter().any(|a| a == "m_no_a"),
            "soundness: genuinely needed assumption m_no_a must NOT be pruned, got {pc:?}"
        );
        assert!(
            !pc.unused_assumptions.iter().any(|a| a == "m_no_a"),
            "soundness: m_no_a must never appear in unused_assumptions, got {pc:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn circuit_invariant_replay_remaps_aux_ands_and_preserves_soundness() {
        let (mut s, prop_idx, dir) = make_session_without_engines("circuit-replay");
        let btor = s.task_model(EMBEDDED).unwrap();
        let isolated = only_target(&btor, &s.check_name(prop_idx));
        let orig_aig =
            informal_aig::btor::from_btor2(&informal_ir::parse(&isolated).unwrap()).unwrap();
        let q_latch = orig_aig
            .latches
            .iter()
            .find(|l| {
                orig_aig
                    .names
                    .get(&var(l.lit))
                    .is_some_and(|n| n.ends_with("q_r"))
            })
            .expect("q_r latch in AIG");
        // Define virtual aux_and[0] = (q_r & q_r) at node index `orig_aig.nodes.len()`,
        // and assert clause `[!aux_and[0]]` (equivalent to `!q_r`).
        let aux_lit = 2 * orig_aig.nodes.len() as u32;
        s.props[prop_idx].certificate = Some(Certificate::CircuitInvariant {
            aux_ands: vec![(q_latch.lit, q_latch.lit)],
            clauses: vec![vec![informal_aig::neg(aux_lit)]],
            two_step: false,
        });

        let pc = compute_proof_core(&s, prop_idx).unwrap();
        assert!(
            pc.unused_assumptions.iter().any(|a| a == "m_redundant_b"),
            "circuit certificate replay should prune m_redundant_b: {pc:?}"
        );
        assert!(
            pc.needed_assumptions.iter().any(|a| a == "m_no_a"),
            "circuit certificate replay must keep needed m_no_a: {pc:?}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prioritize_winner_places_original_winner_at_wave0_front() {
        struct Stub(&'static str);
        impl Engine for Stub {
            fn name(&self) -> &str {
                self.0
            }
            fn capabilities(&self) -> Capabilities {
                Capabilities {
                    formats: vec![ModelFormat::Btor2],
                    ..Capabilities::default()
                }
            }
            fn check(
                &self,
                _req: &CheckRequest,
                _ctx: &RunContext,
            ) -> anyhow::Result<EngineResult> {
                Ok(EngineResult {
                    engine: self.0.into(),
                    verdict: Verdict::Unknown {
                        reason: "stub".into(),
                    },
                    wall_ms: 0,
                    witness: None,
                    certificate: None,
                })
            }
        }
        let e1: Arc<dyn Engine> = Arc::new(Stub("bmc"));
        let e2: Arc<dyn Engine> = Arc::new(Stub("ic3"));
        let e3: Arc<dyn Engine> = Arc::new(Stub("kind"));
        let active = vec![e1.clone(), e2.clone(), e3.clone()];
        let mut sched = vec![
            ScheduledEngine::immediate(e1),
            ScheduledEngine::delayed(e2, Duration::from_secs(2)),
        ];

        // Winner already in schedule with a delay -> moved to index 0 with delay 0.
        prioritize_winner(&mut sched, &active, Some("ic3"));
        assert_eq!(sched[0].engine.name(), "ic3");
        assert_eq!(sched[0].delay, Duration::ZERO);

        // Winner not in schedule yet, present in active -> inserted at index 0 with delay 0.
        prioritize_winner(&mut sched, &active, Some("kind"));
        assert_eq!(sched[0].engine.name(), "kind");
        assert_eq!(sched[0].delay, Duration::ZERO);
    }
}
