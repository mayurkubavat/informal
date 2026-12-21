//! Per-worker progress and resource telemetry primitives for `Pulse`.

use serde::{Deserialize, Serialize};

/// Scheduling role used by [`crate::PulseController`] to prioritize retention
/// and escalation decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineRole {
    /// Core unbounded safety workhorses (`ic3-mt`, `ic3`, `orbit`, `split`).
    Primary,
    /// Complementary provers (`kind`, `kind-ic3`, `wkind`).
    Secondary,
    /// High-variance specialists (`gla`, `imc`, `car`, `bcar`, `bdd`, `ic3-inn`, `ic3sa`).
    Specialist,
    /// Bounded bug hunters and fuzzers (`bmc`, `bmc-10`, `bmc-65`, `swarm`, `wbmc`).
    BugHunter,
}

impl EngineRole {
    /// Classify an engine name (supports both bare IDs and legacy `informal-*` names).
    pub fn classify(name: &str) -> Self {
        let bare = name.strip_prefix("informal-").unwrap_or(name);
        match bare {
            "ic3-mt" | "ic3" | "ic3-cadical" | "orbit" | "split" | "cone" => Self::Primary,
            "kind" | "kind-ic3" | "kind-inv" | "wkind" | "klive" | "rlive" => Self::Secondary,
            "bmc" | "bmc-10" | "bmc-65" | "bmc-s10" | "bmc-s65" | "swarm" | "ic3-sim" | "wbmc" => {
                Self::BugHunter
            }
            _ => Self::Specialist,
        }
    }
}

/// Live progress and memory telemetry tracked for one portfolio worker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkerTelemetry {
    /// Engine name or unique worker identifier.
    pub engine: String,
    /// Scheduling role assigned to this engine.
    pub role: EngineRole,
    /// CPU slot count reserved by this worker (always `>= 1`).
    pub slots: usize,
    /// Portfolio timestamp in milliseconds when the worker started.
    pub started_ms: u64,
    /// Portfolio timestamp in milliseconds of the last monotonic bound advance.
    pub last_progress_ms: u64,
    /// Highest reported verification bound (IC3 frame or BMC depth).
    pub bound: u32,
    /// Whether this worker has reported at least one bound update.
    pub progressed: bool,
    /// Most recently reported active proof-obligation count.
    pub obligations: u32,
    /// Most recently observed resident set size in MB (always finite and non-negative).
    pub rss_mb: f64,
    /// Portfolio timestamp in milliseconds of the latest accepted RSS sample.
    pub last_rss_ms: u64,
    /// Exponentially smoothed memory growth rate (MB/s).
    pub rss_slope_mb_per_sec: f64,
    /// Whether the worker is still running (cleared by `mark_finished`).
    pub active: bool,
    /// Whether the controller has issued a suspension action for this worker.
    pub suspended: bool,
}

impl WorkerTelemetry {
    /// Create initial telemetry when a worker starts at `now_ms`.
    pub fn new(engine: impl Into<String>, slots: usize, now_ms: u64) -> Self {
        let engine = engine.into();
        let role = EngineRole::classify(&engine);
        Self {
            engine,
            role,
            slots: slots.max(1),
            started_ms: now_ms,
            last_progress_ms: now_ms,
            bound: 0,
            progressed: false,
            obligations: 0,
            rss_mb: 0.0,
            last_rss_ms: now_ms,
            rss_slope_mb_per_sec: 0.0,
            active: true,
            suspended: false,
        }
    }

    /// Record a new progress heartbeat (`bound` = IC3 frame / BMC depth).
    pub fn record_progress(&mut self, now_ms: u64, bound: Option<u32>, obligations: Option<u32>) {
        if let Some(b) = bound {
            if !self.progressed || b > self.bound {
                self.bound = b;
                self.progressed = true;
                self.last_progress_ms = now_ms;
            }
        }
        if let Some(ob) = obligations {
            self.obligations = ob;
        }
    }

    /// Record a new RSS sample (in MB) and update the smoothed growth slope.
    ///
    /// Ignores non-finite (`NaN`/infinity) or negative RSS values and out-of-order
    /// timestamps (`now_ms < self.last_rss_ms`).
    pub fn record_rss(&mut self, now_ms: u64, rss_mb: f64) {
        if !rss_mb.is_finite() || rss_mb < 0.0 || now_ms < self.last_rss_ms {
            return;
        }
        if now_ms > self.last_rss_ms && self.rss_mb > 0.0 {
            let dt_secs = (now_ms - self.last_rss_ms) as f64 / 1000.0;
            let inst_slope = (rss_mb - self.rss_mb) / dt_secs;
            if inst_slope.is_finite() {
                // Smooth with alpha = 0.5 to avoid single-tick GC/allocation jitter.
                self.rss_slope_mb_per_sec = if self.rss_slope_mb_per_sec == 0.0 {
                    inst_slope
                } else {
                    0.5 * inst_slope + 0.5 * self.rss_slope_mb_per_sec
                };
            }
        }
        self.rss_mb = rss_mb;
        self.last_rss_ms = now_ms;
    }

    /// Milliseconds elapsed since the last monotonic progress update.
    pub fn stalled_ms(&self, now_ms: u64) -> u64 {
        now_ms.saturating_sub(self.last_progress_ms)
    }

    /// Projected RSS (in MB) `horizon_secs` from now using non-negative growth slope.
    pub fn projected_rss_mb(&self, horizon_secs: f64) -> f64 {
        let horizon = if horizon_secs.is_finite() {
            horizon_secs.max(0.0)
        } else {
            0.0
        };
        let slope = if self.rss_slope_mb_per_sec.is_finite() {
            self.rss_slope_mb_per_sec.max(0.0)
        } else {
            0.0
        };
        self.rss_mb + slope * horizon
    }
}
