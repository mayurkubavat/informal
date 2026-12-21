//! IEEE 1800-2023 SVA vacuity (§16.14.8), abort/disable semantics (§16.12.11),
//! and checker free-variable, procedural instantiation, and untyped `let`
//! substitution (§17.3, §11.12) end-to-end formal verification tests.

use informal_fpv::{Flavor, Session, Shell, Status, Vacuity};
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
    let p = std::env::temp_dir().join(format!("informal_sva_ext_{tag}_{}_{n}", std::process::id()));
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

fn prop_result(sh: &Shell, name: &str) -> (Status, Option<Vacuity>) {
    let s = sh.session.borrow();
    let p = s.props.iter().find(|p| p.name == name).unwrap_or_else(|| {
        let names: Vec<_> = s
            .props
            .iter()
            .map(|p| format!("{}={:?}/{:?}", p.name, p.status, p.vacuity))
            .collect();
        panic!("property `{name}` not found; available: {names:?}")
    });
    (p.status.clone(), p.vacuity)
}

/// IEEE 1800-2023 §16.14.8: vacuity witness semantics across unreachable
/// multi-cycle antecedents, reachable multi-attempt overlapping implications,
/// witness VCD generation, and always-accepted abort guards.
#[test]
fn vacuity_multi_attempt_implication_and_witness() {
    let dir = new_temp("vacuity_multi");
    let Some(sh) = make_shell(&dir, "run") else {
        return;
    };
    let sv_path = dir.0.join("vacuity_multi.sv");
    std::fs::write(
        &sv_path,
        r#"
module vacuity_multi (
  input  logic clk,
  input  logic rst,
  input  logic req,
  input  logic abort_sig,
  output logic valid,
  output logic ack_ok,
  output logic ack_bug
);
  logic       req_d1;
  logic       req_d2;
  logic [1:0] pipe_cnt;

  always_ff @(posedge clk) begin
    if (rst) begin
      req_d1   <= 1'b0;
      req_d2   <= 1'b0;
      valid    <= 1'b0;
      ack_ok   <= 1'b0;
      ack_bug  <= 1'b0;
      pipe_cnt <= 2'd0;
    end else begin
      req_d1   <= req;
      req_d2   <= req_d1;
      // `valid` asserts one cycle after `req`, so `req ##1 valid` holds whenever
      // `req` is asserted; `!req ##1 valid` is unreachable when `req` is low.
      valid    <= req;
      // Valid 2-cycle pipeline handles back-to-back overlapping requests cleanly.
      ack_ok   <= req_d1;
      // Buggy pipeline drops the second overlapping request when two requests
      // arrive on consecutive cycles (`req && req_d1`).
      ack_bug  <= req_d1 && !(req && req_d1);
      pipe_cnt <= req ? (pipe_cnt + 2'd1) : pipe_cnt;
    end
  end

  // Reachable multi-cycle overlapping implication: `req` at t, `valid` at t+1, `ack_ok` at t+2.
  a_multi_nonvac: assert property (@(posedge clk) disable iff (rst)
    (req ##1 valid) |=> ack_ok);

  // Back-to-back overlapping attempts: every `req` gets `ack_ok` two cycles later.
  a_overlap_ok: assert property (@(posedge clk) disable iff (rst)
    req |-> ##2 ack_ok);

  // Overlapping attempts on the buggy pipeline fail on the second consecutive `req`.
  a_overlap_bug: assert property (@(posedge clk) disable iff (rst)
    req |-> ##2 ack_bug);

  // Both `req` and `!valid` are individually reachable, yet `req ##1 !valid` never occurs
  // when `!rst`, making the proof vacuous per IEEE 1800-2023 §16.14.8.
  a_multi_vac: assert property (@(posedge clk) disable iff (rst)
    (req ##1 !valid) |=> ack_bug);

  // Always-true `sync_accept_on` vacuously proves an otherwise false consequent.
  a_abort_vac: assert property (@(posedge clk) disable iff (rst)
    sync_accept_on (1'b1) (req |=> 1'b0));

  // Always-true `sync_accept_on` without implication is also vacuous.
  a_abort_plain_vac: assert property (@(posedge clk) disable iff (rst)
    sync_accept_on (1'b1) (ack_ok && !ack_ok));

  // Conditionally aborted property with reachable `!abort_sig` is non-vacuous.
  a_abort_nonvac: assert property (@(posedge clk) disable iff (rst)
    sync_accept_on (abort_sig) (req |=> valid));
endmodule
"#,
    )
    .unwrap();

    sh.eval(&format!(
        "analyze -sv {{{}}}; elaborate -top vacuity_multi -create_related_covers {{precondition witness}}; \
         clock clk; reset -expression {{rst}}; set_prove_time_limit 20s; prove -all",
        sv_path.display()
    ))
    .unwrap();

    let (st, vac) = prop_result(&sh, "vacuity_multi.a_multi_nonvac");
    assert!(
        matches!(st, Status::Proven { .. }),
        "a_multi_nonvac: {st:?}"
    );
    assert_eq!(vac, Some(Vacuity::NonVacuous));

    let (st, vac) = prop_result(&sh, "vacuity_multi.a_overlap_ok");
    assert!(matches!(st, Status::Proven { .. }), "a_overlap_ok: {st:?}");
    assert_eq!(vac, Some(Vacuity::NonVacuous));

    let (st, _) = prop_result(&sh, "vacuity_multi.a_overlap_bug");
    assert!(matches!(st, Status::Cex { .. }), "a_overlap_bug: {st:?}");

    let (st, vac) = prop_result(&sh, "vacuity_multi.a_multi_vac");
    assert!(matches!(st, Status::Proven { .. }), "a_multi_vac: {st:?}");
    assert_eq!(vac, Some(Vacuity::Vacuous));

    let (st, vac) = prop_result(&sh, "vacuity_multi.a_abort_vac");
    assert!(matches!(st, Status::Proven { .. }), "a_abort_vac: {st:?}");
    assert_eq!(vac, Some(Vacuity::Vacuous));

    let (st, vac) = prop_result(&sh, "vacuity_multi.a_abort_plain_vac");
    assert!(
        matches!(st, Status::Proven { .. }),
        "a_abort_plain_vac: {st:?}"
    );
    assert_eq!(vac, Some(Vacuity::Vacuous));

    let (st, vac) = prop_result(&sh, "vacuity_multi.a_abort_nonvac");
    assert!(
        matches!(st, Status::Proven { .. }),
        "a_abort_nonvac: {st:?}"
    );
    assert_eq!(vac, Some(Vacuity::NonVacuous));

    let report = sh.eval("report").unwrap();
    assert!(report.contains("[vacuous]"), "{report}");
    assert!(report.contains("[non-vacuous]"), "{report}");

    let sess: serde_json::Value = serde_json::from_str(&sh.eval("session").unwrap()).unwrap();
    let multi_prop = sess["props"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == "vacuity_multi.a_multi_nonvac")
        .expect("vacuity_multi.a_multi_nonvac in session JSON");
    let wtrace = multi_prop["witness_trace"]
        .as_str()
        .expect("witness_trace must be populated for non-vacuous multi-cycle implication");
    assert!(
        dir.0.join("run").join(wtrace).is_file(),
        "missing witness VCD at {wtrace}"
    );
}

/// IEEE 1800-2023 §16.12.11: formal Annex F semantics for `disable iff`,
/// `sync_accept_on`, `sync_reject_on`, `accept_on`, `reject_on`, and
/// precedence between `disable iff` and nested abort operators.
#[test]
fn abort_disable_iff_sync_and_async_semantics() {
    let dir = new_temp("abort_disable");
    let Some(sh) = make_shell(&dir, "run") else {
        return;
    };
    let sv_path = dir.0.join("abort_disable.sv");
    std::fs::write(
        &sv_path,
        r#"
module abort_disable (
  input  logic clk,
  input  logic rst,
  input  logic clr,
  input  logic req,
  input  logic err,
  input  logic ok_abort,
  output logic ack,
  output logic ack_clr,
  output logic ack_gated,
  output logic never_err
);
  always_ff @(posedge clk) begin
    if (rst) begin
      ack       <= 1'b0;
      ack_clr   <= 1'b0;
      ack_gated <= 1'b0;
    end else begin
      ack       <= req;
      // `ack_clr` drops when `clr` fires mid-trace.
      ack_clr   <= clr ? 1'b0 : req;
      // `ack_gated` holds `req` unless `ok_abort` suppresses the response.
      ack_gated <= req && !ok_abort;
    end
  end

  assign never_err = 1'b0;

  // 1. `disable iff (rst || clr)`: holds when `clr` disables failing in-flight attempts,
  //    but fails without `clr` in `disable iff` when `clr` clears `ack_clr` after `req`.
  a_disable_ok:  assert property (@(posedge clk) disable iff (rst || clr) req |=> ack_clr);
  a_nodis_cex:   assert property (@(posedge clk) disable iff (rst) req |=> ack_clr);

  // 2. `sync_accept_on`: accepts when `ok_abort` suppresses `ack_gated`,
  //    and fails when `ok_abort` is not guarding the missing response.
  a_sync_acc_ok:  assert property (@(posedge clk) disable iff (rst)
    sync_accept_on (ok_abort) (req |=> ack_gated));
  a_sync_acc_cex: assert property (@(posedge clk) disable iff (rst)
    sync_accept_on (never_err) (req |=> ack_gated));

  // 3. `sync_reject_on`: produces CEX when `err` can fire even though `req |=> ack` holds;
  //    proves when reject condition never fires.
  a_sync_rej_cex: assert property (@(posedge clk) disable iff (rst)
    sync_reject_on (err) (req |=> ack));
  a_sync_rej_ok:  assert property (@(posedge clk) disable iff (rst)
    sync_reject_on (never_err) (req |=> ack));

  // 4. `accept_on`: accepts when `ok_abort` fires, CEX without abort guard.
  a_async_acc_ok:  assert property (@(posedge clk) disable iff (rst)
    accept_on (ok_abort) (req |=> ack_gated));
  a_async_acc_cex: assert property (@(posedge clk) disable iff (rst)
    accept_on (never_err) (req |=> ack_gated));

  // 5. `reject_on`: CEX when `err` can fire even though inner property holds;
  //    proves when reject condition never fires.
  a_async_rej_cex: assert property (@(posedge clk) disable iff (rst)
    reject_on (err) (req |=> ack));
  a_async_rej_ok:  assert property (@(posedge clk) disable iff (rst)
    reject_on (never_err) (req |=> ack));

  // 6. Precedence (IEEE 1800-2023 §16.12.11):
  //    - `disable iff (rst || clr)` takes priority over `sync_reject_on (clr)` and `reject_on (clr)`
  //      even on post-reset cycles where `clr` is freely asserted.
  a_dis_over_srej: assert property (@(posedge clk) disable iff (rst || clr)
    sync_reject_on (clr) (req |=> ack_clr));
  a_dis_over_arej: assert property (@(posedge clk) disable iff (rst || clr)
    reject_on (clr) (req |=> ack_clr));
  //    - Outer `sync_accept_on (err)` takes priority over inner `sync_reject_on (err)`.
  a_outer_acc_wins: assert property (@(posedge clk) disable iff (rst)
    sync_accept_on (err) (sync_reject_on (err) (req |=> ack)));
  //    - Outer `sync_reject_on (err)` takes priority over inner `sync_accept_on (err)`.
  a_outer_rej_wins: assert property (@(posedge clk) disable iff (rst)
    sync_reject_on (err) (sync_accept_on (err) (req |=> ack)));
endmodule
"#,
    )
    .unwrap();

    sh.eval(&format!(
        "analyze -sv {{{}}}; elaborate -top abort_disable; \
         clock clk; reset -expression {{rst}}; set_prove_time_limit 20s; prove -all",
        sv_path.display()
    ))
    .unwrap();

    for p in [
        "abort_disable.a_disable_ok",
        "abort_disable.a_sync_acc_ok",
        "abort_disable.a_sync_rej_ok",
        "abort_disable.a_async_acc_ok",
        "abort_disable.a_async_rej_ok",
        "abort_disable.a_dis_over_srej",
        "abort_disable.a_dis_over_arej",
        "abort_disable.a_outer_acc_wins",
    ] {
        let (st, _) = prop_result(&sh, p);
        assert!(matches!(st, Status::Proven { .. }), "{p}: {st:?}");
    }

    for p in [
        "abort_disable.a_nodis_cex",
        "abort_disable.a_sync_acc_cex",
        "abort_disable.a_sync_rej_cex",
        "abort_disable.a_async_acc_cex",
        "abort_disable.a_async_rej_cex",
        "abort_disable.a_outer_rej_wins",
    ] {
        let (st, _) = prop_result(&sh, p);
        assert!(matches!(st, Status::Cex { .. }), "{p}: {st:?}");
    }
}

/// IEEE 1800-2023 §17.3 & §11.12: `checker` `rand` / `rand const` free symbolic
/// variables, procedural `checker` instantiation inside `always_ff` with
/// `$inferred_clock` and `if (en)` enabling guard, `generate for` checker
/// instantiation, and untyped `let` substitution across package/module/checker scopes.
#[test]
fn checker_rand_procedural_instantiation_and_let_substitution() {
    let dir = new_temp("checker_proc_let");
    let Some(sh) = make_shell(&dir, "run") else {
        return;
    };
    let sv_path = dir.0.join("checker_proc_let.sv");
    std::fs::write(
        &sv_path,
        r#"
package chk_let_pkg;
  let pkg_in_range(x, lo, hi) = ((x >= lo) && (x <= hi));
endpackage

checker free_var_chk (
  input logic       clk,
  input logic       rst,
  input logic [3:0] q
);
  import chk_let_pkg::*;

  // Unconstrained free variable per cycle (`anyseq`) and constant free variable (`anyconst`).
  rand       logic [3:0] free_seq;
  rand const logic [3:0] free_const;

  let chk_lt(val, lim = 4'd8) = (val < lim);

  m_seq_lim:   assume property (@(posedge clk) free_seq <= 4'd7);
  m_const_lim: assume property (@(posedge clk) pkg_in_range(free_const, 4'd0, 4'd9));

  // `free_seq` satisfies its assumed bound, and can vary cycle-to-cycle.
  a_seq_lt8:      assert property (@(posedge clk) disable iff (rst) chk_lt(free_seq));
  a_seq_const_no: assert property (@(posedge clk) disable iff (rst) 1'b1 |=> (free_seq == $past(free_seq)));
  c_seq_changes:  cover  property (@(posedge clk) disable iff (rst) 1'b1 |=> (free_seq != $past(free_seq)));

  // `free_const` remains constant across cycles and can match any reachable counter value.
  a_const_stable: assert property (@(posedge clk) disable iff (rst) 1'b1 |=> (free_const == $past(free_const)));
  a_q_ne_const:   assert property (@(posedge clk) disable iff (rst) q != free_const);
  c_q_eq_const:   cover  property (@(posedge clk) disable iff (rst) q == free_const);
endchecker

checker proc_en_chk (
  input logic [3:0] q,
  input logic       rst,
  event             ev = $inferred_clock
);
  let is_even(v) = (v[0] == 1'b0);

  // Holds ONLY when the enclosing procedural `if (q[0] == 1'b0)` guard is propagated!
  a_guarded_even: assert property (@(ev) disable iff (rst) is_even(q));
  // Fails even under the guard because `q` can reach `4'd2`, `4'd4`, etc.
  a_guarded_cex:  assert property (@(ev) disable iff (rst) q == 4'd0);
endchecker

checker lane_chk (
  input logic       clk,
  input logic       rst,
  input logic [3:0] lane_q
);
  a_lane_ok: assert property (@(posedge clk) disable iff (rst) lane_q <= 4'd9);
endchecker

module checker_proc_dut (
  input  logic       clk,
  input  logic       rst,
  output logic [3:0] q
);
  import chk_let_pkg::*;

  let mod_ok(v, hi = 4'd9) = (v <= hi);

  always_ff @(posedge clk) begin
    if (rst) q <= 4'd0;
    else     q <= (q == 4'd9) ? 4'd0 : q + 4'd1;
  end

  // Direct checker instantiation with `rand` / `rand const` free vars and `let`.
  free_var_chk u_free (.clk(clk), .rst(rst), .q(q));

  // Procedural checker instantiation inside `always_ff` with `$inferred_clock` and `if` guard.
  always_ff @(posedge clk) begin
    if (!rst && (q[0] == 1'b0)) begin
      proc_en_chk u_proc (.q(q), .rst(rst));
    end
  end

  // Generate-loop checker instantiations.
  genvar i;
  generate
    for (i = 0; i < 2; i = i + 1) begin : g_lane
      lane_chk u_lane (.clk(clk), .rst(rst), .lane_q(q));
    end
  endgenerate

  // Module-level untyped `let` substitution in assertions and covers.
  a_let_mod: assert property (@(posedge clk) disable iff (rst) mod_ok(q));
  a_let_pkg: assert property (@(posedge clk) disable iff (rst) pkg_in_range(q, 4'd0, 4'd9));
  c_let_hit: cover  property (@(posedge clk) disable iff (rst) pkg_in_range(q, 4'd5, 4'd7));
endmodule
"#,
    )
    .unwrap();

    sh.eval(&format!(
        "analyze -sv {{{}}}; elaborate -top checker_proc_dut; \
         clock clk; reset -expression {{rst}}; set_prove_time_limit 20s; prove -all",
        sv_path.display()
    ))
    .unwrap();

    for p in [
        "checker_proc_dut.u_free.a_seq_lt8",
        "checker_proc_dut.u_free.a_const_stable",
        "checker_proc_dut.u_proc.a_guarded_even",
        "checker_proc_dut.g_lane[0].u_lane.a_lane_ok",
        "checker_proc_dut.g_lane[1].u_lane.a_lane_ok",
        "checker_proc_dut.a_let_mod",
        "checker_proc_dut.a_let_pkg",
    ] {
        let (st, _) = prop_result(&sh, p);
        assert!(matches!(st, Status::Proven { .. }), "{p}: {st:?}");
    }

    // Procedural guarded checker assertion must also be non-vacuous.
    let (_, vac) = prop_result(&sh, "checker_proc_dut.u_proc.a_guarded_even");
    assert_eq!(vac, Some(Vacuity::NonVacuous));

    for p in [
        "checker_proc_dut.u_free.a_seq_const_no",
        "checker_proc_dut.u_free.a_q_ne_const",
        "checker_proc_dut.u_proc.a_guarded_cex",
    ] {
        let (st, _) = prop_result(&sh, p);
        assert!(matches!(st, Status::Cex { .. }), "{p}: {st:?}");
    }

    for p in [
        "checker_proc_dut.u_free.c_seq_changes",
        "checker_proc_dut.u_free.c_q_eq_const",
        "checker_proc_dut.c_let_hit",
    ] {
        let (st, _) = prop_result(&sh, p);
        assert!(matches!(st, Status::Covered { .. }), "{p}: {st:?}");
    }
}
