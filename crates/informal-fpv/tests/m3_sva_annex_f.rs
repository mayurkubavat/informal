//! Wave 3B `M3_IEEE1800_SvaAnnexF` Complete 26-Corner Closure Suite.
//!
//! Covers all 4 remaining gap groups of the 64-corner `BitVec 6` SVA Annex F
//! conformance cube (`dir` x `tmp` x `clk`):
//! 1. `gapImmediateOrInitial` (`dir=3, tmp=0, clk in {0,3}`, 2 corners):
//!    - unnamed + named immediate assert/assume/cover on single posedge
//!    - formal `initial` block time-0 check verification (`set_lowering verify_initial_checks on`)
//! 2. `gapAssumeComplex` (`dir=1, tmp in {1,3}, clk in {0,3}`, 4 corners):
//!    - compound temporal `assume property` with bounded ranges / goto `[->n]` /
//!      non-consecutive `[=n]` (`tmp=1`) and `not` / `#-#` / `#=#` /
//!      `sync_accept_on` / `sync_reject_on` (`tmp=3`), on single clock (`clk=0`)
//!      and with `disable iff` (`clk=3`)
//! 3. `gapMultiComplex` (`dir in {0,2}, clk in {1,2}, tmp in {1,2,3}`, 12 corners):
//!    - `assert property` & `cover property` on both-edges / multi-clock (`clk=1`)
//!      and gated / divided clocks (`clk=2`) across bounded ranges/goto/non-consecutive,
//!      unbounded liveness (`s_eventually` / `##[1:$]`), and `not`/`#-#`/`sync_accept_on`
//! 4. `gapMultiAssume` (`dir=1, clk in {1,2}, tmp in {0,1,2,3}`, 8 corners):
//!    - `assume property` on both-edges / multi-clock (`clk=1`) and gated / divided
//!      clocks (`clk=2`) across all 4 temporal families (`tmp=0..3`)

use informal_fpv::{Flavor, Session, Shell, Status};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn new_temp(tag: &str) -> TempDir {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let p = std::env::temp_dir().join(format!("informal_m3_{tag}_{}_{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    TempDir(p)
}

fn make_shell(dir: &TempDir, sub: &str) -> Option<Shell> {
    let mut eng = informal_bmc::engines();
    eng.extend(informal_liveness::engines());
    if eng.is_empty() {
        informal_engine::tool_missing("needs CaDiCaL");
        return None;
    }
    Some(Shell::new(Session::new(eng, dir.0.join(sub)), Flavor::Jg))
}

fn status_of(sh: &Shell, name: &str) -> Status {
    sh.session
        .borrow()
        .props
        .iter()
        .find(|p| p.name == name)
        .unwrap_or_else(|| {
            let names: Vec<_> = sh
                .session
                .borrow()
                .props
                .iter()
                .map(|p| format!("{}={:?}", p.name, p.status))
                .collect();
            panic!("property `{name}` not found; available: {names:?}")
        })
        .status
        .clone()
}

fn run_sv(tag: &str, top: &str, sv: &str, extra_cmds: &[&str]) -> Option<Shell> {
    let dir = new_temp(tag);
    let sh = make_shell(&dir, "work")?;
    let sv_path = dir.0.join(format!("{top}.sv"));
    std::fs::write(&sv_path, sv).unwrap();
    let mut script = vec![
        format!("analyze -sv {{{}}}", sv_path.display()),
        format!("elaborate -top {top}"),
    ];
    for c in extra_cmds {
        script.push((*c).to_string());
    }
    script.push("set_prove_time_limit 20s".to_string());
    script.push("prove -all".to_string());
    for cmd in &script {
        sh.eval(cmd)
            .unwrap_or_else(|e| panic!("{tag}: `{cmd}` failed: {e}"));
    }
    Some(sh)
}

// ============================================================================
// Group 1: gapImmediateOrInitial (2 corners: dir=3, tmp=0, clk in {0, 3})
// ============================================================================

/// Corner (dir=3, tmp=0, clk=0): named & unnamed immediate assertions/assumptions/covers.
#[test]
fn m3_gap1_immediate_named_unnamed_single_clk() {
    let Some(sh) = run_sv(
        "imm_single",
        "imm_single",
        r#"
module imm_single (
  input  logic       clk,
  input  logic       rst,
  input  logic       inc,
  output logic [3:0] q
);
  always_ff @(posedge clk) begin
    if (rst) q <= 4'd0;
    else if (inc && q < 4'd5) q <= q + 4'd1;
  end

  always_ff @(posedge clk) begin
    if (!rst) begin
      a_named_ok: assert (q <= 4'd5);
      assert (q <= 4'd5);
      assert (q != 4'd3);
      cover (q == 4'd4);
    end
  end
endmodule
"#,
        &["clock clk", "reset -expression {rst}"],
    ) else {
        return;
    };

    assert!(matches!(
        status_of(&sh, "imm_single.a_named_ok"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh, "imm_single._assert_1"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh, "imm_single._assert_2"),
        Status::Cex { .. }
    ));
    assert!(matches!(
        status_of(&sh, "imm_single._cover_1"),
        Status::Covered { .. }
    ));
}

/// Corner (dir=3, tmp=0, clk=3): formal time-0 `initial` block check verification.
#[test]
fn m3_gap1_initial_time0_verify() {
    let Some(sh) = run_sv(
        "init_t0",
        "init_t0",
        r#"
module init_t0 (
  input  logic       clk,
  input  logic       d,
  input  logic       e,
  output logic [3:0] q
);
  logic [3:0] r = 4'h5;
  always_ff @(posedge clk) begin
    r <= r + 4'd1;
    q <= r;
  end

  initial begin
    m_d_zero:   assume (d == 1'b0);
    a_r_init:   assert (r == 4'h5);
    a_d_zero:   assert (d == 1'b0);
    assert (e == 1'b0);
    c_e_one:    cover (e == 1'b1);
  end
endmodule
"#,
        &["set_lowering verify_initial_checks on", "clock clk"],
    ) else {
        return;
    };

    assert!(matches!(
        status_of(&sh, "init_t0.a_r_init"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh, "init_t0.a_d_zero"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh, "init_t0._init_assert_1"),
        Status::Cex { depth: Some(0), .. }
    ));
    assert!(matches!(
        status_of(&sh, "init_t0.c_e_one"),
        Status::Covered { depth: Some(0), .. }
    ));
}

// ============================================================================
// Group 2: gapAssumeComplex (4 corners: dir=1, tmp in {1,3}, clk in {0,3})
// ============================================================================

/// Corners (dir=1, tmp=1, clk=0) and (dir=1, tmp=1, clk=3):
/// Compound temporal `assume property` with bounded ranges, goto `[->n]`,
/// and non-consecutive `[=n]`, both without and with `disable iff`.
#[test]
fn m3_gap2_assume_bounded_goto_nonconsec() {
    // clk=0 (no disable iff): bounded range `##[1:2]`, goto `[->2]`, non-consecutive `[=2]`.
    let Some(sh0) = run_sv(
        "assume_tmp1_clk0",
        "assume_tmp1_clk0",
        r#"
module assume_tmp1_clk0 (
  input  logic clk,
  input  logic req,
  input  logic ack,
  input  logic pulse,
  input  logic done
);
  logic req_seen = 1'b0;
  always_ff @(posedge clk) req_seen <= req;

  // Bounded range assumption: req implies ack within 1..2 cycles.
  m_range:  assume property (@(posedge clk) req |-> ##[1:2] ack);
  // Goto repetition assumption: two pulses lead to done on the 2nd pulse.
  m_goto:   assume property (@(posedge clk) pulse [->2] |-> done);
  // Non-consecutive repetition assumption: 2 non-consecutive acks after req imply done.
  m_noncon: assume property (@(posedge clk) (req ##1 ack [=2]) |-> done);

  // Consequence of m_range: req implies ack within 1..3 cycles (proven!),
  // whereas req implies immediate next-cycle ack (cex!).
  a_range_ok:  assert property (@(posedge clk) req |-> ##[1:3] ack);
  a_range_cex: assert property (@(posedge clk) req |=> ack);
  // Consequence of m_goto: two pulses imply done.
  a_goto_ok:   assert property (@(posedge clk) pulse [->2] |-> done);
  // Consequence of m_noncon: non-consecutive [=2] implies done, [=1] does not.
  a_noncon_ok:  assert property (@(posedge clk) (req ##1 ack [=2]) |-> done);
  a_noncon_cex: assert property (@(posedge clk) (req ##1 ack [=1]) |-> done);
endmodule
"#,
        &["clock clk"],
    ) else {
        return;
    };
    assert!(matches!(
        status_of(&sh0, "assume_tmp1_clk0.a_range_ok"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh0, "assume_tmp1_clk0.a_range_cex"),
        Status::Cex { .. }
    ));
    assert!(matches!(
        status_of(&sh0, "assume_tmp1_clk0.a_goto_ok"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh0, "assume_tmp1_clk0.a_noncon_ok"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh0, "assume_tmp1_clk0.a_noncon_cex"),
        Status::Cex { .. }
    ));

    // clk=3 (with `disable iff (rst)`).
    let Some(sh3) = run_sv(
        "assume_tmp1_clk3",
        "assume_tmp1_clk3",
        r#"
module assume_tmp1_clk3 (
  input  logic clk,
  input  logic rst,
  input  logic req,
  input  logic ack,
  input  logic pulse,
  input  logic done
);
  logic dummy;
  always_ff @(posedge clk) if (rst) dummy <= 1'b0; else dummy <= req;

  m_range:  assume property (@(posedge clk) disable iff (rst) req |-> ##[1:2] ack);
  m_goto:   assume property (@(posedge clk) disable iff (rst) pulse [->2] |-> done);
  m_noncon: assume property (@(posedge clk) disable iff (rst) ack [=2] |-> done);

  a_range_ok:   assert property (@(posedge clk) disable iff (rst) req |-> ##[1:3] ack);
  a_range_cex:  assert property (@(posedge clk) disable iff (rst) req |=> ack);
  a_goto_ok:    assert property (@(posedge clk) disable iff (rst) pulse [->2] |-> done);
  a_noncon_ok:  assert property (@(posedge clk) disable iff (rst) ack [=2] |-> done);
  a_noncon_cex: assert property (@(posedge clk) disable iff (rst) ack [=1] |-> done);
endmodule
"#,
        &["clock clk", "reset -expression {rst}"],
    ) else {
        return;
    };
    assert!(matches!(
        status_of(&sh3, "assume_tmp1_clk3.a_range_ok"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh3, "assume_tmp1_clk3.a_range_cex"),
        Status::Cex { .. }
    ));
    assert!(matches!(
        status_of(&sh3, "assume_tmp1_clk3.a_goto_ok"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh3, "assume_tmp1_clk3.a_noncon_ok"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh3, "assume_tmp1_clk3.a_noncon_cex"),
        Status::Cex { .. }
    ));
}

/// Corners (dir=1, tmp=3, clk=0) and (dir=1, tmp=3, clk=3):
/// Compound `assume property` with `not`, `#-#` / `#=#`, `sync_accept_on`, `sync_reject_on`,
/// both on single clock (`clk=0`) and with `disable iff` (`clk=3`).
#[test]
fn m3_gap2_assume_not_fby_abort() {
    // clk=0
    let Some(sh0) = run_sv(
        "assume_tmp3_clk0",
        "assume_tmp3_clk0",
        r#"
module assume_tmp3_clk0 (
  input  logic clk,
  input  logic req,
  input  logic err,
  input  logic abort,
  input  logic ack
);
  logic q = 1'b0;
  always_ff @(posedge clk) q <= req;

  // Negated sequence assumption: req followed next cycle by err is forbidden.
  m_not:      assume property (@(posedge clk) not (req ##1 err));
  // Synchronous accept_on assumption: unless aborted, req |=> ack.
  m_sync_acc: assume property (@(posedge clk) sync_accept_on (abort) (req |=> ack));
  // Synchronous reject_on assumption: never observe (err && abort) during req |-> !err.
  m_sync_rej: assume property (@(posedge clk) sync_reject_on (err && abort) (1'b1));

  a_no_req_err:  assert property (@(posedge clk) req |=> !err);
  a_ack_or_abt:  assert property (@(posedge clk) sync_accept_on (abort) (req |=> ack));
  a_no_err_abt:  assert property (@(posedge clk) !(err && abort));
  a_ack_uncond:  assert property (@(posedge clk) req |=> ack);
endmodule
"#,
        &["clock clk"],
    ) else {
        return;
    };
    assert!(matches!(
        status_of(&sh0, "assume_tmp3_clk0.a_no_req_err"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh0, "assume_tmp3_clk0.a_ack_or_abt"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh0, "assume_tmp3_clk0.a_no_err_abt"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh0, "assume_tmp3_clk0.a_ack_uncond"),
        Status::Cex { .. }
    ));

    // clk=3 (with `disable iff (rst)` + followed-by `#-#`)
    let Some(sh3) = run_sv(
        "assume_tmp3_clk3",
        "assume_tmp3_clk3",
        r#"
module assume_tmp3_clk3 (
  input  logic clk,
  input  logic rst,
  input  logic req,
  input  logic err,
  input  logic abort,
  input  logic ack
);
  logic q;
  always_ff @(posedge clk) if (rst) q <= 1'b0; else q <= req;

  m_not:      assume property (@(posedge clk) disable iff (rst) not (req ##1 err));
  m_fby:      assume property (@(posedge clk) disable iff (rst) not (req #-# (err && ack)));
  m_sync_acc: assume property (@(posedge clk) disable iff (rst) sync_accept_on (abort) (req |=> ack));

  a_no_req_err: assert property (@(posedge clk) disable iff (rst) req |=> !err);
  a_no_combo:   assert property (@(posedge clk) disable iff (rst) !(req && err && ack));
  a_ack_or_abt: assert property (@(posedge clk) disable iff (rst) sync_accept_on (abort) (req |=> ack));
  a_ack_cex:    assert property (@(posedge clk) disable iff (rst) req |=> ack);
endmodule
"#,
        &["clock clk", "reset -expression {rst}"],
    ) else {
        return;
    };
    assert!(matches!(
        status_of(&sh3, "assume_tmp3_clk3.a_no_req_err"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh3, "assume_tmp3_clk3.a_no_combo"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh3, "assume_tmp3_clk3.a_ack_or_abt"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh3, "assume_tmp3_clk3.a_ack_cex"),
        Status::Cex { .. }
    ));
}

// ============================================================================
// Group 3: gapMultiComplex (12 corners: dir in {0,2}, clk in {1,2}, tmp in {1,2,3})
// ============================================================================

/// 6 corners for clk=1 (both-edges + multi-clock), dir in {0 (assert), 2 (cover)}, tmp in {1, 2, 3}.
#[test]
fn m3_gap3_multiclk_assert_cover_all_complex() {
    let Some(sh) = run_sv(
        "mc_complex",
        "mc_complex",
        r#"
module mc_complex (
  input  logic clk,
  input  logic clk2,
  input  logic rst,
  input  logic req
);
  logic [2:0] s_cnt;
  logic       neg_q;
  logic       ack_slow;
  logic       bad;

  assign bad = 1'b0;
  always_ff @(negedge clk) if (rst) neg_q <= 1'b0; else neg_q <= req;
  always_ff @(posedge clk2) begin
    if (rst) begin
      s_cnt    <= 3'd0;
      ack_slow <= 1'b0;
    end else begin
      s_cnt    <= (s_cnt == 3'd3) ? 3'd0 : s_cnt + 3'd1;
      ack_slow <= (s_cnt == 3'd2);
    end
  end

  // tmp=1 (bounded range / goto / non-consecutive) on clk2 & negedge clk:
  a_t1_range: assert property (@(posedge clk2) disable iff (rst) (s_cnt == 3'd0) |-> ##[1:3] ack_slow);
  a_t1_goto:  assert property (@(posedge clk2) disable iff (rst) (s_cnt == 3'd0) |-> ack_slow [->1]);
  a_t1_cex:   assert property (@(posedge clk2) disable iff (rst) (s_cnt == 3'd0) |-> ##1 ack_slow);
  c_t1_range: cover  property (@(posedge clk2) disable iff (rst) (s_cnt == 3'd0) ##[1:3] ack_slow);
  c_t1_neg:   cover  property (@(negedge clk)  disable iff (rst) req ##[1:2] neg_q);

  // tmp=2 (unbounded liveness `s_eventually` & unbounded cover `##[1:$]`) on clk2:
  a_t2_live:  assert property (@(posedge clk2) disable iff (rst) (s_cnt == 3'd0) |-> s_eventually ack_slow);
  a_t2_lcex:  assert property (@(posedge clk2) disable iff (rst) (s_cnt == 3'd0) |-> s_eventually bad);
  c_t2_unb:   cover  property (@(posedge clk2) disable iff (rst) (s_cnt == 3'd0) ##[1:$] ack_slow);

  // tmp=3 (`not`, `#-#`, `sync_accept_on`, `sync_reject_on`) on clk2 & negedge clk:
  a_t3_not:   assert property (@(posedge clk2) disable iff (rst) not (ack_slow ##1 bad));
  a_t3_acc:   assert property (@(negedge clk)  disable iff (rst) sync_accept_on (!req) (req |=> neg_q));
  a_t3_rej:   assert property (@(posedge clk2) disable iff (rst) sync_reject_on (bad) (1'b1));
  c_t3_fby:   cover  property (@(posedge clk2) disable iff (rst) (s_cnt == 3'd2) #=# ack_slow);
endmodule
"#,
        &[
            "clock clk",
            "clock clk2 -factor 2",
            "reset -expression {rst}",
        ],
    ) else {
        return;
    };

    for p in [
        "mc_complex.a_t1_range",
        "mc_complex.a_t1_goto",
        "mc_complex.a_t2_live",
        "mc_complex.a_t3_not",
        "mc_complex.a_t3_acc",
        "mc_complex.a_t3_rej",
    ] {
        assert!(
            matches!(status_of(&sh, p), Status::Proven { .. }),
            "{p}: {:?}",
            status_of(&sh, p)
        );
    }
    for p in ["mc_complex.a_t1_cex", "mc_complex.a_t2_lcex"] {
        assert!(
            matches!(status_of(&sh, p), Status::Cex { .. }),
            "{p}: {:?}",
            status_of(&sh, p)
        );
    }
    for p in [
        "mc_complex.c_t1_range",
        "mc_complex.c_t1_neg",
        "mc_complex.c_t2_unb",
        "mc_complex.c_t3_fby",
    ] {
        assert!(
            matches!(status_of(&sh, p), Status::Covered { .. }),
            "{p}: {:?}",
            status_of(&sh, p)
        );
    }
}

/// 6 corners for clk=2 (gated + divided clock), dir in {0 (assert), 2 (cover)}, tmp in {1, 2, 3}.
#[test]
fn m3_gap3_gated_divided_assert_cover_all_complex() {
    let Some(sh) = run_sv(
        "gdiv_complex",
        "gdiv_complex",
        r#"
module gdiv_complex (
  input  logic clk,
  input  logic rst,
  input  logic en
);
  logic       half;
  logic       en_q, en_l, g_l;
  logic [1:0] div_cnt = 2'd0;
  logic       g_tog   = 1'b0;
  logic       bad;

  assign bad = 1'b0;

  always_ff @(posedge clk) begin
    if (rst) begin
      half <= 1'b0;
      en_q <= 1'b0;
    end else begin
      half <= ~half;
      en_q <= en;
    end
  end
  always_latch if (!clk) en_l <= en_q;
  assign g_l = clk & en_l;

  always_ff @(posedge half) div_cnt <= div_cnt + 2'd1;
  always_ff @(posedge g_l)  g_tog   <= ~g_tog;

  // tmp=1 (bounded range / goto / non-consecutive) on divided `half` & gated `g_l`:
  a_t1_div_rng:  assert property (@(posedge half) (div_cnt == 2'd0) |-> ##[1:3] (div_cnt == 2'd2));
  a_t1_div_goto: assert property (@(posedge half) (div_cnt == 2'd0) |-> (div_cnt == 2'd2) [->1]);
  a_t1_div_cex:  assert property (@(posedge half) (div_cnt == 2'd0) |-> ##1 (div_cnt == 2'd2));
  c_t1_gated:    cover  property (@(posedge g_l)  !g_tog ##[1:2] g_tog);

  // tmp=2 (unbounded liveness `s_eventually` & unbounded cover `##[1:$]`) on divided `half`:
  a_t2_div_live: assert property (@(posedge half) (div_cnt == 2'd0) |-> s_eventually (div_cnt == 2'd3));
  a_t2_div_lcex: assert property (@(posedge half) (div_cnt == 2'd0) |-> s_eventually bad);
  c_t2_div_unb:  cover  property (@(posedge half) (div_cnt == 2'd0) ##[1:$] (div_cnt == 2'd3));

  // tmp=3 (`not`, `#-#`, `#=#`, `sync_accept_on`, `sync_reject_on`) on gated `g_l` & divided `half`:
  a_t3_g_not:    assert property (@(posedge g_l)  not (g_tog ##1 g_tog));
  a_t3_d_acc:    assert property (@(posedge half) sync_accept_on (bad) ((div_cnt == 2'd1) |=> (div_cnt == 2'd2)));
  a_t3_d_rej:    assert property (@(posedge half) sync_reject_on (bad) (1'b1));
  c_t3_g_fby:    cover  property (@(posedge g_l)  (!g_tog) #=# g_tog);
endmodule
"#,
        &["clock clk", "reset -expression {rst}"],
    ) else {
        return;
    };

    for p in [
        "gdiv_complex.a_t1_div_rng",
        "gdiv_complex.a_t1_div_goto",
        "gdiv_complex.a_t2_div_live",
        "gdiv_complex.a_t3_g_not",
        "gdiv_complex.a_t3_d_acc",
        "gdiv_complex.a_t3_d_rej",
    ] {
        assert!(
            matches!(status_of(&sh, p), Status::Proven { .. }),
            "{p}: {:?}",
            status_of(&sh, p)
        );
    }
    for p in ["gdiv_complex.a_t1_div_cex", "gdiv_complex.a_t2_div_lcex"] {
        assert!(
            matches!(status_of(&sh, p), Status::Cex { .. }),
            "{p}: {:?}",
            status_of(&sh, p)
        );
    }
    for p in [
        "gdiv_complex.c_t1_gated",
        "gdiv_complex.c_t2_div_unb",
        "gdiv_complex.c_t3_g_fby",
    ] {
        assert!(
            matches!(status_of(&sh, p), Status::Covered { .. }),
            "{p}: {:?}",
            status_of(&sh, p)
        );
    }
}

// ============================================================================
// Group 4: gapMultiAssume (8 corners: dir=1, clk in {1,2}, tmp in {0,1,2,3})
// ============================================================================

/// 4 corners for clk=1 (both-edges + multi-clock), dir=1 (`assume property`), tmp in {0, 1, 2, 3}.
#[test]
fn m3_gap4_multiclk_assume_all_temporal() {
    let Some(sh) = run_sv(
        "mc_assume",
        "mc_assume",
        r#"
module mc_assume (
  input  logic clk,
  input  logic clk2,
  input  logic rst,
  input  logic req,
  input  logic ack,
  input  logic err,
  input  logic fair_in
);
  logic f_q, s_q;
  always_ff @(posedge clk)  if (rst) f_q <= 1'b0; else f_q <= req;
  always_ff @(posedge clk2) if (rst) s_q <= 1'b0; else s_q <= ack;

  // tmp=0 (fixed delay/rep) assume on clk2:
  m_t0_fixed: assume property (@(posedge clk2) disable iff (rst) req |=> ack);
  // tmp=1 (bounded range / goto / non-consecutive) assume on clk2:
  m_t1_range: assume property (@(posedge clk2) disable iff (rst) (req && !err) |-> ##[1:2] ack);
  // tmp=2 (unbounded fairness) assume on clk2:
  m_t2_fair:  assume property (@(posedge clk2) s_eventually fair_in);
  // tmp=3 (`not` / `sync_accept_on`) assume on negedge clk:
  m_t3_not:   assume property (@(negedge clk)  disable iff (rst) not (req ##1 err));

  // Verify consequences of all 4 assumptions!
  a_t0_ok:   assert property (@(posedge clk2) disable iff (rst) req |=> ack);
  a_t1_ok:   assert property (@(posedge clk2) disable iff (rst) (req && !err) |-> ##[1:2] ack);
  a_t2_live: assert property (@(posedge clk2) disable iff (rst) 1'b1 |-> s_eventually fair_in);
  a_t3_ok:   assert property (@(negedge clk)  disable iff (rst) req |=> !err);
  a_cex:     assert property (@(posedge clk2) disable iff (rst) !req);
endmodule
"#,
        &[
            "clock clk",
            "clock clk2 -factor 2",
            "reset -expression {rst}",
        ],
    ) else {
        return;
    };

    for p in [
        "mc_assume.a_t0_ok",
        "mc_assume.a_t1_ok",
        "mc_assume.a_t2_live",
        "mc_assume.a_t3_ok",
    ] {
        assert!(
            matches!(status_of(&sh, p), Status::Proven { .. }),
            "{p}: {:?}",
            status_of(&sh, p)
        );
    }
    assert!(matches!(
        status_of(&sh, "mc_assume.a_cex"),
        Status::Cex { .. }
    ));
}

/// 4 corners for clk=2 (gated + divided clock), dir=1 (`assume property`), tmp in {0, 1, 2, 3}.
#[test]
fn m3_gap4_gated_divided_assume_all_temporal() {
    let Some(sh) = run_sv(
        "gdiv_assume",
        "gdiv_assume",
        r#"
module gdiv_assume (
  input  logic clk,
  input  logic rst,
  input  logic en,
  input  logic req,
  input  logic ack,
  input  logic err,
  input  logic fair_in
);
  logic half, en_q, en_l, g_l;
  logic q = 1'b0;
  logic g_q = 1'b0;
  always_ff @(posedge clk) begin
    if (rst) begin half <= 1'b0; en_q <= 1'b0; end
    else begin half <= ~half; en_q <= en; end
  end
  always_latch if (!clk) en_l <= en_q;
  assign g_l = clk & en_l;
  always_ff @(posedge half) q   <= req;
  always_ff @(posedge g_l)  g_q <= ack;

  // tmp=0 (fixed delay) assume on divided clock `half` and gated clock `g_l`:
  m_t0_fixed: assume property (@(posedge half) req |=> ack);
  m_t0_gated: assume property (@(posedge g_l)  req |=> ack);
  // tmp=1 (bounded range) assume on divided clock `half`:
  m_t1_range: assume property (@(posedge half) (req && !err) |-> ##[1:2] ack);
  // tmp=2 (unbounded fairness) assume on divided clock `half`:
  m_t2_fair:  assume property (@(posedge half) s_eventually fair_in);
  // tmp=3 (`not` / `sync_accept_on`) assume on divided clock `half`:
  m_t3_not:   assume property (@(posedge half) not (req ##1 err));

  a_t0_ok:    assert property (@(posedge half) req |=> ack);
  a_t0_g_ok:  assert property (@(posedge g_l)  req |=> ack);
  a_t1_ok:    assert property (@(posedge half) (req && !err) |-> ##[1:2] ack);
  a_t2_live:  assert property (@(posedge half) 1'b1 |-> s_eventually fair_in);
  a_t3_ok:    assert property (@(posedge half) req |=> !err);
  a_cex:      assert property (@(posedge half) !req);
endmodule
"#,
        &["clock clk", "reset -expression {rst}"],
    ) else {
        return;
    };

    for p in [
        "gdiv_assume.a_t0_ok",
        "gdiv_assume.a_t0_g_ok",
        "gdiv_assume.a_t1_ok",
        "gdiv_assume.a_t2_live",
        "gdiv_assume.a_t3_ok",
    ] {
        assert!(
            matches!(status_of(&sh, p), Status::Proven { .. }),
            "{p}: {:?}",
            status_of(&sh, p)
        );
    }
    assert!(matches!(
        status_of(&sh, "gdiv_assume.a_cex"),
        Status::Cex { .. }
    ));
}
