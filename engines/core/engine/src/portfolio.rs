//! Parallel and staged-wave portfolio runner.
//!
//! Runs engines on one model, takes the first definitive verdict, and cancels
//! the rest. Supports Phase 2 cooperative [`LemmaHub`] proof sharing and
//! Phase 3 core-aware concurrency capping and wave-staged launches
//! ([`run_scheduled`]).

use crate::{
    memory, CancelToken, Capabilities, Certificate, CheckRequest, Engine, EngineKind, EngineResult,
    HubStats, LemmaHub, ModelFormat, Progress, RunContext, Verdict,
};
use informal_pulse::{PulseAction, PulseController, PulsePolicy};
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Aggregate result of a parallel or staged-wave portfolio run.
#[derive(Debug, Serialize)]
pub struct PortfolioOutcome {
    /// The first definitive result, if any engine produced one.
    pub winner: Option<EngineResult>,
    /// One entry per engine that ran: its result, or the error text.
    pub runs: Vec<Result<EngineResult, String>>,
    /// Total elapsed portfolio wall-clock time in milliseconds.
    pub wall_ms: u128,
    /// Engines that gave contradicting definitive verdicts. Non-empty
    /// means an engine is unsound and the result must not be trusted.
    pub conflicts: Vec<String>,
    /// One record per engine that ran, in schedule order: how it ended, its
    /// time and the depth it reached (the proof profiler).
    pub profile: Vec<EngineRun>,
    /// Telemetry from the cooperative [`LemmaHub`], when sharing was active.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lemma_stats: Option<HubStats>,
}

/// How one engine's run in a portfolio ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RunOutcome {
    /// Gave the verdict the portfolio reported.
    Won,
    /// Finished without winning: a later definitive verdict, or it gave up.
    Lost,
    /// Ran out of the time budget.
    Timeout,
    /// Cancelled because another engine won or the user stopped the run.
    Killed,
    /// Failed to run (the engine's error text is in `runs`).
    Error,
}

/// One engine's part in a portfolio run (see [`PortfolioOutcome::profile`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EngineRun {
    /// Name of the engine that executed.
    pub engine: String,
    /// How this engine's execution terminated.
    pub outcome: RunOutcome,
    /// Wall time from the portfolio's start until the engine returned.
    pub ms: u128,
    /// The CEX depth for an unsafe verdict, else the deepest bound (BMC
    /// depth, IC3 frame) the engine reported while it ran, when it did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub depth: Option<u32>,
}

/// One engine entry in a staged portfolio schedule.
#[derive(Clone)]
pub struct ScheduledEngine {
    /// Engine instance to invoke.
    pub engine: Arc<dyn Engine>,
    /// Earliest launch offset from portfolio start (`Duration::ZERO` = Wave 0).
    pub delay: Duration,
    /// Optional per-engine time cap (clamped to the portfolio deadline).
    pub time_cap: Option<Duration>,
}

impl ScheduledEngine {
    /// Schedule `engine` for immediate launch in Wave 0 with no per-engine cap.
    pub fn immediate(engine: Arc<dyn Engine>) -> Self {
        Self {
            engine,
            delay: Duration::ZERO,
            time_cap: None,
        }
    }

    /// Schedule `engine` as a delayed reserve launched after `delay`.
    pub fn delayed(engine: Arc<dyn Engine>, delay: Duration) -> Self {
        Self {
            engine,
            delay,
            time_cap: None,
        }
    }
}

/// Concurrency, wave-staging, and certification controls for [`run_scheduled`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScheduleConfig {
    /// Maximum concurrent worker slots active at once (`0` = unlimited).
    pub max_slots: usize,
    /// When true (HWMCC competition mode), only accept a winning verdict that
    /// carries an externally checkable certificate/witness (Certifaiger/aigsim
    /// for AIGER; trace witness for Btor2 UNSAFE) and let sibling engines keep
    /// running if an uncertifiable engine finishes first.
    pub require_cert: bool,
    /// Enable `Pulse` closed-loop telemetry scheduling (also enabled via `INFORMAL_PULSE=1`).
    pub pulse: bool,
}

impl ScheduleConfig {
    /// Unlimited concurrency (backward-compatible all-at-once mode and explicit
    /// `--only` engine filters).
    pub const fn unlimited() -> Self {
        Self {
            max_slots: 0,
            require_cert: false,
            pulse: false,
        }
    }

    /// Core-aware slot budget for the current host. Override with
    /// `INFORMAL_PORTFOLIO_SLOTS=<n>` (`0` = unlimited).
    pub fn default_for_host() -> Self {
        let pulse = PulsePolicy::env_enabled();
        if let Ok(raw) = std::env::var("INFORMAL_PORTFOLIO_SLOTS") {
            if let Ok(n) = raw.trim().parse::<usize>() {
                return Self {
                    max_slots: n,
                    require_cert: false,
                    pulse,
                };
            }
        }
        let cores = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(4);
        // Keep active SAT/SMT solver threads within ~2/3 of hardware threads
        // (matching P-core count on hybrid CPUs) while preserving concurrency.
        let cap = ((cores * 2) / 3).clamp(4, 12);
        Self {
            max_slots: cap,
            require_cert: false,
            pulse,
        }
    }

    /// Concurrency cap with `require_cert = false`.
    pub const fn with_slots(max_slots: usize) -> Self {
        Self {
            max_slots,
            require_cert: false,
            pulse: false,
        }
    }

    /// Require an externally checkable certificate/witness before accepting a winner.
    pub const fn with_require_cert(mut self, require_cert: bool) -> Self {
        self.require_cert = require_cert;
        self
    }

    /// Enable or disable `Pulse` online progress-telemetry scheduling.
    pub const fn with_pulse(mut self, pulse: bool) -> Self {
        self.pulse = pulse;
        self
    }
}

fn satisfies_cert_requirement(req: &CheckRequest, res: &EngineResult, caps: &Capabilities) -> bool {
    match (req.format, &res.verdict, &res.certificate) {
        (ModelFormat::Aiger | ModelFormat::Btor2, Verdict::Safe, Some(cert)) => {
            cert.is_externally_certifiable() && !matches!(cert, Certificate::Trace { .. })
        }
        (ModelFormat::Btor2, Verdict::Safe, None) => {
            // Native BTOR2 liveness provers (`klive`, `rlive`) emit `Certificate::Trace`
            // for UNSAFE lassos and prove SAFE liveness directly without l2s Certifaiger
            // safety witnesses. Non-liveness BTOR2 engines (e.g. `polysec`, `split`,
            // `phase`, `wkind`) MUST supply an externally checkable SAFE certificate
            // under `require_cert`.
            caps.kind == EngineKind::Liveness && caps.certifies
        }
        (
            ModelFormat::Aiger | ModelFormat::Btor2,
            Verdict::Unsafe { .. },
            Some(Certificate::Trace { .. }),
        ) => true,
        _ => false,
    }
}

/// High-depth k-induction certificates expand into `k` (or `2k + 2`) shift-register
/// copies in Certifaiger witness circuits, which can take >100 s to check on
/// wide-input models. Under `require_cert`, give already-running sibling provers
/// a brief grace window to supply a compact 1-step invariant while keeping this
/// proof as a guaranteed fallback.
fn is_bulky_kind_cert(cert: Option<&Certificate>) -> bool {
    matches!(cert, Some(Certificate::KInduction { k, .. }) if *k >= 10)
        || matches!(cert, Some(Certificate::TwoStepKInduction { k, .. }) if *k >= 5)
}

const COMPACT_GRACE_MAX: Duration = Duration::from_secs(5);

/// Whether Phase 3 wave-staged portfolio scheduling is enabled.
/// `INFORMAL_PORTFOLIO_STAGED=0` reverts to Wave-0-only all-at-once launches.
pub fn staged_enabled() -> bool {
    std::env::var("INFORMAL_PORTFOLIO_STAGED").map_or(true, |v| v.trim() != "0")
}

/// An engine's run as received: slot, name, ms, outcome when already known, depth.
type RawRun = (usize, String, u128, Option<RunOutcome>, Option<u32>);

/// Run `engines` on `req` in parallel threads. Engines that do not accept
/// the model format are skipped. `progress` receives every engine's reports.
pub fn run(
    engines: &[Arc<dyn Engine>],
    req: &CheckRequest,
    progress: Option<mpsc::Sender<Progress>>,
) -> PortfolioOutcome {
    run_until(engines, req, progress, None)
}

/// [`run`], also cancelled when `stop` becomes true (a user's Stop).
pub fn run_until(
    engines: &[Arc<dyn Engine>],
    req: &CheckRequest,
    progress: Option<mpsc::Sender<Progress>>,
    stop: Option<&AtomicBool>,
) -> PortfolioOutcome {
    run_with_hub(engines, req, progress, stop, None)
}

/// [`run_until`], optionally reusing a caller-supplied [`LemmaHub`] (for
/// multi-property shared-cone sessions). Launches all eligible engines in
/// Wave 0 without slot caps (backward-compatible default).
pub fn run_with_hub(
    engines: &[Arc<dyn Engine>],
    req: &CheckRequest,
    progress: Option<mpsc::Sender<Progress>>,
    stop: Option<&AtomicBool>,
    hub: Option<Arc<LemmaHub>>,
) -> PortfolioOutcome {
    let sched: Vec<ScheduledEngine> = engines
        .iter()
        .cloned()
        .map(ScheduledEngine::immediate)
        .collect();
    run_scheduled(
        &sched,
        req,
        progress,
        stop,
        hub,
        ScheduleConfig::unlimited(),
    )
}

/// Event-driven staged-wave portfolio runner with core-aware slot budgeting.
///
/// Eligible entries in `schedule` are launched in order of `(delay, index)` as
/// their launch offset arrives and worker slots are available. If all active
/// Wave-0 engines finish early with `Unknown`, delayed reserve engines are
/// promoted immediately rather than idling. A definitive winner, deadline, or
/// external `stop` cancels all in-flight engines and drops unlaunched waves
/// immediately without spawning them.
pub fn run_scheduled(
    schedule: &[ScheduledEngine],
    req: &CheckRequest,
    progress: Option<mpsc::Sender<Progress>>,
    stop: Option<&AtomicBool>,
    hub: Option<Arc<LemmaHub>>,
    cfg: ScheduleConfig,
) -> PortfolioOutcome {
    let pulse_policy = (cfg.pulse || PulsePolicy::env_enabled()).then(PulsePolicy::default);
    run_scheduled_with_pulse(schedule, req, progress, stop, hub, cfg, pulse_policy)
}

/// [`run_scheduled`] with an explicit [`PulsePolicy`] (RFC-006).
pub fn run_scheduled_with_pulse(
    schedule: &[ScheduledEngine],
    req: &CheckRequest,
    progress: Option<mpsc::Sender<Progress>>,
    stop: Option<&AtomicBool>,
    hub: Option<Arc<LemmaHub>>,
    cfg: ScheduleConfig,
    pulse_policy: Option<PulsePolicy>,
) -> PortfolioOutcome {
    let start = Instant::now();
    let mut eligible: Vec<(usize, ScheduledEngine)> = schedule
        .iter()
        .filter(|s| s.engine.capabilities().formats.contains(&req.format))
        .cloned()
        .enumerate()
        .collect();
    eligible.sort_by_key(|(idx, s)| (s.delay, *idx));
    let slot_caps: HashMap<usize, Capabilities> = eligible
        .iter()
        .map(|(slot, s)| (*slot, s.engine.capabilities()))
        .collect();

    let pulse: Option<Mutex<PulseController>> = pulse_policy.map(|policy| {
        let mut ctrl = PulseController::new(policy);
        for (_, s) in &eligible {
            if !s.delay.is_zero() {
                ctrl.register_reserve(s.engine.name(), s.engine.capabilities().slots());
            }
        }
        Mutex::new(ctrl)
    });

    let active_hub = hub.or_else(|| {
        (LemmaHub::is_enabled() && eligible.len() >= 2).then(|| Arc::new(LemmaHub::new()))
    });
    let mut base_ctx = RunContext::new(req.timeout);
    base_ctx.lemma_hub = active_hub.clone();
    base_ctx.require_cert = cfg.require_cert;

    let (ptx, prx) = mpsc::channel::<Progress>();
    base_ctx.progress = Some(ptx);
    let bounds: Mutex<HashMap<String, u32>> = Mutex::default();
    let (tx, rx) = mpsc::channel::<(usize, String, usize, u128, Result<EngineResult, String>)>();
    let tokens: Mutex<Vec<CancelToken>> = Mutex::default();
    let worker_tokens: Mutex<HashMap<String, CancelToken>> = Mutex::default();
    let finished = AtomicBool::new(false);

    let (mut out, mut profile) = std::thread::scope(|s| {
        let bounds_w = &bounds;
        let pulse_w = &pulse;
        s.spawn(move || {
            for p in prx {
                if let (Some(b), None) = (p.bound, &p.output) {
                    let mut m = bounds_w.lock().unwrap();
                    let e = m.entry(p.engine.clone()).or_insert(b);
                    *e = (*e).max(b);
                    if let Some(ctrl) = pulse_w {
                        ctrl.lock().unwrap().record_progress(
                            &p.engine,
                            start.elapsed().as_millis() as u64,
                            Some(b),
                            None,
                        );
                    }
                }
                if let Some(out) = &progress {
                    let _ = out.send(p);
                }
            }
        });
        if let Some(stop) = stop {
            let (cancel, finished) = (base_ctx.cancel.clone(), &finished);
            s.spawn(move || {
                while !finished.load(Ordering::SeqCst) {
                    if stop.load(Ordering::SeqCst) {
                        cancel.cancel();
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            });
        }
        {
            let (run, tokens_ref, finished) = (base_ctx.cancel.clone(), &tokens, &finished);
            s.spawn(move || {
                while !finished.load(Ordering::SeqCst) {
                    if run.is_cancelled() {
                        let list = tokens_ref.lock().unwrap();
                        list.iter().for_each(CancelToken::cancel);
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
        }

        let mut pending: VecDeque<(usize, ScheduledEngine)> = eligible.into();
        let mut active_slots = 0usize;
        let mut in_flight = 0usize;

        let mut out = PortfolioOutcome {
            winner: None,
            runs: Vec::new(),
            wall_ms: 0,
            conflicts: Vec::new(),
            profile: Vec::new(),
            lemma_stats: None,
        };
        let mut profile: Vec<RawRun> = Vec::new();
        let mut first_definitive: Option<(String, &'static str)> = None;
        let mut compact_grace_until: Option<Instant> = None;

        let launch_one = |slot: usize,
                          entry: ScheduledEngine,
                          active_slots: &mut usize,
                          in_flight: &mut usize| {
            let eng_slots = entry.engine.capabilities().slots();
            let tok = CancelToken::new();
            {
                // Push before checking `base_ctx.cancel` under the `tokens` lock so
                // a concurrent cancellation broadcast cannot miss `tok` (no TOCTOU).
                let mut list = tokens.lock().unwrap();
                list.push(tok.clone());
                if base_ctx.cancel.is_cancelled() {
                    tok.cancel();
                }
            }
            worker_tokens
                .lock()
                .unwrap()
                .insert(entry.engine.name().to_string(), tok.clone());
            if let Some(ctrl) = &pulse {
                let mut g = ctrl.lock().unwrap();
                g.remove_reserve(entry.engine.name());
                g.register_active(
                    entry.engine.name(),
                    eng_slots,
                    start.elapsed().as_millis() as u64,
                );
            }
            let (tx, mut ctx, engine) = (tx.clone(), base_ctx.clone(), entry.engine);
            ctx.cancel = tok;
            if let Some(cap) = entry.time_cap {
                ctx.deadline = ctx.deadline.min(Instant::now() + cap);
            }
            *active_slots += eng_slots;
            *in_flight += 1;
            s.spawn(move || {
                let _shed = memory::register(engine.name(), engine.shed_rank(), ctx.cancel.clone());
                let r = engine
                    .check(req, &ctx)
                    .map_err(|e| format!("{}: {e:#}", engine.name()));
                let _ = tx.send((
                    slot,
                    engine.name().to_string(),
                    eng_slots,
                    start.elapsed().as_millis(),
                    r,
                ));
            });
        };

        let mut last_pulse_tick = Instant::now();
        loop {
            if stop.is_some_and(|f| f.load(Ordering::SeqCst)) {
                base_ctx.cancel.cancel();
            }
            let now = Instant::now();
            if compact_grace_until.is_some_and(|dl| now >= dl) {
                compact_grace_until = None;
                base_ctx.cancel.cancel();
            }
            let cancelled = base_ctx.cancel.is_cancelled();
            if cancelled || now >= base_ctx.deadline || compact_grace_until.is_some() {
                pending.clear();
            } else {
                if let Some(ctrl) = &pulse {
                    let tick_every = Duration::from_millis(ctrl.lock().unwrap().policy().tick_ms);
                    if now.duration_since(last_pulse_tick) >= tick_every {
                        last_pulse_tick = now;
                        let actions = ctrl
                            .lock()
                            .unwrap()
                            .tick(start.elapsed().as_millis() as u64, cfg.max_slots);
                        for act in actions {
                            match act {
                                PulseAction::Suspend { engine, .. } => {
                                    if let Some(tok) = worker_tokens.lock().unwrap().get(&engine) {
                                        tok.cancel();
                                    }
                                }
                                PulseAction::PromoteReserve { engine, .. } => {
                                    if let Some(pos) =
                                        pending.iter().position(|(_, e)| e.engine.name() == engine)
                                    {
                                        let (slot, entry) = pending.remove(pos).unwrap();
                                        launch_one(slot, entry, &mut active_slots, &mut in_flight);
                                    }
                                }
                            }
                        }
                    }
                }
                let elapsed = start.elapsed();
                while let Some((_, front)) = pending.front() {
                    let due = elapsed >= front.delay || in_flight == 0;
                    if !due {
                        break;
                    }
                    let need = front.engine.capabilities().slots();
                    let fits = in_flight == 0
                        || cfg.max_slots == 0
                        || active_slots + need <= cfg.max_slots;
                    if !fits {
                        break;
                    }
                    let (slot, entry) = pending.pop_front().unwrap();
                    launch_one(slot, entry, &mut active_slots, &mut in_flight);
                }
            }

            if in_flight == 0 && pending.is_empty() {
                break;
            }

            let mut wait = if let Some((_, front)) = pending.front() {
                let until_delay = front.delay.saturating_sub(start.elapsed());
                let until_dl = base_ctx.deadline.saturating_duration_since(Instant::now());
                until_delay.min(until_dl).min(Duration::from_millis(25))
            } else {
                Duration::from_millis(25)
            };
            if let Some(dl) = compact_grace_until {
                wait = wait.min(dl.saturating_duration_since(Instant::now()));
            }

            match rx.recv_timeout(wait) {
                Ok((slot, name, eng_slots, ms, r)) => {
                    in_flight -= 1;
                    active_slots = active_slots.saturating_sub(eng_slots);
                    if let Some(ctrl) = &pulse {
                        ctrl.lock().unwrap().mark_finished(&name);
                    }
                    let was_cancelled = base_ctx.cancel.is_cancelled();
                    let (outcome, depth) = match &r {
                        Err(_) => (Some(RunOutcome::Error), None),
                        Ok(res) => match &res.verdict {
                            Verdict::Unsafe { depth } => (None, *depth),
                            Verdict::Safe => (None, None),
                            Verdict::Unknown { reason } => {
                                let o = if was_cancelled {
                                    RunOutcome::Killed
                                } else if Instant::now() >= base_ctx.deadline
                                    || reason.contains("timeout")
                                {
                                    RunOutcome::Timeout
                                } else {
                                    RunOutcome::Lost
                                };
                                (Some(o), None)
                            }
                        },
                    };
                    profile.push((slot, name, ms, outcome, depth));
                    if let Ok(res) = &r {
                        if res.verdict.is_definitive() {
                            if let Some((ref first_eng, first_label)) = first_definitive {
                                if first_label != res.verdict.label() {
                                    out.conflicts.push(format!(
                                        "{first_eng} says {first_label} but {} says {}",
                                        res.engine,
                                        res.verdict.label()
                                    ));
                                }
                            } else {
                                first_definitive = Some((res.engine.clone(), res.verdict.label()));
                            }
                            let acceptable = !cfg.require_cert
                                || slot_caps
                                    .get(&slot)
                                    .is_some_and(|caps| satisfies_cert_requirement(req, res, caps));
                            if out.winner.is_none() && acceptable {
                                out.winner = Some(res.clone());
                                pending.clear();
                                let bulky = cfg.require_cert
                                    && req.format == ModelFormat::Aiger
                                    && is_bulky_kind_cert(res.certificate.as_ref())
                                    && in_flight > 0;
                                let grace =
                                    base_ctx.deadline.saturating_duration_since(Instant::now()) / 4;
                                let grace = grace.min(COMPACT_GRACE_MAX);
                                if bulky && grace >= Duration::from_millis(100) {
                                    compact_grace_until = Some(Instant::now() + grace);
                                } else {
                                    base_ctx.cancel.cancel();
                                }
                            } else if compact_grace_until.is_some()
                                && acceptable
                                && res.verdict == Verdict::Safe
                                && !is_bulky_kind_cert(res.certificate.as_ref())
                            {
                                out.winner = Some(res.clone());
                                compact_grace_until = None;
                                base_ctx.cancel.cancel();
                            }
                        }
                    }
                    out.runs.push(r);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }

        // Release senders so the progress forwarder exits once every worker joins.
        drop(tx);
        base_ctx.progress = None;
        finished.store(true, Ordering::SeqCst);
        (out, profile)
    });

    out.wall_ms = start.elapsed().as_millis();
    out.lemma_stats = active_hub.as_ref().map(|h| h.stats());
    let winner = out.winner.as_ref().map(|w| w.engine.clone());
    let bounds = bounds.into_inner().unwrap();
    profile.sort_by_key(|p| p.0);
    out.profile = profile
        .into_iter()
        .map(|(_, engine, ms, outcome, depth)| {
            let outcome = outcome.unwrap_or(if winner.as_deref() == Some(engine.as_str()) {
                RunOutcome::Won
            } else {
                RunOutcome::Lost
            });
            let depth = depth.or_else(|| bounds.get(&engine).copied());
            EngineRun {
                engine,
                outcome,
                ms,
                depth,
            }
        })
        .collect();
    out
}

/// Convenience: the verdict to report for a portfolio outcome.
pub fn verdict(o: &PortfolioOutcome) -> Verdict {
    match (&o.winner, o.conflicts.is_empty()) {
        (_, false) => Verdict::Unknown {
            reason: format!("engine conflict: {}", o.conflicts.join("; ")),
        },
        (Some(w), true) => w.verdict.clone(),
        (None, true) => Verdict::Unknown {
            reason: "no engine reached a verdict".into(),
        },
    }
}

#[cfg(test)]
#[path = "portfolio_tests.rs"]
mod tests;
