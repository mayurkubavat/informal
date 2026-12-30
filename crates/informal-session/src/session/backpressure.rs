//! RSS-aware backpressure admission gate for parallel multi-property proving.
//!
//! When a process-wide memory budget (`set_prove_max_memory`) is active and
//! live usage reaches or exceeds 65% of the budget, [`AdmissionGate`] holds
//! back new concurrent property workers until an in-flight worker finishes (or
//! memory drops below the threshold), while always admitting at least one
//! worker (`in_flight == 0`) so forward progress is guaranteed.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

/// Memory-pressure backpressure threshold percentage (65% of configured budget).
pub(super) const BACKPRESSURE_PCT: u128 = 65;

/// Resolve `(concurrent_property_workers, per_property_portfolio_slot_cap)`
/// for a batch of `count` properties without oversubscribing host CPU cores.
/// In `auto` mode (`prove_parallel == 0`), liveness batches are capped to at
/// most 2 concurrent workers to prevent simultaneous `l2s` memory spikes.
pub(super) fn effective_parallel_workers(
    prove_parallel: usize,
    count: usize,
    has_liveness: bool,
) -> (usize, Option<usize>) {
    if count <= 1 || prove_parallel == 1 {
        return (1, None);
    }
    let cores = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1);
    let host_slots = informal_engine::ScheduleConfig::default_for_host().max_slots;
    let effective_budget = if host_slots == 0 {
        cores.max(1)
    } else {
        host_slots
    };
    let workers = if prove_parallel == 0 {
        if cores <= 1 {
            1
        } else {
            let w = (effective_budget / 2).clamp(1, 4).min(count);
            if has_liveness {
                w.min(2)
            } else {
                w
            }
        }
    } else {
        prove_parallel.min(count).max(1)
    };
    if workers <= 1 {
        (1, None)
    } else {
        (workers, Some((effective_budget / workers).max(1)))
    }
}

pub(super) fn budget_for(batch_deadline: Option<Instant>, cap: Duration) -> Option<Duration> {
    match batch_deadline {
        None => Some(cap),
        Some(dl) => {
            let rem = dl.saturating_duration_since(Instant::now());
            (!rem.is_zero()).then(|| cap.min(rem))
        }
    }
}

/// Wall-clock time remaining until `batch_deadline` (saturating at zero).
pub(super) fn remaining_batch(batch_deadline: Option<Instant>) -> Option<Duration> {
    batch_deadline.map(|dl| dl.saturating_duration_since(Instant::now()))
}

/// Per-property timeout cap for Pass 1 (`Effort::Low` sweep).
///
/// When `total_budget` is configured, reserves ~25% of the total batch budget
/// across all `n` targets (scaled by concurrent `workers`), clamped to
/// `[150ms, 2s]` and bounded by `time_limit`. Otherwise preserves the
/// single-property-limit heuristic `(time_limit / 10)` clamped to `[250ms, 2s]`.
pub(super) fn pass1_sweep_cap(
    total_budget: Option<Duration>,
    time_limit: Duration,
    n: usize,
    workers: usize,
) -> Duration {
    match total_budget {
        Some(total) => {
            let w = workers.max(1) as u32;
            let n = n.max(1) as u32;
            let fair = total.saturating_mul(w) / n;
            let floor = Duration::from_millis(150).min(fair.mul_f64(0.5));
            let scaled = total.mul_f64(0.25).saturating_mul(w) / n;
            scaled.clamp(floor, Duration::from_secs(2)).min(time_limit)
        }
        None => (time_limit / 10)
            .max(Duration::from_millis(250).min(time_limit / 2))
            .min(Duration::from_secs(2)),
    }
}

/// Per-property timeout cap for Pass 2 (`Effort::Standard.min(self.effort)` medium pass).
///
/// When `rem_batch` is active, allocates ~45% of remaining batch budget across
/// `pending` survivors (scaled by `workers`), clamped to `[2s, 20s]` and bounded
/// by `time_limit`.
pub(super) fn pass2_medium_cap(
    rem_batch: Option<Duration>,
    time_limit: Duration,
    pending: usize,
    workers: usize,
) -> Duration {
    match rem_batch {
        Some(rem) => {
            let w = workers.max(1) as u32;
            let p = pending.max(1) as u32;
            let fair = rem.saturating_mul(w) / p;
            let floor = Duration::from_secs(2).min(fair.mul_f64(0.5));
            let scaled = rem.mul_f64(0.45).saturating_mul(w) / p;
            scaled.clamp(floor, Duration::from_secs(20)).min(time_limit)
        }
        None => (time_limit / 3)
            .clamp(Duration::from_secs(2), Duration::from_secs(20))
            .min(time_limit),
    }
}

/// Fair-share per-property timeout cap for Pass 3 (`converge`) and constrained
/// single-pass batches so one hard property cannot starve remaining survivors.
pub(super) fn pass3_fair_cap(
    rem_batch: Option<Duration>,
    time_limit: Duration,
    spent: Duration,
    remaining_targets: usize,
    workers: usize,
) -> Duration {
    let rem_prop = time_limit
        .saturating_sub(spent)
        .max(Duration::from_millis(50).min(time_limit));
    match rem_batch {
        Some(rem) => {
            let share =
                rem.saturating_mul(workers.max(1) as u32) / (remaining_targets.max(1) as u32);
            share
                .min(rem_prop)
                .min(rem)
                .max(Duration::from_millis(50).min(rem))
        }
        None => rem_prop,
    }
}

/// Bounded timeout budget for environment consistency, precondition vacuity,
/// and witness cover checks: at most `min(10s, total_time_limit / 10, time_limit)`
/// intersected with remaining `batch_deadline`.
pub(super) fn vacuity_budget(
    total_time_limit: Option<Duration>,
    time_limit: Duration,
    batch_deadline: Option<Instant>,
) -> Option<Duration> {
    let base = match total_time_limit {
        Some(t) => Duration::from_secs(10).min(t / 10),
        None => Duration::from_secs(10),
    }
    .min(time_limit);
    if base.is_zero() {
        return None;
    }
    budget_for(batch_deadline, base)
}

/// Admission gate limiting concurrent target launches under memory pressure.
pub(super) struct AdmissionGate {
    in_flight: Mutex<usize>,
    cv: Condvar,
}

impl AdmissionGate {
    pub(super) fn new() -> Self {
        Self {
            in_flight: Mutex::new(0),
            cv: Condvar::new(),
        }
    }

    /// Acquire a dispatch permit using the live process memory reading.
    /// Returns `None` if `stop` is asserted or `batch_deadline` expires while waiting.
    pub(super) fn acquire<'a>(
        &'a self,
        stop: &AtomicBool,
        batch_deadline: Option<Instant>,
    ) -> Option<AdmissionPermit<'a>> {
        self.acquire_with(stop, batch_deadline, rss_pressure_high)
    }

    fn acquire_with<'a>(
        &'a self,
        stop: &AtomicBool,
        batch_deadline: Option<Instant>,
        is_high: impl Fn() -> bool,
    ) -> Option<AdmissionPermit<'a>> {
        let mut active = self.in_flight.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            if stop.load(Ordering::SeqCst) || batch_deadline.is_some_and(|dl| Instant::now() >= dl)
            {
                return None;
            }
            if *active == 0 || !is_high() {
                *active += 1;
                return Some(AdmissionPermit { gate: self });
            }
            let (guard, _) = self
                .cv
                .wait_timeout(active, Duration::from_millis(25))
                .unwrap_or_else(|p| p.into_inner());
            active = guard;
        }
    }
}

/// RAII permit decremented automatically when a parallel property worker finishes.
pub(super) struct AdmissionPermit<'a> {
    gate: &'a AdmissionGate,
}

impl Drop for AdmissionPermit<'_> {
    fn drop(&mut self) {
        let mut active = self
            .gate
            .in_flight
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        *active = active.saturating_sub(1);
        self.gate.cv.notify_all();
    }
}

pub(super) fn rss_pressure_high() -> bool {
    rss_pressure_exceeds(
        informal_engine::memory::usage_bytes(),
        informal_engine::memory::budget(),
    )
}

/// Pure threshold check: true when `budget > 0` and `usage >= 65% of budget`.
pub(super) fn rss_pressure_exceeds(usage: Option<u64>, budget: u64) -> bool {
    if budget == 0 {
        return false;
    }
    let Some(u) = usage else {
        return false;
    };
    u128::from(u) * 100 >= u128::from(budget) * BACKPRESSURE_PCT
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Arc;

    #[test]
    fn threshold_triggers_at_65_percent_of_active_budget() {
        assert!(!rss_pressure_exceeds(Some(u64::MAX), 0));
        assert!(!rss_pressure_exceeds(None, 1000));
        assert!(!rss_pressure_exceeds(Some(649), 1000));
        assert!(rss_pressure_exceeds(Some(650), 1000));
        assert!(rss_pressure_exceeds(Some(900), 1000));
    }

    #[test]
    fn auto_liveness_workers_capped_at_two() {
        let (live_w, _) = effective_parallel_workers(0, 10, true);
        assert!(
            live_w <= 2,
            "auto liveness workers must be <= 2, got {live_w}"
        );
        let (seq_w, seq_slots) = effective_parallel_workers(1, 10, true);
        assert_eq!((seq_w, seq_slots), (1, None));
        let (explicit_w, _) = effective_parallel_workers(3, 10, true);
        assert_eq!(explicit_w, 3);
    }

    #[test]
    fn gate_serializes_under_pressure_while_preserving_forward_progress() {
        let gate = Arc::new(AdmissionGate::new());
        let stop = Arc::new(AtomicBool::new(false));
        let concurrent = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));

        // Always report high memory pressure: workers must still complete one at a time.
        std::thread::scope(|sc| {
            for _ in 0..4 {
                let g = gate.clone();
                let st = stop.clone();
                let c = concurrent.clone();
                let p = peak.clone();
                sc.spawn(move || {
                    let _permit = g.acquire_with(&st, None, || true).expect("admitted");
                    let cur = c.fetch_add(1, Ordering::SeqCst) + 1;
                    p.fetch_max(cur, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(15));
                    c.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        assert_eq!(peak.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn staged_budget_helpers_enforce_bounds_and_fair_share() {
        // Pass 1: total_budget = 40s, n = 100, workers = 1 -> 10s/100 = 100ms -> clamped to 150ms.
        assert_eq!(
            pass1_sweep_cap(
                Some(Duration::from_secs(40)),
                Duration::from_secs(3600),
                100,
                1
            ),
            Duration::from_millis(150)
        );
        // Pass 1 without total_budget preserves existing heuristic.
        assert_eq!(
            pass1_sweep_cap(None, Duration::from_secs(3600), 10, 1),
            Duration::from_secs(2)
        );
        assert_eq!(
            pass1_sweep_cap(None, Duration::from_secs(1), 10, 1),
            Duration::from_millis(250)
        );

        // Pass 2: rem = 20s, pending = 3, workers = 1 -> 9s / 3 = 3s.
        assert_eq!(
            pass2_medium_cap(Some(Duration::from_secs(20)), Duration::from_secs(60), 3, 1),
            Duration::from_secs(3)
        );
        // Pass 2 without rem_batch: (time_limit / 3) clamped to [2s, 20s].
        assert_eq!(
            pass2_medium_cap(None, Duration::from_secs(300), 5, 1),
            Duration::from_secs(20)
        );

        // Pass 3: rem = 10s, 4 remaining targets, 1 worker -> 2.5s fair share (prevents starvation).
        assert_eq!(
            pass3_fair_cap(
                Some(Duration::from_secs(10)),
                Duration::from_secs(60),
                Duration::from_secs(1),
                4,
                1
            ),
            Duration::from_millis(2500)
        );
        // Last survivor gets full remaining batch (capped by rem_prop).
        assert_eq!(
            pass3_fair_cap(
                Some(Duration::from_secs(10)),
                Duration::from_secs(60),
                Duration::from_secs(1),
                1,
                1
            ),
            Duration::from_secs(10)
        );

        // Vacuity cap: min(10s, total/10, time_limit).
        let dl = Instant::now() + Duration::from_secs(30);
        let vb = vacuity_budget(
            Some(Duration::from_secs(20)),
            Duration::from_secs(3600),
            Some(dl),
        )
        .unwrap();
        assert_eq!(vb, Duration::from_secs(2));
        let vb_unbounded = vacuity_budget(None, Duration::from_secs(3600), None).unwrap();
        assert_eq!(vb_unbounded, Duration::from_secs(10));
        let expired = Instant::now() - Duration::from_millis(1);
        assert!(vacuity_budget(
            Some(Duration::from_secs(20)),
            Duration::from_secs(60),
            Some(expired)
        )
        .is_none());

        // Tight total_time_limit floor scaling prevents Pass 1 / Pass 2 starvation
        // when `n` is large relative to the batch budget.
        let p1_tight = pass1_sweep_cap(
            Some(Duration::from_secs(2)),
            Duration::from_secs(60),
            100,
            1,
        );
        assert_eq!(p1_tight, Duration::from_millis(10));
        assert!(p1_tight * 100 <= Duration::from_secs(2));

        let p2_tight =
            pass2_medium_cap(Some(Duration::from_secs(5)), Duration::from_secs(60), 20, 1);
        assert_eq!(p2_tight, Duration::from_millis(125));
        assert!(p2_tight * 20 <= Duration::from_secs(5));
    }
}
