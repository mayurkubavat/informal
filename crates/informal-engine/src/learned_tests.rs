use super::*;
use crate::{Capabilities, CheckRequest, EngineResult, ModelFormat, RunContext, Verdict};

struct Stub {
    name: &'static str,
    caps: Capabilities,
}

impl Engine for Stub {
    fn name(&self) -> &str {
        self.name
    }
    fn capabilities(&self) -> Capabilities {
        self.caps.clone()
    }
    fn check(&self, _req: &CheckRequest, _ctx: &RunContext) -> anyhow::Result<EngineResult> {
        Ok(EngineResult {
            engine: self.name.into(),
            verdict: Verdict::Unknown {
                reason: "stub".into(),
            },
            wall_ms: 0,
            witness: None,
            certificate: None,
        })
    }
}

fn stub_with(
    name: &'static str,
    domain: EngineDomain,
    kind: EngineKind,
    proves: bool,
    min_effort: Effort,
    slots: u8,
) -> Arc<dyn Engine> {
    Arc::new(Stub {
        name,
        caps: Capabilities {
            formats: vec![ModelFormat::Aiger, ModelFormat::Btor2],
            proves,
            finds_bugs: true,
            domain,
            kind,
            min_effort,
            worker_slots: slots,
            multi_worker: slots > 1,
            ..Default::default()
        },
    })
}

#[test]
fn builtin_model_round_trips_json_and_preserves_complementarity() {
    let m = builtin_model();
    let json = serde_json::to_string(&m).unwrap();
    let m2 = SelectorModel::from_json_str(&json).unwrap();
    assert_eq!(m2.version, 1);
    assert_eq!(m2.weights.len(), 18);

    let pool = vec![
        stub_with(
            "informal-ic3-mt",
            EngineDomain::BitLevel,
            EngineKind::Ic3,
            true,
            Effort::Standard,
            4,
        ),
        stub_with(
            "informal-ic3",
            EngineDomain::BitLevel,
            EngineKind::Ic3,
            true,
            Effort::Low,
            1,
        ),
        stub_with(
            "informal-kind-ic3",
            EngineDomain::BitLevel,
            EngineKind::Hybrid,
            true,
            Effort::High,
            1,
        ),
        stub_with(
            "informal-gla",
            EngineDomain::BitLevel,
            EngineKind::Hybrid,
            true,
            Effort::Standard,
            1,
        ),
        stub_with(
            "informal-kind",
            EngineDomain::BitLevel,
            EngineKind::KInduction,
            true,
            Effort::Low,
            1,
        ),
        stub_with(
            "informal-bcar",
            EngineDomain::BitLevel,
            EngineKind::Car,
            true,
            Effort::Standard,
            1,
        ),
        stub_with(
            "informal-imc",
            EngineDomain::BitLevel,
            EngineKind::Interpolation,
            true,
            Effort::Standard,
            1,
        ),
        stub_with(
            "informal-bmc",
            EngineDomain::BitLevel,
            EngineKind::Bmc,
            false,
            Effort::Low,
            1,
        ),
        stub_with(
            "informal-bmc-10",
            EngineDomain::BitLevel,
            EngineKind::Bmc,
            false,
            Effort::Standard,
            1,
        ),
        stub_with(
            "informal-swarm",
            EngineDomain::BitLevel,
            EngineKind::Swarm,
            false,
            Effort::Standard,
            1,
        ),
    ];

    // Huge RISC-V-like cone: cap=6 must include a prover, BOTH step-1 and
    // jump-step BMC, and avoid letting 4-slot ic3-mt starve Wave 0.
    let huge = Features {
        nodes: 1_109_978,
        inputs: 14_000,
        states: 189_026,
        state_bits: 189_026,
        bad: 1,
        constraints: 18,
        max_width: 1,
        ..Default::default()
    };
    let cap = size_aware_slot_cap(12, &huge, Effort::Standard);
    assert_eq!(cap, 6);
    let (w0, w1) = m2.rank_and_partition(&pool, &huge, cap);
    let slots: usize = w0.iter().map(|e| e.capabilities().slots()).sum();
    assert!(slots <= cap, "Wave 0 used {slots} > cap {cap}");
    assert!(w0.iter().any(|e| e.capabilities().proves));
    assert!(w0.iter().any(|e| e.name() == "informal-bmc"));
    assert!(w0.iter().any(|e| e.name() == "informal-bmc-10"));
    assert!(w0.iter().any(|e| e.name() == "informal-gla"));
    assert!(!w1.is_empty(), "overflow engines must queue in Wave 1");

    // Wide BV Btor2 cone: word-level and bit-level engines coexist without
    // suppressing each other across domains.
    let mut bv_pool = pool;
    bv_pool.push(stub_with(
        "informal-wkind",
        EngineDomain::WordLevel,
        EngineKind::KInduction,
        true,
        Effort::Standard,
        1,
    ));
    bv_pool.push(stub_with(
        "informal-ic3sa",
        EngineDomain::WordLevel,
        EngineKind::Ic3,
        true,
        Effort::Standard,
        1,
    ));
    bv_pool.push(stub_with(
        "informal-wbmc",
        EngineDomain::WordLevel,
        EngineKind::Bmc,
        false,
        Effort::Low,
        1,
    ));
    let wide_bv = Features {
        nodes: 34,
        inputs: 3,
        states: 5,
        state_bits: 320,
        bad: 1,
        arith_ops: 8,
        max_width: 64,
        ..Default::default()
    };
    let (bv_w0, _) = m2.rank_and_partition(&bv_pool, &wide_bv, 10);
    assert!(bv_w0
        .iter()
        .any(|e| e.capabilities().domain == EngineDomain::WordLevel));
    assert!(bv_w0.iter().any(|e| e.name() == "informal-bmc-10"));
}

#[test]
fn size_aware_cap_scales_with_model_size_and_effort() {
    let small = Features {
        nodes: 3_000,
        states: 100,
        state_bits: 100,
        ..Default::default()
    };
    let huge = Features {
        nodes: 900_000,
        states: 180_000,
        state_bits: 180_000,
        ..Default::default()
    };
    assert_eq!(size_aware_slot_cap(12, &small, Effort::Standard), 10);
    assert_eq!(size_aware_slot_cap(12, &huge, Effort::Standard), 6);
    assert_eq!(size_aware_slot_cap(12, &huge, Effort::High), 8);
    assert_eq!(size_aware_slot_cap(0, &huge, Effort::Standard), 0);

    let pals = Features {
        nodes: 1_575_000,
        states: 500,
        state_bits: 500,
        ..Default::default()
    };
    let mega = Features {
        nodes: 2_350_000,
        states: 261,
        state_bits: 261,
        ..Default::default()
    };
    assert_eq!(size_aware_slot_cap(12, &pals, Effort::Standard), 3);
    assert_eq!(size_aware_slot_cap(12, &mega, Effort::Standard), 2);
    assert_eq!(size_aware_slot_cap(12, &mega, Effort::High), 3);
    let giant = Features {
        nodes: 4_061_000,
        states: 229,
        state_bits: 229,
        ..Default::default()
    };
    assert_eq!(size_aware_slot_cap(12, &giant, Effort::Standard), 1);
}

#[test]
fn medium_cone_wave0_includes_ic3_mt_and_mega_cone_sheds_heavy_engines() {
    let pool = vec![
        stub_with(
            "informal-ic3-mt",
            EngineDomain::BitLevel,
            EngineKind::Ic3,
            true,
            Effort::Standard,
            4,
        ),
        stub_with(
            "informal-ic3",
            EngineDomain::BitLevel,
            EngineKind::Ic3,
            true,
            Effort::Low,
            1,
        ),
        stub_with(
            "informal-kind-ic3",
            EngineDomain::BitLevel,
            EngineKind::Hybrid,
            true,
            Effort::High,
            1,
        ),
        stub_with(
            "informal-gla",
            EngineDomain::BitLevel,
            EngineKind::Hybrid,
            true,
            Effort::Standard,
            1,
        ),
        stub_with(
            "informal-kind",
            EngineDomain::BitLevel,
            EngineKind::KInduction,
            true,
            Effort::Low,
            1,
        ),
        stub_with(
            "informal-bcar",
            EngineDomain::BitLevel,
            EngineKind::Car,
            true,
            Effort::Standard,
            1,
        ),
        stub_with(
            "informal-bmc",
            EngineDomain::BitLevel,
            EngineKind::Bmc,
            false,
            Effort::Low,
            1,
        ),
        stub_with(
            "informal-bmc-10",
            EngineDomain::BitLevel,
            EngineKind::Bmc,
            false,
            Effort::Standard,
            1,
        ),
    ];
    let med = Features {
        nodes: 68_475,
        inputs: 487,
        states: 6_707,
        state_bits: 6_707,
        bad: 1,
        constraints: 18,
        ..Default::default()
    };
    let plan = plan_sequential_safety(&pool, &med, Effort::Standard, Duration::from_secs(300), 8);
    let w0: Vec<&str> = plan
        .schedule
        .iter()
        .filter(|s| s.delay.is_zero())
        .map(|s| s.engine.name())
        .collect();
    assert!(w0.contains(&"informal-ic3-mt"), "ic3-mt starved: {w0:?}");
    assert!(!w0.contains(&"informal-bcar"), "bcar stole Wave 0: {w0:?}");
    assert!(!w0.contains(&"informal-ic3"), "single ic3 kept: {w0:?}");

    let mega = Features {
        nodes: 2_350_000,
        states: 261,
        state_bits: 261,
        bad: 1,
        ..Default::default()
    };
    let mega_plan =
        plan_sequential_safety(&pool, &mega, Effort::Standard, Duration::from_secs(300), 2);
    let names: Vec<&str> = mega_plan.schedule.iter().map(|s| s.engine.name()).collect();
    assert!(!names.contains(&"informal-ic3-mt"));
    assert!(!names.contains(&"informal-bcar"));
    assert!(!names.contains(&"informal-bmc-10"));
    assert!(names.contains(&"informal-ic3"));
    assert!(names.contains(&"informal-bmc"));
}
