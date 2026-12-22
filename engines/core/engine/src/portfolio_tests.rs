use super::*;
use crate::{Capabilities, ModelFormat};
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

/// Test engine: sleeps `delay_ms` in small steps, honoring cancel.
struct Fake {
    name: &'static str,
    delay_ms: u64,
    verdict: Verdict,
}

impl Engine for Fake {
    fn name(&self) -> &str {
        self.name
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            formats: vec![ModelFormat::Btor2],
            ..Default::default()
        }
    }
    fn check(&self, _req: &CheckRequest, ctx: &RunContext) -> anyhow::Result<EngineResult> {
        if self.name == "broken" {
            anyhow::bail!("cannot start");
        }
        let t = Instant::now();
        ctx.report(Progress {
            engine: self.name.into(),
            bound: Some(3),
            note: String::new(),
            output: None,
        });
        while t.elapsed() < Duration::from_millis(self.delay_ms) {
            if ctx.should_stop() {
                let reason = ctx.stop_reason().to_string();
                return Ok(EngineResult {
                    engine: self.name.into(),
                    verdict: Verdict::Unknown { reason },
                    wall_ms: t.elapsed().as_millis(),
                    witness: None,
                    certificate: None,
                });
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(EngineResult {
            engine: self.name.into(),
            verdict: self.verdict.clone(),
            wall_ms: t.elapsed().as_millis(),
            witness: None,
            certificate: None,
        })
    }
}

struct CountingFake {
    name: &'static str,
    delay_ms: u64,
    verdict: Verdict,
    slots: u8,
    launched: Arc<AtomicUsize>,
    concurrent: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
}

impl Engine for CountingFake {
    fn name(&self) -> &str {
        self.name
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            formats: vec![ModelFormat::Btor2],
            worker_slots: self.slots,
            ..Default::default()
        }
    }
    fn check(&self, _req: &CheckRequest, ctx: &RunContext) -> anyhow::Result<EngineResult> {
        let slots = usize::from(self.slots.max(1));
        self.launched.fetch_add(1, Ordering::SeqCst);
        let now = self.concurrent.fetch_add(slots, Ordering::SeqCst) + slots;
        self.peak.fetch_max(now, Ordering::SeqCst);
        let t = Instant::now();
        let mut verdict = self.verdict.clone();
        while t.elapsed() < Duration::from_millis(self.delay_ms) {
            if ctx.should_stop() {
                verdict = Verdict::Unknown {
                    reason: ctx.stop_reason().to_string(),
                };
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        self.concurrent.fetch_sub(slots, Ordering::SeqCst);
        Ok(EngineResult {
            engine: self.name.into(),
            verdict,
            wall_ms: t.elapsed().as_millis(),
            witness: None,
            certificate: None,
        })
    }
}

fn req() -> CheckRequest {
    CheckRequest::new(
        "m.btor2".into(),
        ModelFormat::Btor2,
        Duration::from_secs(10),
    )
}

#[test]
fn first_definitive_verdict_wins_and_cancels_the_rest() {
    let engines: Vec<Arc<dyn Engine>> = vec![
        Arc::new(Fake {
            name: "slow",
            delay_ms: 5_000,
            verdict: Verdict::Safe,
        }),
        Arc::new(Fake {
            name: "fast",
            delay_ms: 20,
            verdict: Verdict::Unsafe { depth: Some(7) },
        }),
    ];
    let o = run(&engines, &req(), None);
    assert_eq!(o.winner.as_ref().unwrap().engine, "fast");
    assert_eq!(verdict(&o), Verdict::Unsafe { depth: Some(7) });
    assert!(
        o.wall_ms < 2_000,
        "slow engine was not cancelled: {} ms",
        o.wall_ms
    );
    assert_eq!(o.runs.len(), 2);
}

#[test]
fn the_profile_records_each_engines_outcome_time_and_depth() {
    let engines: Vec<Arc<dyn Engine>> = vec![
        Arc::new(Fake {
            name: "slow",
            delay_ms: 5_000,
            verdict: Verdict::Safe,
        }),
        Arc::new(Fake {
            name: "fast",
            delay_ms: 20,
            verdict: Verdict::Unsafe { depth: Some(7) },
        }),
        Arc::new(Fake {
            name: "broken",
            delay_ms: 0,
            verdict: Verdict::Safe,
        }),
    ];
    let (tx, rx) = mpsc::channel();
    let o = run(&engines, &req(), Some(tx));
    let p: Vec<_> = o
        .profile
        .iter()
        .map(|r| (r.engine.as_str(), r.outcome, r.depth))
        .collect();
    assert_eq!(
        p,
        [
            ("slow", RunOutcome::Killed, Some(3)),
            ("fast", RunOutcome::Won, Some(7)),
            ("broken", RunOutcome::Error, None),
        ]
    );
    assert!(o.profile[1].ms >= 20 && o.profile[1].ms <= o.wall_ms);
    assert_eq!(rx.iter().filter(|p| p.bound == Some(3)).count(), 2);
    let json = serde_json::to_value(&o.profile[2]).unwrap();
    assert_eq!(
        json,
        serde_json::json!({"engine": "broken", "outcome": "error", "ms": o.profile[2].ms})
    );
}

#[test]
fn engines_out_of_time_are_timeouts() {
    let engines: Vec<Arc<dyn Engine>> = vec![Arc::new(Fake {
        name: "slow",
        delay_ms: 5_000,
        verdict: Verdict::Safe,
    })];
    let mut r = req();
    r.timeout = Duration::from_millis(50);
    let o = run(&engines, &r, None);
    assert_eq!(o.profile[0].outcome, RunOutcome::Timeout);
}

#[test]
fn a_stop_flag_cancels_the_run_and_is_left_alone() {
    let engines: Vec<Arc<dyn Engine>> = vec![Arc::new(Fake {
        name: "slow",
        delay_ms: 5_000,
        verdict: Verdict::Safe,
    })];
    let stop = AtomicBool::new(false);
    let o = std::thread::scope(|s| {
        s.spawn(|| {
            std::thread::sleep(Duration::from_millis(50));
            stop.store(true, Ordering::SeqCst);
        });
        run_until(&engines, &req(), None, Some(&stop))
    });
    assert!(o.winner.is_none());
    assert!(o.wall_ms < 2_000, "stop was not honoured: {} ms", o.wall_ms);
    assert!(matches!(verdict(&o), Verdict::Unknown { .. }));
    let stop = AtomicBool::new(false);
    let fast: Vec<Arc<dyn Engine>> = vec![Arc::new(Fake {
        name: "fast",
        delay_ms: 0,
        verdict: Verdict::Safe,
    })];
    run_until(&fast, &req(), None, Some(&stop));
    assert!(!stop.load(Ordering::SeqCst));
}

#[test]
fn contradicting_engines_are_flagged() {
    let engines: Vec<Arc<dyn Engine>> = vec![
        Arc::new(Fake {
            name: "a",
            delay_ms: 0,
            verdict: Verdict::Safe,
        }),
        Arc::new(Fake {
            name: "b",
            delay_ms: 0,
            verdict: Verdict::Unsafe { depth: None },
        }),
    ];
    let o = run(&engines, &req(), None);
    let definitive = o
        .runs
        .iter()
        .filter(|r| {
            r.as_ref()
                .map(|r| r.verdict.is_definitive())
                .unwrap_or(false)
        })
        .count();
    if definitive == 2 {
        assert_eq!(o.conflicts.len(), 1);
        assert!(matches!(verdict(&o), Verdict::Unknown { .. }));
    }
}

#[test]
fn skips_engines_that_cannot_read_the_format() {
    let engines: Vec<Arc<dyn Engine>> = vec![Arc::new(Fake {
        name: "btor-only",
        delay_ms: 0,
        verdict: Verdict::Safe,
    })];
    let mut r = req();
    r.format = ModelFormat::Aiger;
    let o = run(&engines, &r, None);
    assert!(o.runs.is_empty());
    assert!(matches!(verdict(&o), Verdict::Unknown { .. }));
}

#[test]
fn staged_wave_skips_delayed_engines_when_wave0_wins() {
    let w1_launched = Arc::new(AtomicUsize::new(0));
    let zero = Arc::new(AtomicUsize::new(0));
    let sched = vec![
        ScheduledEngine::immediate(Arc::new(Fake {
            name: "fast-w0",
            delay_ms: 20,
            verdict: Verdict::Safe,
        })),
        ScheduledEngine::delayed(
            Arc::new(CountingFake {
                name: "reserve-w1",
                delay_ms: 500,
                verdict: Verdict::Safe,
                slots: 1,
                launched: w1_launched.clone(),
                concurrent: zero.clone(),
                peak: zero,
            }),
            Duration::from_millis(500),
        ),
    ];
    let o = run_scheduled(
        &sched,
        &req(),
        None,
        None,
        None,
        ScheduleConfig::with_slots(4),
    );
    assert_eq!(verdict(&o), Verdict::Safe);
    assert_eq!(o.winner.as_ref().unwrap().engine, "fast-w0");
    assert_eq!(
        w1_launched.load(Ordering::SeqCst),
        0,
        "Wave-1 engine must never spawn when Wave 0 wins first"
    );
}

#[test]
fn staged_wave_launches_reserve_and_respects_slot_cap() {
    let launched = Arc::new(AtomicUsize::new(0));
    let conc = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let mk = |name: &'static str, delay_ms: u64, verdict: Verdict, slots: u8| {
        Arc::new(CountingFake {
            name,
            delay_ms,
            verdict,
            slots,
            launched: launched.clone(),
            concurrent: conc.clone(),
            peak: peak.clone(),
        }) as Arc<dyn Engine>
    };
    let sched = vec![
        ScheduledEngine::immediate(mk(
            "w0-heavy",
            60,
            Verdict::Unknown {
                reason: "gave up".into(),
            },
            2,
        )),
        ScheduledEngine::immediate(mk(
            "w0-light",
            500,
            Verdict::Unknown {
                reason: "slow".into(),
            },
            1,
        )),
        // Cannot launch until w0-heavy frees its 2 slots under max_slots=3.
        ScheduledEngine::delayed(
            mk("w1-winner", 20, Verdict::Safe, 2),
            Duration::from_millis(40),
        ),
    ];
    let o = run_scheduled(
        &sched,
        &req(),
        None,
        None,
        None,
        ScheduleConfig::with_slots(3),
    );
    assert_eq!(verdict(&o), Verdict::Safe);
    assert_eq!(o.winner.as_ref().unwrap().engine, "w1-winner");
    assert_eq!(launched.load(Ordering::SeqCst), 3);
    assert!(
        peak.load(Ordering::SeqCst) <= 3,
        "peak concurrent slots {} exceeded cap 3",
        peak.load(Ordering::SeqCst)
    );
}

#[test]
fn early_wave0_exhaustion_promotes_delayed_wave_immediately() {
    let sched = vec![
        ScheduledEngine::immediate(Arc::new(Fake {
            name: "w0-abort",
            delay_ms: 10,
            verdict: Verdict::Unknown {
                reason: "node cap".into(),
            },
        })),
        // Large delay: must be promoted immediately once w0-abort finishes.
        ScheduledEngine::delayed(
            Arc::new(Fake {
                name: "w1-fast",
                delay_ms: 15,
                verdict: Verdict::Safe,
            }),
            Duration::from_secs(5),
        ),
    ];
    let o = run_scheduled(
        &sched,
        &req(),
        None,
        None,
        None,
        ScheduleConfig::with_slots(4),
    );
    assert_eq!(verdict(&o), Verdict::Safe);
    assert_eq!(o.winner.as_ref().unwrap().engine, "w1-fast");
    assert!(
        o.wall_ms < 500,
        "must promote delayed wave when Wave 0 empties early, got {} ms",
        o.wall_ms
    );
}

struct CertFake {
    name: &'static str,
    format: ModelFormat,
    delay_ms: u64,
    verdict: Verdict,
    certificate: Option<Certificate>,
}

impl Engine for CertFake {
    fn name(&self) -> &str {
        self.name
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            formats: vec![self.format],
            ..Default::default()
        }
    }
    fn check(&self, _req: &CheckRequest, ctx: &RunContext) -> anyhow::Result<EngineResult> {
        let t = Instant::now();
        while t.elapsed() < Duration::from_millis(self.delay_ms) {
            if ctx.should_stop() {
                return Ok(EngineResult {
                    engine: self.name.into(),
                    verdict: Verdict::Unknown {
                        reason: ctx.stop_reason().into(),
                    },
                    wall_ms: t.elapsed().as_millis(),
                    witness: None,
                    certificate: None,
                });
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(EngineResult {
            engine: self.name.into(),
            verdict: self.verdict.clone(),
            wall_ms: t.elapsed().as_millis(),
            witness: None,
            certificate: self.certificate.clone(),
        })
    }
}

#[test]
fn require_cert_skips_uncertifiable_kind_and_waits_for_invariant() {
    let mut r = req();
    r.format = ModelFormat::Aiger;
    let sched = vec![
        ScheduledEngine::immediate(Arc::new(CertFake {
            name: "fast-kind-sp3",
            format: ModelFormat::Aiger,
            delay_ms: 10,
            verdict: Verdict::Safe,
            certificate: Some(Certificate::KInduction {
                k: 3,
                clauses: vec![],
                simple_path: true,
            }),
        })),
        ScheduledEngine::immediate(Arc::new(CertFake {
            name: "slow-ic3-inv",
            format: ModelFormat::Aiger,
            delay_ms: 60,
            verdict: Verdict::Safe,
            certificate: Some(Certificate::Invariant { clauses: vec![] }),
        })),
    ];
    let o = run_scheduled(
        &sched,
        &r,
        None,
        None,
        None,
        ScheduleConfig::with_slots(4).with_require_cert(true),
    );
    assert_eq!(verdict(&o), Verdict::Safe);
    assert_eq!(o.winner.as_ref().unwrap().engine, "slow-ic3-inv");
    assert!(o.conflicts.is_empty());
}

#[test]
fn require_cert_accepts_stutter_k1_simple_path() {
    let mut r = req();
    r.format = ModelFormat::Aiger;
    let sched = vec![
        ScheduledEngine::immediate(Arc::new(CertFake {
            name: "fast-kind-sp1",
            format: ModelFormat::Aiger,
            delay_ms: 10,
            verdict: Verdict::Safe,
            certificate: Some(Certificate::KInduction {
                k: 1,
                clauses: vec![],
                simple_path: true,
            }),
        })),
        ScheduledEngine::immediate(Arc::new(CertFake {
            name: "slow-ic3",
            format: ModelFormat::Aiger,
            delay_ms: 2_000,
            verdict: Verdict::Safe,
            certificate: Some(Certificate::Invariant { clauses: vec![] }),
        })),
    ];
    let o = run_scheduled(
        &sched,
        &r,
        None,
        None,
        None,
        ScheduleConfig::with_slots(4).with_require_cert(true),
    );
    assert_eq!(verdict(&o), Verdict::Safe);
    assert_eq!(o.winner.as_ref().unwrap().engine, "fast-kind-sp1");
    assert!(o.wall_ms < 1_000, "slow engine should be cancelled");
}

#[test]
fn require_cert_btor2_waits_for_trace_on_unsafe() {
    let sched = vec![
        ScheduledEngine::immediate(Arc::new(CertFake {
            name: "fast-no-trace",
            format: ModelFormat::Btor2,
            delay_ms: 10,
            verdict: Verdict::Unsafe { depth: Some(2) },
            certificate: None,
        })),
        ScheduledEngine::immediate(Arc::new(CertFake {
            name: "slow-with-trace",
            format: ModelFormat::Btor2,
            delay_ms: 60,
            verdict: Verdict::Unsafe { depth: Some(2) },
            certificate: Some(Certificate::Trace {
                init: "0".into(),
                inputs: vec!["1".into()],
            }),
        })),
    ];
    let o = run_scheduled(
        &sched,
        &req(),
        None,
        None,
        None,
        ScheduleConfig::with_slots(4).with_require_cert(true),
    );
    assert_eq!(verdict(&o), Verdict::Unsafe { depth: Some(2) });
    assert_eq!(o.winner.as_ref().unwrap().engine, "slow-with-trace");
}

#[test]
fn require_cert_flags_conflict_even_against_uncertifiable_run() {
    let mut r = req();
    r.format = ModelFormat::Aiger;
    let sched = vec![
        ScheduledEngine::immediate(Arc::new(CertFake {
            name: "uncert-safe",
            format: ModelFormat::Aiger,
            delay_ms: 10,
            verdict: Verdict::Safe,
            certificate: None,
        })),
        ScheduledEngine::immediate(Arc::new(CertFake {
            name: "cert-unsafe",
            format: ModelFormat::Aiger,
            delay_ms: 50,
            verdict: Verdict::Unsafe { depth: Some(1) },
            certificate: Some(Certificate::Trace {
                init: "".into(),
                inputs: vec!["0".into()],
            }),
        })),
    ];
    let o = run_scheduled(
        &sched,
        &r,
        None,
        None,
        None,
        ScheduleConfig::with_slots(4).with_require_cert(true),
    );
    assert_eq!(o.conflicts.len(), 1);
    assert!(matches!(verdict(&o), Verdict::Unknown { .. }));
}

#[test]
fn require_cert_upgrades_bulky_kind_to_compact_invariant_within_grace_window() {
    let mut r = req();
    r.format = ModelFormat::Aiger;
    let sched = vec![
        ScheduledEngine::immediate(Arc::new(CertFake {
            name: "bulky-kind",
            format: ModelFormat::Aiger,
            delay_ms: 10,
            verdict: Verdict::Safe,
            certificate: Some(Certificate::KInduction {
                k: 20,
                clauses: vec![],
                simple_path: false,
            }),
        })),
        ScheduledEngine::immediate(Arc::new(CertFake {
            name: "compact-ic3",
            format: ModelFormat::Aiger,
            delay_ms: 80,
            verdict: Verdict::Safe,
            certificate: Some(Certificate::Invariant { clauses: vec![] }),
        })),
    ];
    let o = run_scheduled(
        &sched,
        &r,
        None,
        None,
        None,
        ScheduleConfig::with_slots(4).with_require_cert(true),
    );
    assert_eq!(verdict(&o), Verdict::Safe);
    assert_eq!(o.winner.as_ref().unwrap().engine, "compact-ic3");
}

#[test]
fn require_cert_keeps_bulky_kind_when_no_compact_invariant_arrives() {
    let mut r = req();
    r.format = ModelFormat::Aiger;
    r.timeout = Duration::from_millis(800);
    let sched = vec![
        ScheduledEngine::immediate(Arc::new(CertFake {
            name: "bulky-kind",
            format: ModelFormat::Aiger,
            delay_ms: 10,
            verdict: Verdict::Safe,
            certificate: Some(Certificate::KInduction {
                k: 20,
                clauses: vec![],
                simple_path: false,
            }),
        })),
        ScheduledEngine::immediate(Arc::new(CertFake {
            name: "slow-ic3",
            format: ModelFormat::Aiger,
            delay_ms: 1_500,
            verdict: Verdict::Safe,
            certificate: Some(Certificate::Invariant { clauses: vec![] }),
        })),
    ];
    let o = run_scheduled(
        &sched,
        &r,
        None,
        None,
        None,
        ScheduleConfig::with_slots(4).with_require_cert(true),
    );
    assert_eq!(verdict(&o), Verdict::Safe);
    assert_eq!(o.winner.as_ref().unwrap().engine, "bulky-kind");
}

#[test]
fn pulse_retires_stalled_specialist_and_promotes_delayed_reserve_early() {
    let launched_bdd = Arc::new(AtomicUsize::new(0));
    let launched_gla = Arc::new(AtomicUsize::new(0));
    let concurrent = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));

    // Wave 0: primary ic3-mt (1 slot) stalls without progress, specialist bdd (1 slot) stalls.
    // Reserve: gla delayed by 60 s statically, but solves in 15 ms once Pulse promotes it.
    let sched = vec![
        ScheduledEngine::immediate(Arc::new(CountingFake {
            name: "informal-ic3-mt",
            delay_ms: 5_000,
            verdict: Verdict::Safe,
            slots: 1,
            launched: Arc::new(AtomicUsize::new(0)),
            concurrent: concurrent.clone(),
            peak: peak.clone(),
        })),
        ScheduledEngine::immediate(Arc::new(CountingFake {
            name: "informal-bdd",
            delay_ms: 5_000,
            verdict: Verdict::Safe,
            slots: 1,
            launched: launched_bdd.clone(),
            concurrent: concurrent.clone(),
            peak: peak.clone(),
        })),
        ScheduledEngine::delayed(
            Arc::new(CountingFake {
                name: "informal-gla",
                delay_ms: 15,
                verdict: Verdict::Safe,
                slots: 1,
                launched: launched_gla.clone(),
                concurrent,
                peak,
            }),
            Duration::from_secs(60),
        ),
    ];

    let policy = informal_pulse::PulsePolicy {
        tick_ms: 20,
        mem_budget_mb: None,
        niche_probe_ms: 40,
        primary_stall_ms: 80,
        trace_enabled: true,
        ..informal_pulse::PulsePolicy::default()
    };
    let o = run_scheduled_with_pulse(
        &sched,
        &req(),
        None,
        None,
        None,
        ScheduleConfig::with_slots(2).with_pulse(true),
        Some(policy),
    );
    assert_eq!(verdict(&o), Verdict::Safe);
    assert_eq!(o.winner.as_ref().unwrap().engine, "informal-gla");
    assert_eq!(launched_bdd.load(Ordering::SeqCst), 1);
    assert_eq!(launched_gla.load(Ordering::SeqCst), 1);
    assert!(
        o.wall_ms < 2_000,
        "Pulse should promote reserve well before its 60 s static delay (took {} ms)",
        o.wall_ms
    );
}

#[test]
fn require_cert_btor2_skips_uncertified_safe_and_waits_for_certificate() {
    let sched = vec![
        ScheduledEngine::immediate(Arc::new(CertFake {
            name: "fast-no-cert",
            format: ModelFormat::Btor2,
            delay_ms: 10,
            verdict: Verdict::Safe,
            certificate: None,
        })),
        ScheduledEngine::immediate(Arc::new(CertFake {
            name: "slow-with-inv",
            format: ModelFormat::Btor2,
            delay_ms: 60,
            verdict: Verdict::Safe,
            certificate: Some(Certificate::Invariant { clauses: vec![] }),
        })),
    ];
    let o = run_scheduled(
        &sched,
        &req(),
        None,
        None,
        None,
        ScheduleConfig::with_slots(4).with_require_cert(true),
    );
    assert_eq!(verdict(&o), Verdict::Safe);
    assert_eq!(o.winner.as_ref().unwrap().engine, "slow-with-inv");
    assert!(o.conflicts.is_empty());
}

#[test]
fn require_cert_allows_btor2_liveness_safe_without_witness_but_blocks_on_aiger() {
    struct LiveFake {
        name: &'static str,
        format: ModelFormat,
    }
    impl Engine for LiveFake {
        fn name(&self) -> &str {
            self.name
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                formats: vec![self.format],
                proves: true,
                liveness: true,
                kind: EngineKind::Liveness,
                certifies: true,
                ..Default::default()
            }
        }
        fn check(&self, _req: &CheckRequest, _ctx: &RunContext) -> anyhow::Result<EngineResult> {
            Ok(EngineResult {
                engine: self.name.into(),
                verdict: Verdict::Safe,
                wall_ms: 1,
                witness: None,
                certificate: None,
            })
        }
    }

    // On BTOR2, a certifying liveness engine proving Safe without a safety witness is accepted.
    let sched_btor = vec![ScheduledEngine::immediate(Arc::new(LiveFake {
        name: "live-btor",
        format: ModelFormat::Btor2,
    }))];
    let o_btor = run_scheduled(
        &sched_btor,
        &req(),
        None,
        None,
        None,
        ScheduleConfig::with_slots(2).with_require_cert(true),
    );
    assert_eq!(verdict(&o_btor), Verdict::Safe);
    assert_eq!(o_btor.winner.as_ref().unwrap().engine, "live-btor");

    // On AIGER, require_cert still requires an externally checkable Certifaiger witness.
    let mut r_aig = req();
    r_aig.format = ModelFormat::Aiger;
    let sched_aig = vec![
        ScheduledEngine::immediate(Arc::new(LiveFake {
            name: "live-aig-no-cert",
            format: ModelFormat::Aiger,
        })),
        ScheduledEngine::immediate(Arc::new(CertFake {
            name: "ic3-aig-with-cert",
            format: ModelFormat::Aiger,
            delay_ms: 40,
            verdict: Verdict::Safe,
            certificate: Some(Certificate::Invariant { clauses: vec![] }),
        })),
    ];
    let o_aig = run_scheduled(
        &sched_aig,
        &r_aig,
        None,
        None,
        None,
        ScheduleConfig::with_slots(2).with_require_cert(true),
    );
    assert_eq!(verdict(&o_aig), Verdict::Safe);
    assert_eq!(o_aig.winner.as_ref().unwrap().engine, "ic3-aig-with-cert");
}
