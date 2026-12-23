//! Wave 3 Slice B regression tests for session lowering (`MC-8`, `INF-H7`),
//! reset conflict attribution (`MC-9`), bounded liveness & deep trace fallback
//! (`MC-10`), proof-core soundness (`INF-H4`, `INF-H5`), dual-edge FSM coverage
//! (`INF-M1`), and multi-clock liveness + trace replay (`MC-14`).

use informal_engine::{
    Capabilities, CheckRequest, Engine, EngineDomain, EngineKind, EngineResult, ModelFormat,
    RunContext, Verdict,
};
use informal_session::cov::{measure, CovModel, CovStatus};
use informal_session::proof_core::compute_proof_core;
use informal_session::session::{Clock, Effort, Kind, Orchestration, Status, EMBEDDED};
use informal_session::Session;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("informal-w3b-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn new_session(dir: &std::path::Path, sv: &str, top: &str, clocks: &[(&str, u32, u32)]) -> Session {
    let path = dir.join(format!("{top}.sv"));
    std::fs::write(&path, sv).unwrap();
    let mut s = Session::new(informal_bmc::engines(), dir.join("work"));
    s.design.files.push(path);
    s.orchestration = Orchestration::Off;
    s.time_limit = Duration::from_secs(15);
    s.effort = Effort::Standard;
    for &(sig, factor, phase) in clocks {
        s.clocks.push(Clock {
            signal: sig.into(),
            edge: "posedge",
            factor,
            phase,
        });
    }
    s.elaborate(Some(top.into())).unwrap();
    s
}

#[test]
fn inf_h7_and_dual_obligation_s_until_proves_both_bad_and_justice() {
    let dir = temp_dir("inf_h7_dual");
    let sv = r#"
module dual_s_until_dut (
    input logic clk,
    input logic rst_n,
    input logic req,
    input logic hold_ok,
    input logic hold_bad,
    input logic done_stuck
);
    logic [1:0] cnt;
    always_ff @(posedge clk or negedge rst_n) begin
        if (!rst_n) cnt <= 2'd0;
        else cnt <= cnt + 2'd1;
    end
    // Both safety (1'b1 holds) and liveness (cnt == 2'd3 repeats) hold -> Proven.
    a_pass: assert property (@(posedge clk) req |-> (1'b1 s_until (cnt == 2'd3)));
    // Liveness holds (cnt == 2'd3 repeats), but safety fails (hold_bad can drop before done) -> Cex.
    a_fail_safety: assert property (@(posedge clk) req |-> (hold_bad s_until (cnt == 2'd3)));
    // Safety holds (1'b1 holds), but liveness fails (done_stuck can stay 0 forever) -> Cex.
    a_fail_liveness: assert property (@(posedge clk) req |-> (1'b1 s_until done_stuck));
    // Promoting RTL assertion via assume -from_assert constrains other checks.
    a_hold_ok: assert property (@(posedge clk) hold_ok == 1'b1);
    a_uses_hold: assert property (@(posedge clk) hold_ok);
endmodule
"#;
    let mut s = new_session(&dir, sv, "dual_s_until_dut", &[("clk", 1, 0)]);
    s.reset = Some("!rst_n".into());
    s.preconditions = false;

    let idx = |name: &str| {
        s.props
            .iter()
            .position(|p| p.name == name)
            .unwrap_or_else(|| panic!("missing {name}"))
    };
    let pass_i = idx("dual_s_until_dut.a_pass");
    let fail_s_i = idx("dual_s_until_dut.a_fail_safety");
    let fail_l_i = idx("dual_s_until_dut.a_fail_liveness");
    let hold_i = idx("dual_s_until_dut.a_hold_ok");
    let uses_i = idx("dual_s_until_dut.a_uses_hold");

    s.assume_from_assert(EMBEDDED, &[hold_i], Some("m_hold_ok".into()))
        .unwrap();

    // Confirm `a_fail_safety` carries BOTH `bad` and `justice` in Btor2.
    let btor = s.task_model(EMBEDDED).unwrap();
    assert!(
        btor.lines()
            .any(|l| l.contains(" bad ") && l.ends_with(" dual_s_until_dut.a_fail_safety")),
        "dual-obligation s_until must emit bad line:\n{btor}"
    );
    assert!(
        btor.lines()
            .any(|l| l.contains(" justice ") && l.ends_with(" dual_s_until_dut.a_fail_safety")),
        "dual-obligation s_until must emit justice line:\n{btor}"
    );

    s.prove(&[pass_i, fail_s_i, fail_l_i, uses_i]).unwrap();
    assert!(
        matches!(s.props[pass_i].status, Status::Proven { .. }),
        "a_pass must prove both bad and justice, got {:?}",
        s.props[pass_i].status
    );
    assert!(
        matches!(s.props[fail_s_i].status, Status::Cex { .. }),
        "a_fail_safety must catch safety violation in dual-obligation s_until, got {:?}",
        s.props[fail_s_i].status
    );
    assert!(
        matches!(s.props[fail_l_i].status, Status::Cex { .. }),
        "a_fail_liveness must catch liveness violation in dual-obligation s_until, got {:?}",
        s.props[fail_l_i].status
    );
    assert!(
        matches!(s.props[uses_i].status, Status::Proven { .. }),
        "a_uses_hold must prove under promoted RTL assumption m_hold_ok, got {:?}",
        s.props[uses_i].status
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mc8_assume_from_assert_liveness_top_compiles_fair_and_submodule_fails_closed() {
    // Part A: Top-module RTL liveness assertion promoted via `assume -from_assert`
    // compiles as a native `fair` assumption and does not circularly assume itself.
    let dir_a = temp_dir("mc8_top");
    let sv_a = r#"
module live_top (
    input logic clk,
    input logic req,
    input logic gnt
);
    a_live: assert property (@(posedge clk) s_eventually gnt);
    a_conseq: assert property (@(posedge clk) req |-> s_eventually gnt);
endmodule
"#;
    let mut s = new_session(&dir_a, sv_a, "live_top", &[("clk", 1, 0)]);
    let live_idx = s
        .props
        .iter()
        .position(|p| p.name == "live_top.a_live")
        .unwrap();
    let conseq_idx = s
        .props
        .iter()
        .position(|p| p.name == "live_top.a_conseq")
        .unwrap();
    s.assume_from_assert(EMBEDDED, &[live_idx], Some("m_live".into()))
        .unwrap();

    let btor = s.task_model(EMBEDDED).unwrap();
    assert!(
        btor.lines().any(|l| {
            let w: Vec<&str> = l.split_whitespace().collect();
            w.get(1) == Some(&"fair") && w.get(3) == Some(&"m_live")
        }),
        "expected native `fair` line for promoted top-level liveness assertion:\n{btor}"
    );

    s.prove(&[conseq_idx, live_idx]).unwrap();
    assert!(
        matches!(s.props[conseq_idx].status, Status::Proven { .. }),
        "a_conseq must prove under promoted liveness assumption m_live, got {:?}",
        s.props[conseq_idx].status
    );
    assert!(
        matches!(s.props[live_idx].status, Status::Cex { .. }),
        "a_live must NOT circularly assume itself, got {:?}",
        s.props[live_idx].status
    );
    let _ = std::fs::remove_dir_all(&dir_a);

    // Part B: Submodule RTL liveness assertion promoted via `assume -from_assert`
    // must fail closed with a clear diagnostic rather than silently dropping `justice`.
    let dir_b = temp_dir("mc8_sub");
    let sv_b = r#"
module live_sub (
    input logic clk,
    input logic gnt
);
    a_sub_live: assert property (@(posedge clk) s_eventually gnt);
endmodule

module live_wrap (
    input logic clk,
    input logic gnt
);
    live_sub u_sub (.clk(clk), .gnt(gnt));
endmodule
"#;
    let mut s_sub = new_session(&dir_b, sv_b, "live_wrap", &[("clk", 1, 0)]);
    let sub_idx = s_sub
        .props
        .iter()
        .position(|p| p.name == "live_wrap.u_sub.a_sub_live")
        .unwrap();
    s_sub
        .assume_from_assert(EMBEDDED, &[sub_idx], Some("m_sub_live".into()))
        .unwrap();
    let err = s_sub
        .task_model(EMBEDDED)
        .expect_err("submodule liveness assume -from_assert must fail closed");
    assert!(
        err.contains("liveness") && err.contains("live_wrap.u_sub.a_sub_live"),
        "expected explicit liveness error naming the target, got: {err}"
    );
    let _ = std::fs::remove_dir_all(&dir_b);
}

#[test]
fn mc9_check_environment_conflict_reports_informal_reset() {
    let dir = temp_dir("mc9");
    let sv = r#"
module rst_conflict_dut (
    input  logic clk,
    input  logic rst_n,
    output logic q
);
    always_ff @(posedge clk) begin
        if (!rst_n) q <= 1'b0;
        else q <= 1'b1;
    end
endmodule
"#;
    let mut s = new_session(&dir, sv, "rst_conflict_dut", &[("clk", 1, 0)]);
    s.reset = Some("!rst_n".into());
    // `informal_reset` deasserts `!rst_n` (forces `rst_n == 1`) from cycle 1 on,
    // which directly conflicts with `m_stuck_rst` forcing `rst_n == 0`.
    s.add_property(Kind::Assume, Some("m_stuck_rst".into()), "rst_n == 1'b0")
        .unwrap();

    let env = s.environment_now(4).unwrap();
    assert!(env.conflict(), "expected reset conflict, got {env:?}");
    assert!(
        env.conflict_set.iter().any(|c| c == "reset"),
        "conflict_set must include \"reset\" for informal_reset, got {:?}",
        env.conflict_set
    );
    assert!(
        env.conflict_set.iter().any(|c| c == "m_stuck_rst"),
        "conflict_set must include m_stuck_rst, got {:?}",
        env.conflict_set
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mc10_bounded_liveness_detail_and_deep_trace_fallback_over_64() {
    // Part A: `prove -bound K` on a liveness (`justice`) property annotates
    // detail as a `lasso step bound`, never conflating with a safety cycle proof.
    let dir_a = temp_dir("mc10_bound");
    let sv_a = r#"
module live_bound_dut (
    input logic clk,
    input logic [3:0] cnt_in
);
    logic [3:0] cnt = 4'd0;
    always_ff @(posedge clk) begin
        cnt <= (cnt == 4'd10) ? 4'd10 : (cnt + 4'd1);
    end
    a_reach_15: assert property (@(posedge clk) s_eventually (cnt == 4'd15));
endmodule
"#;
    let mut s = new_session(&dir_a, sv_a, "live_bound_dut", &[("clk", 1, 0)]);
    let idx = s
        .props
        .iter()
        .position(|p| p.name == "live_bound_dut.a_reach_15")
        .unwrap();
    s.props[idx].bound = Some(3);
    s.prove(&[idx]).unwrap();
    assert!(
        matches!(s.props[idx].status, Status::BoundedProven { bound: 3, .. }),
        "expected BoundedProven at bound 3 (loop closes only at step 11), got {:?}",
        s.props[idx].status
    );
    let rows = s.report_rows();
    let row = rows
        .iter()
        .find(|r| r[0] == "live_bound_dut.a_reach_15")
        .unwrap();
    assert!(
        row[4].contains("lasso step bound 3"),
        "bounded liveness report detail must say 'lasso step bound', got {:?}",
        row[4]
    );
    let _ = std::fs::remove_dir_all(&dir_a);

    // Part B: Deep CEX (> 64 steps) where the winning engine returns no witness
    // and `depth: None` must NOT be withdrawn by a hardcoded 64-frame BMC cap.
    struct BlindUnsafeEngine;
    impl Engine for BlindUnsafeEngine {
        fn name(&self) -> &str {
            "blind-unsafe"
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities {
                formats: vec![ModelFormat::Btor2],
                finds_bugs: true,
                liveness: true,
                domain: EngineDomain::BitLevel,
                kind: EngineKind::Other,
                ..Capabilities::default()
            }
        }
        fn check(&self, _req: &CheckRequest, _ctx: &RunContext) -> anyhow::Result<EngineResult> {
            Ok(EngineResult {
                engine: self.name().into(),
                verdict: Verdict::Unsafe { depth: None },
                wall_ms: 1,
                witness: None,
                certificate: None,
            })
        }
    }

    let dir_b = temp_dir("mc10_deep");
    let sv_b = r#"
module deep70_dut (
    input logic clk
);
    logic [7:0] cnt = 8'd0;
    always_ff @(posedge clk) cnt <= cnt + 8'd1;
    a_never_70: assert property (@(posedge clk) cnt != 8'd70);
endmodule
"#;
    let path = dir_b.join("deep70_dut.sv");
    std::fs::write(&path, sv_b).unwrap();
    let mut s_deep = Session::new(vec![Arc::new(BlindUnsafeEngine)], dir_b.join("work"));
    s_deep.design.files.push(path);
    s_deep.orchestration = Orchestration::Off;
    s_deep.time_limit = Duration::from_secs(20);
    s_deep.clocks.push(Clock {
        signal: "clk".into(),
        edge: "posedge",
        factor: 1,
        phase: 0,
    });
    s_deep.elaborate(Some("deep70_dut".into())).unwrap();
    let p_idx = s_deep
        .props
        .iter()
        .position(|p| p.name == "deep70_dut.a_never_70")
        .unwrap();
    s_deep.prove(&[p_idx]).unwrap();
    assert!(
        matches!(
            s_deep.props[p_idx].status,
            Status::Cex {
                depth: Some(70),
                ..
            }
        ),
        "deep trace fallback must reproduce depth-70 CEX instead of stopping at 64, got {:?}",
        s_deep.props[p_idx].status
    );
    assert!(s_deep.props[p_idx].trace.is_some());
    let _ = std::fs::remove_dir_all(&dir_b);
}

#[test]
fn inf_h4_proof_core_keeps_transitive_chain_and_vacuous_disjoint_assumption() {
    // Part A: Transitive chain `m_xy (x == y)` + `m_y (y == 0)` -> `a_q0 (q == 0)`,
    // plus genuinely unrelated `m_unused (z == 1)`.
    let dir_a = temp_dir("inf_h4_chain");
    let sv_a = r#"
module trans_core_dut (
    input  logic clk,
    input  logic x,
    input  logic y,
    input  logic z,
    output logic q
);
    logic q_r = 1'b0;
    always_ff @(posedge clk) q_r <= x;
    assign q = q_r;
endmodule
"#;
    let mut s = new_session(&dir_a, sv_a, "trans_core_dut", &[("clk", 1, 0)]);
    s.add_property(Kind::Assume, Some("m_xy".into()), "x == y")
        .unwrap();
    s.add_property(Kind::Assume, Some("m_y".into()), "y == 1'b0")
        .unwrap();
    s.add_property(Kind::Assume, Some("m_unused".into()), "z == 1'b1")
        .unwrap();
    s.add_property(Kind::Assert, Some("a_q0".into()), "q == 1'b0")
        .unwrap();
    s.with_proof_core = true;
    let idx = s.props.iter().position(|p| p.name == "a_q0").unwrap();
    s.prove(&[idx]).unwrap();
    assert!(
        matches!(s.props[idx].status, Status::Proven { .. }),
        "expected a_q0 proven, got {:?}",
        s.props[idx].status
    );
    let pc = s.props[idx]
        .proof_core
        .as_ref()
        .expect("proof_core computed");
    assert!(
        pc.needed_assumptions.iter().any(|a| a == "m_xy")
            && pc.needed_assumptions.iter().any(|a| a == "m_y"),
        "both transitive assumptions m_xy and m_y must be in needed_assumptions: {pc:?}"
    );
    assert!(
        pc.unused_assumptions.iter().any(|a| a == "m_unused"),
        "disjoint satisfiable m_unused must be pruned: {pc:?}"
    );
    assert!(
        !pc.unused_assumptions.iter().any(|a| a == "m_y"),
        "m_y must NOT be falsely pruned: {pc:?}"
    );
    let _ = std::fs::remove_dir_all(&dir_a);

    // Part B: Vacuous syntactically disjoint assumption `dead && !dead` must NOT
    // be marked unused when dropping it falsifies the assertion.
    let dir_b = temp_dir("inf_h4_vac");
    let sv_b = r#"
module vac_core_dut (
    input  logic clk,
    input  logic x,
    input  logic dead,
    output logic q
);
    logic q_r = 1'b0;
    always_ff @(posedge clk) q_r <= x;
    assign q = q_r;
endmodule
"#;
    let mut s_vac = new_session(&dir_b, sv_b, "vac_core_dut", &[("clk", 1, 0)]);
    s_vac.environment_depth = 0;
    s_vac
        .add_property(Kind::Assume, Some("m_vac".into()), "dead && !dead")
        .unwrap();
    s_vac
        .add_property(Kind::Assert, Some("a_q0".into()), "q == 1'b0")
        .unwrap();
    let idx_v = s_vac.props.iter().position(|p| p.name == "a_q0").unwrap();
    s_vac.prove(&[idx_v]).unwrap();
    assert!(matches!(s_vac.props[idx_v].status, Status::Proven { .. }));
    let pc_v = compute_proof_core(&s_vac, idx_v).unwrap();
    assert!(
        pc_v.needed_assumptions.iter().any(|a| a == "m_vac"),
        "vacuous disjoint assumption m_vac must be kept as needed: {pc_v:?}"
    );
    assert!(
        !pc_v.unused_assumptions.iter().any(|a| a == "m_vac"),
        "vacuous disjoint assumption m_vac must NOT be marked unused: {pc_v:?}"
    );
    let _ = std::fs::remove_dir_all(&dir_b);
}

#[test]
fn inf_h5_proof_core_strips_from_assert_self_helper() {
    let dir = temp_dir("inf_h5");
    let sv = r#"
module self_helper_dut (
    input  logic clk,
    input  logic a,
    output logic q
);
    logic q_r = 1'b0;
    always_ff @(posedge clk) q_r <= a;
    assign q = q_r;
endmodule
"#;
    let mut s = new_session(&dir, sv, "self_helper_dut", &[("clk", 1, 0)]);
    s.add_property(Kind::Assume, Some("m_a".into()), "!a")
        .unwrap();
    s.add_property(Kind::Assert, Some("a_q0".into()), "q == 1'b0")
        .unwrap();
    let idx = s.props.iter().position(|p| p.name == "a_q0").unwrap();
    s.assume_from_assert(EMBEDDED, &[idx], Some("a_q0_assume".into()))
        .unwrap();
    s.with_proof_core = true;
    s.prove(&[idx]).unwrap();
    assert!(matches!(s.props[idx].status, Status::Proven { .. }));
    let pc = s.props[idx]
        .proof_core
        .as_ref()
        .expect("proof_core computed");
    assert!(
        pc.needed_assumptions.iter().any(|a| a == "m_a"),
        "real assumption m_a must be needed when self-helper a_q0_assume is stripped: {pc:?}"
    );
    assert!(
        !pc.unused_assumptions.iter().any(|a| a == "m_a"),
        "m_a must NOT be masked by self-helper a_q0_assume: {pc:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn inf_m1_dual_edge_fsm_cov_marks_spurious_self_loops_unreachable() {
    let dir = temp_dir("inf_m1");
    let sv = r#"
module dual_edge_fsm (
    input  logic clk,
    input  logic rst_n,
    output logic fsm_state,
    output logic neg_q
);
    always_ff @(posedge clk or negedge rst_n) begin
        if (!rst_n) fsm_state <= 1'b0;
        else fsm_state <= ~fsm_state;
    end
    always_ff @(negedge clk or negedge rst_n) begin
        if (!rst_n) neg_q <= 1'b0;
        else neg_q <= ~neg_q;
    end
endmodule
"#;
    let mut s = new_session(&dir, sv, "dual_edge_fsm", &[("clk", 1, 0)]);
    s.reset = Some("!rst_n".into());
    measure(&mut s, &[], &[CovModel::Fsm], Some(Duration::from_secs(10))).unwrap();

    let status_of = |suffix: &str| -> CovStatus {
        s.cov
            .items
            .iter()
            .find(|it| it.name.contains("fsm_state") && it.name.ends_with(suffix))
            .unwrap_or_else(|| {
                panic!(
                    "missing FSM item ending in {suffix}; items: {:?}",
                    s.cov
                        .items
                        .iter()
                        .map(|i| (&i.name, i.status))
                        .collect::<Vec<_>>()
                )
            })
            .status
    };
    assert_eq!(status_of("_cov_fsm_trans_0_to_1"), CovStatus::Covered);
    assert_eq!(status_of("_cov_fsm_trans_1_to_0"), CovStatus::Covered);
    assert_eq!(
        status_of("_cov_fsm_trans_0_to_0"),
        CovStatus::Unreachable,
        "idle inter-edge hold step must NOT report unreachable 0->0 self-loop as Covered"
    );
    assert_eq!(
        status_of("_cov_fsm_trans_1_to_1"),
        CovStatus::Unreachable,
        "idle inter-edge hold step must NOT report unreachable 1->1 self-loop as Covered"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mc14_multiclock_liveness_pass_cex_fair_and_trace_replay() {
    let dir = temp_dir("mc14");
    let sv = r#"
module mc_live_dut (
    input  logic clk_a,
    input  logic clk_b,
    input  logic rst_n,
    input  logic req,
    input  logic gnt_free,
    input  logic fair_in,
    output logic gnt_tog
);
    logic req_q;
    always_ff @(posedge clk_a or negedge rst_n) begin
        if (!rst_n) req_q <= 1'b0;
        else req_q <= req;
    end
    always_ff @(posedge clk_b or negedge rst_n) begin
        if (!rst_n) gnt_tog <= 1'b0;
        else gnt_tog <= ~gnt_tog;
    end
    a_mc_pass: assert property (@(posedge clk_a) req_q |-> @(posedge clk_b) s_eventually gnt_tog);
    a_mc_cex:  assert property (@(posedge clk_a) req_q |-> @(posedge clk_b) s_eventually gnt_free);
    m_mc_fair: assume property (@(posedge clk_a) s_eventually fair_in);
    a_mc_fair_pass: assert property (@(posedge clk_a) req_q |-> @(posedge clk_a) s_eventually fair_in);
endmodule
"#;
    let mut s = new_session(&dir, sv, "mc_live_dut", &[("clk_a", 1, 0), ("clk_b", 2, 0)]);
    s.reset = Some("!rst_n".into());
    s.preconditions = false;

    let pass_idx = s
        .props
        .iter()
        .position(|p| p.name == "mc_live_dut.a_mc_pass")
        .unwrap();
    let cex_idx = s
        .props
        .iter()
        .position(|p| p.name == "mc_live_dut.a_mc_cex")
        .unwrap();
    let fair_pass_idx = s
        .props
        .iter()
        .position(|p| p.name == "mc_live_dut.a_mc_fair_pass")
        .unwrap();

    s.prove(&[pass_idx, cex_idx, fair_pass_idx]).unwrap();
    assert!(
        matches!(s.props[pass_idx].status, Status::Proven { .. }),
        "a_mc_pass must prove across clk_a -> clk_b, got {:?}",
        s.props[pass_idx].status
    );
    assert!(
        matches!(s.props[fair_pass_idx].status, Status::Proven { .. }),
        "a_mc_fair_pass must prove under multiclock fair assumption, got {:?}",
        s.props[fair_pass_idx].status
    );
    assert!(
        matches!(s.props[cex_idx].status, Status::Cex { .. }),
        "a_mc_cex must produce a lasso CEX, got {:?}",
        s.props[cex_idx].status
    );

    let trace_path = s.props[cex_idx]
        .trace
        .as_deref()
        .expect("a_mc_cex must write a VCD trace");
    let vcd = std::fs::read_to_string(trace_path).unwrap();
    assert!(
        vcd.contains("clk_a") && vcd.contains("clk_b"),
        "multi-clock trace must promote both clk_a and clk_b:\n{vcd}"
    );
    assert!(
        vcd.contains("posedge cycles:")
            && vcd.contains("clk_a: stem=")
            && vcd.contains("clk_b: stem="),
        "multi-clock lasso VCD comment must report per-clock stem/loop posedge counts:\n{vcd}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn review_r1_must_fix_1_assume_from_assert_procedural_liveness_fails_closed() {
    let dir = temp_dir("proc-live-from-assert");
    let sv = r#"
module proc_live (
  input logic clk,
  input logic en,
  input logic gnt
);
  always @(posedge clk) begin
    if (en) begin
      a_guarded_live: assert property (@(posedge clk) s_eventually gnt);
    end
  end
  always @(negedge clk) begin
    a_negedge_live: assert property (s_eventually gnt);
  end
  a_bug: assert property (@(posedge clk) s_eventually gnt);
endmodule
"#;

    for (label, prop_name) in [
        ("guarded", "proc_live.a_guarded_live"),
        ("negedge", "proc_live.a_negedge_live"),
    ] {
        let sub_dir = dir.join(format!("work_{label}"));
        std::fs::create_dir_all(&sub_dir).unwrap();
        let mut s = new_session(&sub_dir, sv, "proc_live", &[("clk", 1, 0)]);
        let idx = s.props.iter().position(|p| p.name == prop_name).unwrap();
        s.assume_from_assert(EMBEDDED, &[idx], Some(format!("m_{label}")))
            .unwrap();
        let err = s
            .task_model(EMBEDDED)
            .expect_err("procedural liveness assume -from_assert must fail closed");
        assert!(
            err.contains("liveness"),
            "{label}: expected fail-closed liveness error, got: {err}"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}
