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

use crate::session::{drop_assumptions, only_target, target_name, Kind, Session, Status};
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
    let (mut seen, mut states, mut inputs) = (HashSet::new(), Vec::new(), Vec::new());
    while let Some(id) = todo.pop() {
        if !seen.insert(id) {
            continue;
        }
        let Some(l) = m.line(id) else { continue };
        let push_sym = |dst: &mut Vec<String>, sym: &Option<String>| {
            if let Some(s) = sym.as_deref() {
                if !s.starts_with("informal_") && !dst.iter().any(|x| x == s) {
                    dst.push(s.to_string());
                }
            }
        };
        match l.op {
            Op::State => {
                push_sym(&mut states, &l.symbol);
                todo.extend(state_deps.get(&id).into_iter().flatten().copied());
            }
            Op::Input => push_sym(&mut inputs, &l.symbol),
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
    if var(l) == 0 || (allow_ok && (l | 1 == certify::OK | 1)) {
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
    if let Some(mapped) = remap_latch_lit(l, latch_map, allow_ok) {
        return Some(mapped);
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
    let remapped_aux = aux_ands
        .iter()
        .enumerate()
        .map(|(k, &(a, b))| {
            Some((
                remap_circuit_lit(a, orig_base, trial_base, k, latch_map, allow_ok)?,
                remap_circuit_lit(b, orig_base, trial_base, k, latch_map, allow_ok)?,
            ))
        })
        .collect::<Option<Vec<_>>>()?;
    let remapped_clauses = clauses
        .iter()
        .map(|cl| {
            cl.iter()
                .map(|&l| {
                    remap_circuit_lit(
                        l,
                        orig_base,
                        trial_base,
                        aux_ands.len(),
                        latch_map,
                        allow_ok,
                    )
                })
                .collect::<Option<Vec<_>>>()
        })
        .collect::<Option<Vec<_>>>()?;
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
        }
        | Certificate::TwoStepKInduction {
            k,
            clauses,
            simple_path,
        } => {
            let folded = matches!(cert, Certificate::TwoStepKInduction { .. });
            let cap = if folded { 16 } else { 32 };
            if *k == 0 || *k > cap {
                return Err("k-induction depth out of fast-replay range".into());
            }
            let inv = remap_clauses(clauses, &latch_map, folded)
                .ok_or_else(|| "k-induction invariant remap failed".to_string())?;
            let res = if folded {
                certify::check_kind_folded_paths(
                    trial_aig,
                    &inv,
                    *simple_path,
                    *k as usize,
                    &new_sat,
                    &stop_fn,
                )
            } else {
                certify::check_kind_paths(
                    trial_aig,
                    &inv,
                    *simple_path,
                    *k as usize,
                    &new_sat,
                    &stop_fn,
                )
            };
            res.map(|_| ())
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

/// Mutable state shared across Tier 1 (certificate replay) and Tier 2
/// (scheduled portfolio) assumption-deletion checks.
struct DropChecker<'a> {
    s: &'a Session,
    isolated: &'a str,
    active_cert: Option<Certificate>,
    active_aig: Option<Aig>,
    active_engines: Vec<Arc<dyn Engine>>,
    winner_engine: Option<String>,
    trial_timeout: Duration,
    replay_timeout: Duration,
}

impl DropChecker<'_> {
    /// Returns `true` iff the isolated model remains formally `Safe` after
    /// dropping every assumption symbol in `trial_drop`.
    fn verify_drop(&mut self, trial_drop: &[String]) -> bool {
        if self.s.stop.load(Ordering::SeqCst) {
            return false;
        }
        let reduced_btor = drop_assumptions(self.isolated, trial_drop);
        let mut trial_aig_cache: Option<Aig> = None;

        // Tier 1: Millisecond certificate replay on the reduced AIG.
        if let (Some(cert), Some(orig_aig)) = (self.active_cert.as_ref(), self.active_aig.as_ref())
        {
            if let Ok(trial_m) = informal_ir::parse(&reduced_btor) {
                if let Ok(trial_aig) = informal_aig::btor::from_btor2(&trial_m) {
                    if try_replay_certificate(
                        cert,
                        orig_aig,
                        &trial_aig,
                        self.replay_timeout,
                        &self.s.stop,
                    )
                    .is_ok()
                    {
                        return true;
                    }
                    trial_aig_cache = Some(trial_aig);
                }
            }
        }

        // Tier 2: Scheduled portfolio fallback prioritizing the original winner.
        if self.active_engines.is_empty() || self.s.stop.load(Ordering::SeqCst) {
            return false;
        }
        let seq = PC_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = self
            .s
            .workdir
            .join(format!("pcore_{}_{seq}.btor2", std::process::id()));
        if std::fs::write(&path, &reduced_btor).is_err() {
            return false;
        }
        let mut plan = informal_engine::selector::plan_for_model(
            &self.active_engines,
            &path,
            ModelFormat::Btor2,
            !self.s.engine_filter.is_empty(),
            self.s.effort,
            self.trial_timeout,
        );
        prioritize_winner(
            &mut plan.schedule,
            &self.active_engines,
            self.winner_engine.as_deref(),
        );
        let req = CheckRequest {
            model: path.clone(),
            format: ModelFormat::Btor2,
            timeout: self.trial_timeout,
            effort: self.s.effort,
            max_depth: None,
        };
        let run = portfolio::run_scheduled(
            &plan.schedule,
            &req,
            None,
            Some(self.s.stop.as_ref()),
            None,
            plan.config,
        );
        let _ = std::fs::remove_file(&path);
        if matches!(portfolio::verdict(&run), Verdict::Safe) {
            if let Some(new_cert) = run.winner.as_ref().and_then(|w| w.certificate.clone()) {
                let new_aig = trial_aig_cache.or_else(|| {
                    informal_ir::parse(&reduced_btor)
                        .ok()
                        .and_then(|tm| informal_aig::btor::from_btor2(&tm).ok())
                });
                if let Some(aig) = new_aig {
                    self.active_cert = Some(new_cert);
                    self.active_aig = Some(aig);
                }
            }
            return true;
        }
        false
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
    let self_helpers: Vec<String> = s
        .props
        .iter()
        .filter(|q| {
            q.enabled
                && q.kind == Kind::Assume
                && &q.task == task
                && q.from_assert.as_deref() == Some(check_sym.as_str())
        })
        .map(|q| target_name(&q.name))
        .collect();
    let mut isolated = only_target(&btor, &check_sym);
    if !self_helpers.is_empty() {
        isolated = drop_assumptions(&isolated, &self_helpers);
    }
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
    let mut user_constraints: Vec<(String, Vec<u32>)> = Vec::new();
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
                        if let Some((_, roots)) =
                            user_constraints.iter_mut().find(|(n, _)| n == sym)
                        {
                            roots.push(arg);
                        } else {
                            user_constraints.push((sym.to_string(), vec![arg]));
                        }
                    }
                    _ => system_constraint_roots.push(arg),
                }
            }
            _ => {}
        }
    }

    // 1. Fixpoint transitive cone from `(target + system constraints)` across user assumptions.
    let non_const = |id: u32| {
        m.line(id).is_some_and(|l| {
            !matches!(
                l.op,
                Op::Zero | Op::One | Op::Ones | Op::Const | Op::Constd | Op::Consth
            )
        })
    };
    let mut base_roots = target_roots.clone();
    base_roots.extend(&system_constraint_roots);
    let mut cone: HashSet<u32> = cone_from_roots(&m, &base_roots, &state_deps)
        .2
        .into_iter()
        .filter(|&id| non_const(id))
        .collect();

    let mut remaining: Vec<(String, Vec<u32>, HashSet<u32>)> = user_constraints
        .into_iter()
        .map(|(sym, args)| {
            let nodes = cone_from_roots(&m, &args, &state_deps)
                .2
                .into_iter()
                .filter(|&id| non_const(id))
                .collect();
            (sym, args, nodes)
        })
        .collect();
    let mut candidates: Vec<(String, Vec<u32>)> = Vec::new();
    loop {
        let mut progressed = false;
        let mut next_rem = Vec::with_capacity(remaining.len());
        for (sym, args, nodes) in remaining {
            if nodes.iter().any(|id| cone.contains(id)) {
                cone.extend(nodes);
                candidates.push((sym, args));
                progressed = true;
            } else {
                next_rem.push((sym, args, nodes));
            }
        }
        remaining = next_rem;
        if !progressed {
            break;
        }
    }

    // 2. Verify bulk drop of remaining disjoint assumptions, then greedy deletion on candidates.
    let mut unused_assumptions: Vec<String> = Vec::new();
    let mut dropped: Vec<String> = Vec::new();
    let mut needed_assumptions: Vec<String> = Vec::new();
    let mut needed_roots: Vec<u32> = Vec::new();

    if !remaining.is_empty() || !candidates.is_empty() {
        let active_cert = p.certificate.clone();
        let active_aig = active_cert
            .as_ref()
            .and_then(|_| informal_aig::btor::from_btor2(&m).ok());
        let winner_engine = match &p.status {
            Status::Proven { engine, .. } | Status::Unreachable { engine, .. }
                if !engine.is_empty() =>
            {
                Some(engine.clone())
            }
            _ => None,
        };
        let trial_timeout = s.time_limit.min(Duration::from_secs(3));
        let _ = std::fs::create_dir_all(&s.workdir);
        let mut checker = DropChecker {
            s,
            isolated: &isolated,
            active_cert,
            active_aig,
            active_engines: s.active_engines(),
            winner_engine,
            trial_timeout,
            replay_timeout: trial_timeout.min(Duration::from_secs(1)),
        };

        if !remaining.is_empty() {
            let bulk: Vec<String> = remaining.iter().map(|(sym, _, _)| sym.clone()).collect();
            if checker.verify_drop(&bulk) {
                dropped.extend(bulk.iter().cloned());
                unused_assumptions.extend(bulk);
            } else {
                candidates.extend(remaining.into_iter().map(|(sym, args, _)| (sym, args)));
            }
        }

        for (sym, args) in candidates {
            let mut trial_drop = dropped.clone();
            trial_drop.push(sym.clone());
            if checker.verify_drop(&trial_drop) {
                dropped.push(sym.clone());
                unused_assumptions.push(sym);
            } else {
                needed_assumptions.push(sym);
                needed_roots.extend(args);
            }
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
            "module pcore_dut(input logic clk, input logic a, input logic b, output logic q);\n\
             logic q_r = 1'b0;\n\
             always_ff @(posedge clk) if (a && b) q_r <= 1'b1;\n\
             assign q = q_r;\n\
             endmodule\n",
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
