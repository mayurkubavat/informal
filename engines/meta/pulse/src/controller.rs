//! Closed-loop online portfolio controller (`PulseController`).

use crate::telemetry::{EngineRole, WorkerTelemetry};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

/// Tuning thresholds for [`PulseController`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PulsePolicy {
    /// Control loop tick period in milliseconds.
    pub tick_ms: u64,
    /// Optional total portfolio RSS ceiling in MB (`None` disables OOM projection).
    pub mem_budget_mb: Option<f64>,
    /// Look-ahead horizon (seconds) for projected OOM suspension.
    pub oom_horizon_secs: f64,
    /// Probe window (ms) before retiring a zero-progress `Specialist` worker.
    pub niche_probe_ms: u64,
    /// Stall duration (ms) on a `Primary` worker before escalating a reserve specialist.
    pub primary_stall_ms: u64,
    /// Active proof-obligation watermark that triggers immediate specialist escalation.
    pub obligation_blowup: u32,
    /// Record every scheduling decision into [`PulseController::events`].
    pub trace_enabled: bool,
}

impl Default for PulsePolicy {
    fn default() -> Self {
        Self {
            tick_ms: 500,
            mem_budget_mb: std::env::var("INFORMAL_ENGINE_MEM_MB")
                .ok()
                .and_then(|v| v.trim().parse::<f64>().ok())
                .filter(|v| v.is_finite() && *v > 0.0),
            oom_horizon_secs: 10.0,
            niche_probe_ms: 8_000,
            primary_stall_ms: 12_000,
            obligation_blowup: 4_096,
            trace_enabled: std::env::var("INFORMAL_PULSE_TRACE")
                .map(|v| v.trim() == "1")
                .unwrap_or(false),
        }
    }
}

impl PulsePolicy {
    /// Whether `INFORMAL_PULSE=1` enables online scheduling globally.
    pub fn env_enabled() -> bool {
        std::env::var("INFORMAL_PULSE")
            .map(|v| v.trim() == "1")
            .unwrap_or(false)
    }
}

/// Explanation recorded alongside every [`PulseAction`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PulseReason {
    /// Projected aggregate RSS across active workers exceeds the memory budget.
    ProjectedOom,
    /// A specialist worker made zero monotonic progress past the probe window.
    NicheZeroProgress,
    /// A primary prover made no bound progress past the stall threshold.
    PrimaryStalled,
    /// A primary prover exceeded the active proof-obligation watermark.
    PrimaryObligationBlowup,
}

/// Control decision emitted by [`PulseController::tick`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum PulseAction {
    /// Cancel/suspend a running worker to reclaim CPU slots or memory.
    Suspend {
        /// Identifier of the worker to cancel or suspend.
        engine: String,
        /// Triggering scheduling policy reason.
        reason: PulseReason,
    },
    /// Immediately launch a waiting reserve engine onto available slots.
    PromoteReserve {
        /// Identifier of the reserve specialist to launch.
        engine: String,
        /// Triggering scheduling policy reason.
        reason: PulseReason,
    },
}

/// One timestamped decision log entry for deterministic replay (`INFORMAL_PULSE_TRACE=1`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PulseEvent {
    /// Monotonic portfolio timestamp in milliseconds when the decision was emitted.
    pub t_ms: u64,
    /// Sum of CPU slots held by active non-suspended workers after the decision.
    pub active_slots: usize,
    /// Aggregate RSS in MB across active non-suspended workers after the decision.
    pub total_rss_mb: f64,
    /// Control decision taken on this tick.
    pub decision: PulseAction,
}

#[derive(Debug, Clone)]
struct ReserveEntry {
    engine: String,
    slots: usize,
}

/// Deterministic online portfolio controller driven by worker heartbeats.
#[derive(Debug, Clone)]
pub struct PulseController {
    policy: PulsePolicy,
    workers: Vec<WorkerTelemetry>,
    reserves: VecDeque<ReserveEntry>,
    events: Vec<PulseEvent>,
    /// Timestamp of the most recent reserve promotion, used to enforce an escalation
    /// cooldown so a persistently stalled primary cannot drain all reserves on
    /// consecutive ticks.
    last_escalation_ms: Option<u64>,
}

impl PulseController {
    /// Create a new portfolio controller configured with `policy`.
    pub fn new(policy: PulsePolicy) -> Self {
        Self {
            policy,
            workers: Vec::new(),
            reserves: VecDeque::new(),
            events: Vec::new(),
            last_escalation_ms: None,
        }
    }

    /// Return the active [`PulsePolicy`] thresholds.
    pub fn policy(&self) -> &PulsePolicy {
        &self.policy
    }

    /// Register a worker that just started running at `now_ms`.
    ///
    /// Also removes the engine from the reserve queue if it was previously queued.
    pub fn register_active(&mut self, engine: impl Into<String>, slots: usize, now_ms: u64) {
        let name = engine.into();
        self.reserves.retain(|r| r.engine != name);
        if let Some(w) = self.workers.iter_mut().find(|w| w.engine == name) {
            *w = WorkerTelemetry::new(name, slots, now_ms);
        } else {
            self.workers.push(WorkerTelemetry::new(name, slots, now_ms));
        }
    }

    /// Queue a delayed reserve specialist eligible for early promotion.
    pub fn register_reserve(&mut self, engine: impl Into<String>, slots: usize) {
        let name = engine.into();
        if !self.reserves.iter().any(|r| r.engine == name) {
            self.reserves.push_back(ReserveEntry {
                engine: name,
                slots: slots.max(1),
            });
        }
    }

    /// Remove an engine from the reserve queue (e.g. launched normally on delay).
    pub fn remove_reserve(&mut self, engine: &str) {
        self.reserves.retain(|r| r.engine != engine);
    }

    /// Mark an active worker as finished so its slots are freed.
    pub fn mark_finished(&mut self, engine: &str) {
        if let Some(w) = self.workers.iter_mut().find(|w| w.engine == engine) {
            w.active = false;
        }
    }

    /// Update bound and/or obligation telemetry for `engine`.
    pub fn record_progress(
        &mut self,
        engine: &str,
        now_ms: u64,
        bound: Option<u32>,
        obligations: Option<u32>,
    ) {
        if let Some(w) = self
            .workers
            .iter_mut()
            .find(|w| w.engine == engine && w.active)
        {
            w.record_progress(now_ms, bound, obligations);
        }
    }

    /// Update RSS (in MB) for `engine`.
    pub fn record_rss(&mut self, engine: &str, now_ms: u64, rss_mb: f64) {
        if let Some(w) = self
            .workers
            .iter_mut()
            .find(|w| w.engine == engine && w.active)
        {
            w.record_rss(now_ms, rss_mb);
        }
    }

    /// Sum of CPU slots occupied by currently active, non-suspended workers.
    pub fn active_slots(&self) -> usize {
        self.workers
            .iter()
            .filter(|w| w.active && !w.suspended)
            .map(|w| w.slots)
            .sum()
    }

    /// Aggregate current RSS (MB) across active, non-suspended workers.
    pub fn total_rss_mb(&self) -> f64 {
        self.workers
            .iter()
            .filter(|w| w.active && !w.suspended)
            .map(|w| w.rss_mb)
            .sum()
    }

    /// Recorded decision trace (populated when `policy.trace_enabled` is true).
    pub fn events(&self) -> &[PulseEvent] {
        &self.events
    }

    /// Export recorded events as newline-delimited JSON.
    pub fn to_jsonl(&self) -> String {
        self.events
            .iter()
            .filter_map(|e| serde_json::to_string(e).ok())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Run one closed-loop control tick at `now_ms` under `max_slots` (`0` = unlimited).
    pub fn tick(&mut self, now_ms: u64, max_slots: usize) -> Vec<PulseAction> {
        let mut actions = Vec::new();

        // 1. Projected OOM protection: shed ballooning worker before budget breach.
        if let Some(budget_mb) = self
            .policy
            .mem_budget_mb
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            let projected_total: f64 = self
                .workers
                .iter()
                .filter(|w| w.active && !w.suspended)
                .map(|w| w.projected_rss_mb(self.policy.oom_horizon_secs))
                .sum();
            let active_count = self
                .workers
                .iter()
                .filter(|w| w.active && !w.suspended)
                .count();
            if projected_total >= budget_mb && active_count > 1 {
                // Prefer shedding non-primary ballooning workers first, ordered by
                // (is_primary, descending projected RSS).
                if let Some((idx, _)) = self
                    .workers
                    .iter()
                    .enumerate()
                    .filter(|(_, w)| w.active && !w.suspended)
                    .max_by(|(_, a), (_, b)| {
                        let a_non_primary = a.role != EngineRole::Primary;
                        let b_non_primary = b.role != EngineRole::Primary;
                        a_non_primary.cmp(&b_non_primary).then_with(|| {
                            a.projected_rss_mb(self.policy.oom_horizon_secs)
                                .total_cmp(&b.projected_rss_mb(self.policy.oom_horizon_secs))
                        })
                    })
                {
                    let name = self.workers[idx].engine.clone();
                    self.workers[idx].suspended = true;
                    self.emit(
                        now_ms,
                        PulseAction::Suspend {
                            engine: name,
                            reason: PulseReason::ProjectedOom,
                        },
                        &mut actions,
                    );
                }
            }
        }

        // 2. Niche specialist early retirement on zero progress past probe window.
        let mut to_suspend = Vec::new();
        for (idx, w) in self.workers.iter().enumerate() {
            if w.active
                && !w.suspended
                && w.role == EngineRole::Specialist
                && !w.progressed
                && now_ms.saturating_sub(w.started_ms) >= self.policy.niche_probe_ms
            {
                to_suspend.push(idx);
            }
        }
        for idx in to_suspend {
            let name = self.workers[idx].engine.clone();
            self.workers[idx].suspended = true;
            self.emit(
                now_ms,
                PulseAction::Suspend {
                    engine: name,
                    reason: PulseReason::NicheZeroProgress,
                },
                &mut actions,
            );
        }

        // 3. Adaptive reserve promotion when a Primary prover stalls or blows up obligations.
        // Enforce a cooldown (`max(primary_stall_ms, tick_ms, 1)`) after each promotion so
        // a persistently stalled primary does not drain all reserves on consecutive ticks.
        let cooldown_ms = self.policy.primary_stall_ms.max(self.policy.tick_ms).max(1);
        let in_cooldown = self
            .last_escalation_ms
            .is_some_and(|t| now_ms.saturating_sub(t) < cooldown_ms);

        let escalate_reason = if in_cooldown {
            None
        } else {
            self.workers
                .iter()
                .filter(|w| w.active && !w.suspended && w.role == EngineRole::Primary)
                .find_map(|w| {
                    if w.obligations >= self.policy.obligation_blowup {
                        Some(PulseReason::PrimaryObligationBlowup)
                    } else if w.stalled_ms(now_ms) >= self.policy.primary_stall_ms {
                        Some(PulseReason::PrimaryStalled)
                    } else {
                        None
                    }
                })
        };

        if let Some(reason) = escalate_reason {
            let cur_slots = self.active_slots();
            if let Some(pos) = self
                .reserves
                .iter()
                .position(|r| max_slots == 0 || cur_slots + r.slots <= max_slots)
            {
                let res = self.reserves.remove(pos).unwrap();
                self.last_escalation_ms = Some(now_ms);
                self.register_active(res.engine.clone(), res.slots, now_ms);
                self.emit(
                    now_ms,
                    PulseAction::PromoteReserve {
                        engine: res.engine,
                        reason,
                    },
                    &mut actions,
                );
            }
        }

        actions
    }

    fn emit(&mut self, now_ms: u64, action: PulseAction, out: &mut Vec<PulseAction>) {
        if self.policy.trace_enabled {
            self.events.push(PulseEvent {
                t_ms: now_ms,
                active_slots: self.active_slots(),
                total_rss_mb: self.total_rss_mb(),
                decision: action.clone(),
            });
        }
        out.push(action);
    }
}
