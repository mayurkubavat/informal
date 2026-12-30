//! Session prove driver: per-task model lowering, portfolio execution,
//! stop/timeout bookkeeping, and post-proof vacuity, witness, and proof-core passes.

use super::backpressure::vacuity_budget;
use super::types::*;
use super::vacuity_env::has_constraints;
use crate::progress::Tracker;
use anyhow::{anyhow, bail};
#[cfg(test)]
use informal_engine::portfolio::EngineRun;
use informal_engine::{portfolio, CheckRequest, Engine, ModelFormat, Progress, Verdict};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

impl Session {
    pub(crate) fn active_engines(&self) -> Vec<Arc<dyn Engine>> {
        self.engines()
    }

    fn engines(&self) -> Vec<Arc<dyn Engine>> {
        let picked: Vec<_> = self
            .engines
            .iter()
            .filter(|e| {
                self.engine_filter.is_empty() || self.engine_filter.iter().any(|n| n == e.name())
            })
            .filter(|e| e.capabilities().formats.contains(&ModelFormat::Btor2))
            .cloned()
            .collect();
        if picked.is_empty() {
            // set_engines rejects unknown names, so this is a filter whose
            // engines cannot read Btor2: say so rather than switch quietly.
            if !self.engine_filter.is_empty() {
                self.log(&format!(
                    "none of the selected engines ({}) reads Btor2; using all engines",
                    self.engine_filter.join(", ")
                ));
            }
            return self.engines.clone();
        }
        picked
    }

    /// Names of the engines this session can run.
    pub fn engine_names(&self) -> Vec<String> {
        self.engines.iter().map(|e| e.name().to_string()).collect()
    }

    /// Prove the selected assertions and covers (the enabled ones of the
    /// current task when `which` is empty). Returns their indices.
    ///
    /// Properties are proved task by task, each task on its own model: the
    /// design with that task's assumptions and cut points (decision D20).
    ///
    /// Stop (`self.stop`) ends the run: the running property's portfolio is
    /// cancelled, and it and every property not reached yet become
    /// undetermined with reason "stopped". Elaboration and model building
    /// (svlang) are not interrupted; a Stop during them takes effect
    /// at the first engine run.
    pub fn prove(&mut self, which: &[usize]) -> anyhow::Result<Vec<usize>> {
        if self.dry_run {
            return Ok(Vec::new());
        }
        if !self.elaborated {
            self.elaborate(None)?;
        }
        self.check_reset_and_clocks().map_err(|e| anyhow!(e))?;
        let targets: Vec<usize> = if which.is_empty() {
            (0..self.props.len())
                .filter(|&i| {
                    let p = &self.props[i];
                    p.enabled && p.kind != Kind::Assume && p.task == self.current_task
                })
                .collect()
        } else {
            let mut seen = std::collections::HashSet::with_capacity(which.len());
            which
                .iter()
                .copied()
                .filter(|&i| self.props[i].kind != Kind::Assume && seen.insert(i))
                .collect()
        };
        if targets.is_empty() {
            if let Some(why) = self
                .elab
                .as_ref()
                .map(|d| &d.not_lowered)
                .filter(|w| !w.is_empty())
            {
                bail!(
                    "nothing was proved: the design cannot be modelled\n{}",
                    why.iter().take(20).cloned().collect::<Vec<_>>().join("\n")
                );
            }
        }
        // Task by task, in the order the tasks were made; the tracker's
        // slots follow that order.
        let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
        for t in self.tasks.iter().map(|t| t.name.clone()) {
            let members: Vec<usize> = targets
                .iter()
                .copied()
                .filter(|&i| self.props[i].task == t)
                .collect();
            if !members.is_empty() {
                groups.push((t, members));
            }
        }
        let targets: Vec<usize> = groups.iter().flat_map(|g| g.1.clone()).collect();
        let tracker = self.sink.clone().map(|sink| {
            Tracker::start(
                sink,
                targets
                    .iter()
                    .map(|&i| (self.props[i].name.clone(), self.props[i].kind.label())),
            )
        });
        let engines = self.engines();
        self.environment = None;
        self.frontend = "svlang".into();

        // Heartbeat for the UI while the loop runs, so elapsed times move
        // between property events.
        let batch_deadline = self.total_time_limit.map(|d| Instant::now() + d);
        let looping = AtomicBool::new(true);
        let stopped = std::thread::scope(|sc| {
            if let Some(t) = &tracker {
                let looping = &looping;
                sc.spawn(move || {
                    let mut n = 0u32;
                    while looping.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(100));
                        n += 1;
                        if n.is_multiple_of(5) && looping.load(Ordering::SeqCst) {
                            t.tick();
                        }
                    }
                });
            }
            let mut base = 0;
            let mut stopped = false;
            for (task, members) in &groups {
                if stopped || self.stop.load(Ordering::SeqCst) {
                    stopped = true;
                    self.mark_stopped(members, tracker.as_ref(), base);
                    base += members.len();
                    continue;
                }
                if batch_deadline.is_some_and(|dl| Instant::now() >= dl) {
                    self.mark_total_timeout(members, tracker.as_ref(), base);
                    base += members.len();
                    continue;
                }
                stopped = self.prove_task(
                    task,
                    members,
                    &engines,
                    tracker.as_ref(),
                    base,
                    batch_deadline,
                );
                base += members.len();
            }
            looping.store(false, Ordering::SeqCst);
            stopped
        });
        if let Some(t) = &tracker {
            t.end(stopped || self.stop.load(Ordering::SeqCst));
        }
        Ok(targets)
    }

    /// Marks `which` as undetermined with `reason`, clearing stale per-run state.
    fn mark_undetermined(
        &mut self,
        which: &[usize],
        tracker: Option<&Tracker>,
        base: usize,
        reason: &str,
    ) {
        for (offset, &i) in which.iter().enumerate() {
            let status = Status::Undetermined {
                reason: reason.into(),
            };
            self.props[i].status = status.clone();
            self.props[i].trace = None;
            self.props[i].witness_trace = None;
            self.props[i].engines.clear();
            self.props[i].stats = None;
            self.props[i].certificate = None;
            if let Some(t) = tracker {
                t.finished(base + offset, &status, &[]);
            }
        }
        self.publish_snapshot();
    }

    /// Properties a Stop kept from running.
    pub(super) fn mark_stopped(&mut self, which: &[usize], tracker: Option<&Tracker>, base: usize) {
        self.mark_undetermined(which, tracker, base, "stopped");
    }

    /// Properties skipped because `total_time_limit` expired.
    pub(super) fn mark_total_timeout(
        &mut self,
        which: &[usize],
        tracker: Option<&Tracker>,
        base: usize,
    ) {
        self.mark_undetermined(which, tracker, base, "total time limit");
    }

    /// Mark one pending property timed out due to `total_time_limit`, preserving
    /// any reached `prior_bound` on its stats.
    pub(super) fn mark_total_timeout_with_bound(
        &mut self,
        i: usize,
        slot: usize,
        tracker: Option<&Tracker>,
        prior_bound: Option<u32>,
    ) {
        let status = Status::Undetermined {
            reason: "total time limit".into(),
        };
        let mut stats = prior_bound.map(|pb| {
            let mut st = crate::stats::ProofStats::of_run(&status, &[], 0, None, None);
            st.max_bound = Some(pb);
            st.depth = Some(pb);
            st.depth_kind = Some("bound");
            st
        });
        if stats.is_none() {
            stats = None;
        }
        if let Some(t) = tracker {
            t.finished(slot, &status, &[]);
        }
        self.props[i].status = status;
        self.props[i].trace = None;
        self.props[i].engines.clear();
        self.props[i].stats = stats;
        self.props[i].certificate = None;
        self.publish_snapshot();
    }

    fn note_bounded_liveness(&self, name: &str, bound: u32) {
        self.log(&format!(
            "{name}: bounded liveness check found no lasso within {bound} model steps (stem+loop step bound, not an unbounded liveness or safety cycle proof)"
        ));
    }

    /// Prove `targets`, all of `task`, on that task's model: the
    /// environment check, the per-property loop and the vacuity checks.
    /// `base` is the first target's slot in the tracker. Returns whether a
    /// Stop ended it.
    fn prove_task(
        &mut self,
        task: &str,
        targets: &[usize],
        engines: &[Arc<dyn Engine>],
        tracker: Option<&Tracker>,
        base: usize,
        batch_deadline: Option<Instant>,
    ) -> bool {
        let lowered = self.lower(task);
        if matches!(&lowered, Err(e) if e == "stopped") || self.stop.load(Ordering::SeqCst) {
            self.mark_stopped(targets, tracker, base);
            return true;
        }
        if let Some(t) = self.tasks.iter_mut().find(|t| t.name == task) {
            match &lowered {
                Ok(_) => t.task_error = None,
                Err(err) => t.task_error = Some(err.clone()),
            }
        }
        if let Err(err) = &lowered {
            self.log(&format!("lowering failed for task `{task}`: {err}"));
        }
        let mut environment = None;
        if let Ok((btor, _)) = &lowered {
            let assumes = self
                .props
                .iter()
                .any(|p| p.enabled && p.kind == Kind::Assume && p.task == task);
            if self.environment_depth > 0 && assumes && has_constraints(btor) {
                if let Some(env_budget) =
                    vacuity_budget(self.total_time_limit, self.time_limit, batch_deadline)
                {
                    let env_deadline = Some(Instant::now() + env_budget);
                    let env = self.check_environment_with_deadline(
                        task,
                        btor,
                        self.environment_depth,
                        env_deadline,
                    );
                    self.report_environment(&env);
                    environment = Some(env);
                }
            }
        }
        let under_ai = self.ai_in_force_for(task);
        for &i in targets {
            self.props[i].under_ai = under_ai.clone();
        }
        let (reached, stopped_in_loop) = self.prove_targets(
            targets,
            lowered
                .as_ref()
                .map(|(btor, rtl)| (btor.as_str(), rtl.as_slice()))
                .map_err(String::as_str),
            engines,
            tracker,
            base,
            batch_deadline,
        );
        // A Stop that came while the last property finished still counts.
        let stopped = stopped_in_loop || self.stop.load(Ordering::SeqCst);
        if stopped && reached < targets.len() {
            self.mark_stopped(&targets[reached..], tracker, base + reached);
        }
        // A conflict in the environment empties every proof of this run;
        // otherwise each proven assertion's precondition is covered.
        let conflict = environment.as_ref().is_some_and(Environment::conflict);
        if environment.is_some() {
            // The last check made is the one the session shows.
            self.environment = environment;
        }
        for &i in targets {
            self.props[i].vacuity = match (&self.props[i].status, conflict) {
                (Status::Proven { .. }, true) => Some(Vacuity::VacuousEnvironment),
                _ => None,
            };
            self.props[i].witness_trace = None;
        }
        let halted = |s: &Session| {
            s.stop.load(Ordering::SeqCst) || batch_deadline.is_some_and(|dl| Instant::now() >= dl)
        };
        if let (Ok((btor, _)), false, true) = (&lowered, conflict, self.preconditions) {
            let elig =
                |p: &Property| matches!(p.status, Status::Proven { .. }) && p.kind == Kind::Assert;
            if targets[..reached].iter().any(|&i| elig(&self.props[i])) {
                if let Some(t) = tracker {
                    t.emit_phase("vacuity");
                }
            }
            for &i in &targets[..reached] {
                if halted(self) {
                    break;
                }
                if elig(&self.props[i]) {
                    self.props[i].vacuity =
                        self.check_precondition(i, btor, engines, batch_deadline);
                }
            }
            let vacuous: Vec<&str> = targets
                .iter()
                .filter(|&&i| self.props[i].vacuity == Some(Vacuity::Vacuous))
                .map(|&i| self.props[i].name.as_str())
                .collect();
            if !vacuous.is_empty() {
                self.log(&format!(
                    "VACUOUS: {} proven assertion(s) never check anything, because no trace reaches their antecedent (precondition unreachable): {}",
                    vacuous.len(),
                    vacuous.join(", ")
                ));
            }
        }
        let run_witnesses = self.witnesses || self.effort == Effort::Max;
        if let (Ok((btor, _)), false, true) = (&lowered, conflict, run_witnesses) {
            let elig = |p: &Property| {
                matches!(p.status, Status::Proven { .. })
                    && !matches!(
                        p.vacuity,
                        Some(Vacuity::Vacuous | Vacuity::VacuousEnvironment)
                    )
                    && p.kind == Kind::Assert
            };
            if targets[..reached].iter().any(|&i| elig(&self.props[i])) {
                if let Some(t) = tracker {
                    t.emit_phase("witness");
                }
            }
            for &i in &targets[..reached] {
                if halted(self) {
                    break;
                }
                if elig(&self.props[i]) {
                    self.props[i].witness_trace =
                        self.check_witness_cover(i, btor, engines, batch_deadline);
                }
            }
        }
        let run_proof_core = self.with_proof_core || self.effort == Effort::Max;
        if run_proof_core && !conflict {
            let elig = |p: &Property| {
                matches!(p.status, Status::Proven { .. } | Status::Unreachable { .. })
            };
            if targets[..reached].iter().any(|&i| elig(&self.props[i])) {
                if let Some(t) = tracker {
                    t.emit_phase("proof_core");
                }
            }
            for &i in &targets[..reached] {
                if halted(self) {
                    break;
                }
                if elig(&self.props[i]) {
                    self.props[i].proof_core = crate::proof_core::compute_proof_core(self, i).ok();
                }
            }
        }
        stopped
    }

    /// Run the portfolio on one property's model. With a tracker, engine
    /// progress (k-bound) is forwarded to it for `slot`. A CEX or cover
    /// lazily materializes its full-design trace model and writes VCD/FST.
    pub(super) fn check_one_with(
        &self,
        i: usize,
        model: &Path,
        opts: CheckOneOpts<'_>,
    ) -> CheckOneOutcome {
        let CheckOneOpts {
            engines,
            tracker,
            effort,
            timeout,
            allow_bounded_promote,
            lemma_hub,
            lazy_trace,
            max_slots_override,
        } = opts;
        let t_start = Instant::now();
        let kind = self.props[i].kind;
        let text = std::fs::read_to_string(model).unwrap_or_default();
        let has = |op: &str| {
            text.lines()
                .filter(|l| l.split_whitespace().nth(1) == Some(op))
                .count()
        };
        let has_justice = has("justice") > 0;
        let bads = has("bad") + usize::from(has_justice);
        let auto_mem_abs_eligible = kind == Kind::Assert
            && !has_justice
            && self.certificates.is_none()
            && text.contains(" sort array ");
        // Reserve a bounded slice of `timeout` for automatic 1-slot/2-slot sound
        // memory abstraction fallback if primary word-level solvers stall on an
        // unblasted `Sort::Array` safety assertion.
        let primary_timeout = if auto_mem_abs_eligible && timeout >= Duration::from_millis(600) {
            let reserve = timeout
                .mul_f64(0.30)
                .clamp(Duration::from_millis(300), Duration::from_secs(30));
            timeout
                .saturating_sub(reserve)
                .max(Duration::from_millis(300))
        } else {
            timeout
        };
        let plan = informal_engine::selector::plan_for_btor_with_effort_and_slots(
            engines,
            &text,
            !self.engine_filter.is_empty(),
            effort,
            primary_timeout,
            max_slots_override,
        );
        if bads == 0 {
            let status = match kind {
                Kind::Cover => Status::Unreachable {
                    engine: "elaboration".into(),
                    ms: 0,
                },
                _ => Status::Proven {
                    engine: "elaboration".into(),
                    ms: 0,
                },
            };
            return CheckOneOutcome::simple(status);
        }
        if let Some(bound) = self.props[i].bound.or(self.prove_bound) {
            let bmc_eng: Arc<dyn Engine> = Arc::new(informal_bmc::Bmc {
                max_depth: Some(bound as usize),
                step: 1,
            });
            let bounded_engines = [bmc_eng];
            let req = CheckRequest {
                model: model.to_path_buf(),
                format: ModelFormat::Btor2,
                timeout,
                effort,
                max_depth: Some(bound),
            };
            let before = crate::stats::Usage::now();
            let o = portfolio::run_until(&bounded_engines, &req, None, Some(self.stop.as_ref()));
            let usage = before.zip(crate::stats::Usage::now());
            let verdict = o
                .winner
                .as_ref()
                .map(|w| w.verdict.clone())
                .or_else(|| {
                    o.runs
                        .first()
                        .and_then(|r| r.as_ref().ok())
                        .map(|r| r.verdict.clone())
                })
                .unwrap_or_else(|| portfolio::verdict(&o));
            let ms = o.wall_ms;
            let eng = "informal-bmc".to_string();
            let mut status = match (&verdict, kind) {
                (Verdict::Safe, Kind::Cover) => Status::Unreachable { engine: eng, ms },
                (Verdict::Safe, _) => Status::Proven { engine: eng, ms },
                (Verdict::Unsafe { depth }, Kind::Cover) => Status::Covered {
                    engine: eng,
                    depth: *depth,
                    ms,
                },
                (Verdict::Unsafe { depth }, _) => Status::Cex {
                    engine: eng,
                    depth: *depth,
                    ms,
                },
                (Verdict::Unknown { reason }, Kind::Assert) if reason.starts_with("bound") => {
                    if has_justice {
                        self.note_bounded_liveness(&self.props[i].name, bound);
                    }
                    Status::BoundedProven {
                        engine: eng,
                        bound,
                        ms,
                    }
                }
                (Verdict::Unknown { reason }, _) => Status::Undetermined {
                    reason: reason.clone(),
                },
            };
            let mut trace = None;
            let mut fallback_cert = None;
            if let Status::Cex { depth, .. } | Status::Covered { depth, .. } = &mut status {
                if let Some(lt) = &lazy_trace {
                    lt.materialize(model);
                }
                let witness = o.winner.as_ref().and_then(|w| w.witness.as_deref());
                if let Ok((path, d, cert)) =
                    self.write_trace_with_cert(&self.props[i].name, model, witness, *depth)
                {
                    depth.get_or_insert(d as u32);
                    trace = Some(path);
                    fallback_cert = cert;
                }
            }
            let winner_cert_owned = o
                .winner
                .as_ref()
                .and_then(|w| w.certificate.clone())
                .or(fallback_cert);
            let stats = crate::stats::ProofStats::of_run(
                &status,
                &o.profile,
                ms,
                winner_cert_owned.as_ref(),
                usage,
            );
            return CheckOneOutcome {
                status,
                trace,
                runs: o.profile,
                stats: Some(stats),
                certificate: winner_cert_owned,
            };
        }
        let cache_ctx = if self.prove_cache {
            let dir = self
                .prove_cache_dir
                .clone()
                .unwrap_or_else(|| self.workdir.join("prove_cache"));
            let key = crate::cache::cache_key(kind, &text);
            if self.prove_cache_mode.can_read() {
                if let Some((cached_status, mut cached_stats, cached_cert)) =
                    crate::cache::lookup_with_cert(&dir, &key, kind, Some(&text))
                {
                    if let Some(cert_dir) = &self.certificates {
                        if let Some(ref cert) = cached_cert {
                            let eng = cached_stats.engine.as_deref().unwrap_or("cache");
                            if let Ok(Some(s)) = informal_bmc::certificate::write_if_certifiable(
                                cert_dir,
                                model,
                                eng,
                                &Verdict::Safe,
                                Some(cert),
                            ) {
                                self.log(&format!("{}: {}", self.props[i].name, s.line()));
                                cached_stats.certificate = Some(s.line());
                                return CheckOneOutcome {
                                    status: cached_status,
                                    trace: None,
                                    runs: Vec::new(),
                                    stats: Some(cached_stats),
                                    certificate: cached_cert,
                                };
                            }
                        }
                        // Fail closed: no verifiable witness file written from cache; re-prove.
                    } else {
                        return CheckOneOutcome {
                            status: cached_status,
                            trace: None,
                            runs: Vec::new(),
                            stats: Some(cached_stats),
                            certificate: cached_cert,
                        };
                    }
                }
            }
            Some((dir, key))
        } else {
            None
        };
        let req = CheckRequest {
            model: model.to_path_buf(),
            format: ModelFormat::Btor2,
            timeout: primary_timeout,
            effort,
            max_depth: self.max_trace_length,
        };
        let stop = Some(self.stop.as_ref());
        let mut cfg = plan.config.with_require_cert(self.certificates.is_some());
        if let Some(slots) = max_slots_override {
            cfg.max_slots = if cfg.max_slots == 0 {
                slots
            } else {
                cfg.max_slots.min(slots)
            };
        }
        let before = crate::stats::Usage::now();
        let o = match tracker {
            None => portfolio::run_scheduled(&plan.schedule, &req, None, stop, lemma_hub, cfg),
            Some((t, slot)) => std::thread::scope(|sc| {
                let (tx, rx) = mpsc::channel::<Progress>();
                sc.spawn(move || {
                    for p in rx {
                        match p.output {
                            Some((text, err)) => t.engine_line(slot, &p.engine, text, err),
                            None => t.bound(slot, &p.engine, p.bound),
                        }
                    }
                });
                portfolio::run_scheduled(&plan.schedule, &req, Some(tx), stop, lemma_hub, cfg)
            }),
        };
        let usage = before.zip(crate::stats::Usage::now());
        let engine = o
            .winner
            .as_ref()
            .map(|w| w.engine.clone())
            .unwrap_or_default();
        let ms = o.wall_ms;
        let mut certificate = None;
        let winner = engine.clone();
        let verdict = portfolio::verdict(&o);
        if let (Some(dir), Some(w), true) = (&self.certificates, &o.winner, verdict.is_definitive())
        {
            let cert = w.certificate.as_ref();
            match informal_bmc::certificate::write(dir, model, &w.engine, &verdict, cert) {
                Ok(s) => {
                    certificate = Some(s.line());
                    self.log(&format!("{}: {}", self.props[i].name, s.line()))
                }
                Err(e) => {
                    certificate = Some(format!("not written: {e:#}"));
                    self.log(&format!(
                        "{}: certificate not written: {e:#}",
                        self.props[i].name
                    ))
                }
            }
        }
        let mut status = match (verdict, kind) {
            (Verdict::Safe, Kind::Cover) => Status::Unreachable { engine, ms },
            (Verdict::Safe, _) => Status::Proven { engine, ms },
            (Verdict::Unsafe { depth }, Kind::Cover) => Status::Covered { engine, depth, ms },
            (Verdict::Unsafe { depth }, _) => Status::Cex { engine, depth, ms },
            (Verdict::Unknown { reason }, Kind::Assert)
                if allow_bounded_promote && !self.stop.load(Ordering::SeqCst) =>
            {
                if let Some((bound, bmc_eng)) = self.max_trace_length.and_then(|b| {
                    o.runs
                        .iter()
                        .filter_map(|r| r.as_ref().ok())
                        .find(|r| {
                            matches!(&r.verdict, Verdict::Unknown { reason } if reason.starts_with("bound"))
                        })
                        .map(|r| (b, r.engine.clone()))
                }) {
                    if has_justice {
                        self.note_bounded_liveness(&self.props[i].name, bound);
                    }
                    Status::BoundedProven {
                        engine: bmc_eng,
                        bound,
                        ms,
                    }
                } else {
                    Status::Undetermined { reason }
                }
            }
            (Verdict::Unknown { reason }, _) => Status::Undetermined { reason },
        };
        let mut trace = None;
        let mut fallback_cert = None;
        let mut withdrawn = None;
        if let Status::Cex { depth, .. } | Status::Covered { depth, .. } = &mut status {
            if !self.stop.load(Ordering::SeqCst) {
                if let Some(lt) = &lazy_trace {
                    lt.materialize(model);
                }
                let witness = o.winner.as_ref().and_then(|w| w.witness.as_deref());
                match self.write_trace_with_cert(&self.props[i].name, model, witness, *depth) {
                    Ok((path, d, cert)) => {
                        depth.get_or_insert(d as u32);
                        trace = Some(path);
                        fallback_cert = cert;
                    }
                    Err(reason) => withdrawn = reason,
                }
            }
        }
        if let Some(why) = withdrawn {
            self.log(&format!(
                "{}: {winner} reported a counterexample that does not replay ({why}); verdict withdrawn",
                self.props[i].name
            ));
            status = Status::Undetermined {
                reason: format!("counterexample did not replay ({winner})"),
            };
        }
        if auto_mem_abs_eligible
            && matches!(status, Status::Undetermined { .. })
            && !self.stop.load(Ordering::SeqCst)
        {
            let rem_fallback = timeout.saturating_sub(t_start.elapsed());
            if rem_fallback >= Duration::from_millis(150) {
                if let Some(abs_outcome) = self.try_auto_memory_abstraction(
                    i,
                    model,
                    &text,
                    engines,
                    effort,
                    rem_fallback,
                    lazy_trace.as_ref(),
                    max_slots_override,
                    t_start,
                ) {
                    if let Some((dir, key)) = cache_ctx {
                        if self.prove_cache_mode.can_write() {
                            crate::cache::store_with_cert(
                                &dir,
                                &key,
                                kind,
                                &abs_outcome.status,
                                abs_outcome.stats.as_ref(),
                                Some(&text),
                                abs_outcome.certificate.as_ref(),
                            );
                        }
                    }
                    return abs_outcome;
                }
            }
        }
        let mut runs = o.profile;
        if let Status::Cex {
            depth: Some(d),
            engine,
            ..
        }
        | Status::Covered {
            depth: Some(d),
            engine,
            ..
        } = &status
        {
            for r in runs
                .iter_mut()
                .filter(|r| &r.engine == engine && r.depth.is_none())
            {
                r.depth = Some(*d);
            }
        }
        let winner_cert_owned = matches!(
            status,
            Status::Proven { .. }
                | Status::Unreachable { .. }
                | Status::Cex { .. }
                | Status::Covered { .. }
        )
        .then(|| {
            o.winner
                .as_ref()
                .and_then(|w| w.certificate.clone())
                .or(fallback_cert)
        })
        .flatten();
        let mut stats = crate::stats::ProofStats::of_run(
            &status,
            &runs,
            o.wall_ms,
            winner_cert_owned.as_ref(),
            usage,
        );
        stats.certificate = certificate;
        if let Some((dir, key)) = cache_ctx {
            if self.prove_cache_mode.can_write() {
                crate::cache::store_with_cert(
                    &dir,
                    &key,
                    kind,
                    &status,
                    Some(&stats),
                    Some(&text),
                    winner_cert_owned.as_ref(),
                );
            }
        }
        CheckOneOutcome {
            status,
            trace,
            runs,
            stats: Some(stats),
            certificate: winner_cert_owned,
        }
    }
}

pub(super) use super::prove_abs::{CheckOneOpts, CheckOneOutcome, LazyTrace};

#[cfg(test)]
#[path = "prove_tests.rs"]
mod tests;
