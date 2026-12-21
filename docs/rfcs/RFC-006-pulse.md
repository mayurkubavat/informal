# RFC-006: `Pulse` — Online Progress-Telemetry Portfolio Controller

- **Status:** Implemented (`v0.3.0-dev`, opt-in via `INFORMAL_PULSE=1` / `ScheduleConfig::with_pulse(true)`)
- **Target Release:** `v0.3.0`
- **Crate / Path:** `informal-pulse` (`engines/meta/pulse/`) + integration in `informal-engine`
- **CLI / Paper ID:** `pulse` (`Pulse`)
- **Depends on:** `informal-engine` (`portfolio.rs`, `learned.rs`, `memory.rs`)

---

## 1. Problem Statement

Empirical telemetry from InFormal's `v0.2.1` 649-model HWMCC campaign exposes a clear **static-schedule gap**:
- `inhouse` (`434/649`), `core6p2` (`432/649`), and `23b7904 core6` (`432/649`) combine to a **virtual-best solver (VBS) of `443/649`** — **`+9` models lost purely to static wave timing and CPU/RAM contention**.
- Meanwhile, five statically scheduled engines (`ic3-inn`, `bdd`, `car`, `bcar`, `swarm`) consumed CPU cores and memory across all 649 runs while contributing **`0 / 434` unique wins**.

Static wave timers in `engines/core/engine/src/learned.rs` cannot tell whether a running `ic3-mt` worker is making steady frame progress or thrashing on a deep obligation blowup, nor whether `bmc-65` is advancing smoothly or stuck on a single SAT call.

---

## 2. Design

Replace fixed wave timers with **Pulse**, a lightweight online progress-telemetry monitor (`~500 ms` control tick) driven by structured heartbeats already emitted through `informal-engine`:

### 2.1 Per-Engine Telemetry Metrics
Every engine updates an atomic/lock-free `EngineTelemetry` struct:
- **IC3 / GLA / Cone-IC3:** `frame_depth`, `frames_per_sec`, `blocked_cubes`, `active_obligations`, `sat_calls_per_sec`, `lemma_hub_exports`.
- **BMC / kInd / IMC:** `unroll_depth`, `depth_velocity`, `clause_count`, `last_step_ms`.
- **All engines:** per-worker RSS & `rss_slope_mb_per_sec`, CPU utilization, and `stalled_secs` (time since last monotonic progress event).

### 2.2 Dynamic Resource Reallocation Policy
1. **Stall & balloon detection:**
   - Suspend (or gracefully cancel) any worker whose `rss_slope` projects an OOM breach within 10 s under the active memory budget (`--mem-gb`), freeing RAM before the cgroup/budget killer terminates healthy workers.
   - Demote or suspend niche engines (`bdd`, `imc`, `car`) early if they show zero progress after a short probe window (e.g., 5–10 s), rather than burning a full core for 300 s.
2. **Adaptive escalation on primary stall:**
   - Start lean (core high-yield workers: `ic3-mt`, `kind-inv`, `bmc`, `bmc-s65` — matching the low-contention strength of `core6`).
   - Only when `ic3-mt` exhibits sustained obligation blowup or zero frame advance for `T_stall`, dynamically spawn backup specialists (`gla`, diverse-seed `ic3`, `imc`, `fcar`, or `ic3-sim`) onto the reclaimed cores, feeding them any already-proved lemmas from `LemmaHub`.
3. **Deterministic replay mode:** Log every scheduling decision (`t_ms`, telemetry snapshot, action) when `INFORMAL_PULSE_TRACE=1` so portfolio regressions are 100% reproducible.

---

## 3. Soundness & Certification

- **Zero TCB impact:** `Pulse` only schedules, pauses, and reallocates engine workers. Every verdict still passes `informal-cert` and Certifaiger / `aigsim` / `BtorSim` unchanged.

---

## 4. Verification & Benchmark Exit Criteria

1. Deterministic unit tests in `informal-pulse` simulating stalled IC3, ballooning BMC RSS, and early niche-engine retirement via mock `EngineTelemetry` streams.
2. Full HWMCC'24+'25 A/B comparison against `v0.2.1` static staged waves (`inhouse` `434/649`, `core6` `432/649`) under identical `300 s` / `14 GB` caps.
3. **Target:** Close at least half the VBS gap (`>= 439/649` solved), cut mean memory peaks by `>= 20%`, and achieve `0` OOM-killed portfolios and `0` Certifaiger rejections.
