//! Integration tests for multi-clock ratio/phase alignment, reset/$initstate
//! alignment, and asynchronous CDC/RDC metastability injection across BMC CEX,
//! IC3/PDR, liveness-to-safety, and Certifaiger witnesses.

mod common;

use common::{core_engines, prop_status, verify_certifaiger_dir};
use informal_fpv::{Flavor, Session, Shell};
use std::path::PathBuf;

fn temp_dir(tag: &str) -> PathBuf {
    common::temp_dir("informal-multiclk-cdc", tag)
}

#[test]
fn multiclock_ratio_phase_reset_initstate_ic3_and_certifaiger() {
    let Some(eng) = core_engines() else { return };
    let dir = temp_dir("multiclk_ratio_phase");

    let sv = dir.join("mclk_ratio.sv");
    std::fs::write(
        &sv,
        r#"
module mclk_ratio (
  input  logic clk_fast,
  input  logic clk_slow,
  input  logic rst,
  output logic [3:0] f_cnt,
  output logic [3:0] s_cnt
);
  always_ff @(posedge clk_fast) if (rst) f_cnt <= 4'd0; else f_cnt <= f_cnt + 4'd1;
  always_ff @(posedge clk_slow) if (rst) s_cnt <= 4'd0; else s_cnt <= s_cnt + 4'd1;

  a_slow_step: assert property (@(posedge clk_slow) disable iff (rst)
    1'b1 |=> s_cnt == ($past(s_cnt) + 4'd1));
  a_wrong_fast_on_slow: assert property (@(posedge clk_slow) disable iff (rst)
    1'b1 |=> f_cnt == ($past(f_cnt) + 4'd1));
endmodule
"#,
    )
    .unwrap();

    // 1. Rational 2:1 clock ratio with phase 0 vs phase 1, proved via IC3/PDR + Certifaiger.
    let cert_p0 = dir.join("certs_p0");
    let mut s_p0 = Session::new(eng.clone(), dir.join("work_p0"));
    s_p0.certificates = Some(cert_p0.clone());
    let sh_p0 = Shell::new(s_p0, Flavor::Jg);
    sh_p0
        .eval(&format!(
            "analyze -sv12 {{{}}}\n\
             elaborate -top mclk_ratio\n\
             clock clk_fast\n\
             clock clk_slow -factor 2 -phase 0\n\
             reset -expression {{rst}}\n\
             assert -name a_phase0_rel {{((s_cnt - 4'd1) << 1) == (f_cnt & 4'hE)}}\n\
             assert -name a_phase1_rel {{(s_cnt << 1) == (f_cnt + {{3'b0, f_cnt[0]}})}}\n\
             set_engines informal-ic3; set_prove_time_limit 30s\n\
             prove -property a_phase0_rel\n\
             prove -property mclk_ratio.a_slow_step\n\
             set_engines informal-bmc\n\
             prove -property a_phase1_rel\n\
             prove -property mclk_ratio.a_wrong_fast_on_slow",
            sv.display()
        ))
        .unwrap();
    assert_eq!(prop_status(&sh_p0, "a_phase0_rel").word(), "proven");
    assert_eq!(
        prop_status(&sh_p0, "mclk_ratio.a_slow_step").word(),
        "proven"
    );
    assert_eq!(prop_status(&sh_p0, "a_phase1_rel").word(), "cex");
    assert_eq!(
        prop_status(&sh_p0, "mclk_ratio.a_wrong_fast_on_slow").word(),
        "cex"
    );
    assert!(verify_certifaiger_dir(&cert_p0) >= 2);

    // Phase 1 flips which relation holds!
    let sh_p1 = Shell::new(Session::new(eng.clone(), dir.join("work_p1")), Flavor::Jg);
    sh_p1
        .eval(&format!(
            "analyze -sv12 {{{}}}\n\
             elaborate -top mclk_ratio\n\
             clock clk_fast\n\
             clock clk_slow -factor 2 -phase 1\n\
             reset -expression {{rst}}\n\
             assert -name a_phase0_rel {{((s_cnt - 4'd1) << 1) == (f_cnt & 4'hE)}}\n\
             assert -name a_phase1_rel {{(s_cnt << 1) == (f_cnt + {{3'b0, f_cnt[0]}})}}\n\
             prove -all",
            sv.display()
        ))
        .unwrap();
    assert_eq!(prop_status(&sh_p1, "a_phase0_rel").word(), "cex");
    assert_eq!(prop_status(&sh_p1, "a_phase1_rel").word(), "proven");

    // 2. Explicit reset-sequence vs cycle-0 `$initstate`-aligned initial-state checks.
    let init_sv = dir.join("reset_init_align.sv");
    std::fs::write(
        &init_sv,
        r#"
module reset_init_align (
  input  logic clk,
  input  logic rst,
  input  logic en,
  output logic [3:0] cnt
);
  initial begin
    cnt = 4'd0;
    a_init_zero: assert (cnt == 4'd0);
  end
  always_ff @(posedge clk) begin
    if (rst) cnt <= 4'd0;
    else if (en && cnt < 4'd10) cnt <= cnt + 4'd1;
  end
  a_post_reset_bound: assert property (@(posedge clk) disable iff (rst) cnt <= 4'd10);
endmodule
"#,
    )
    .unwrap();
    let cert_init = dir.join("certs_init");
    let mut s_init = Session::new(eng, dir.join("work_init"));
    s_init.certificates = Some(cert_init.clone());
    let sh_init = Shell::new(s_init, Flavor::Jg);
    sh_init
        .eval(&format!(
            "set_lowering verify_initial_checks on\n\
             analyze -sv12 {{{}}}\n\
             elaborate -top reset_init_align\n\
             clock clk; reset -expression {{rst}}\n\
             set_engines informal-ic3; set_prove_time_limit 30s\n\
             prove -all",
            init_sv.display()
        ))
        .unwrap();
    assert_eq!(
        prop_status(&sh_init, "reset_init_align.a_init_zero").word(),
        "proven"
    );
    assert_eq!(
        prop_status(&sh_init, "reset_init_align.a_post_reset_bound").word(),
        "proven"
    );
    assert!(verify_certifaiger_dir(&cert_init) >= 2);
}

#[test]
fn cdc_rdc_metastability_injection_bounded_cex_ic3_l2s_and_certifaiger() {
    let Some(eng) = core_engines() else { return };
    let dir = temp_dir("cdc_rdc_meta");

    // Asynchronous multi-clock CDC + RDC formal model with arbitrary relative clock-tick
    // interleaving (`src_tick` and `dst_tick` free primary inputs -> every possible
    // irrational/asynchronous ratio and phase!) and explicit metastability injection:
    // - When `src_pulse` toggles on `src_tick` across the clock boundary, the first
    //   destination flop may sample a nondeterministic metastability value (`meta_val`)
    //   instead of the clean source value; the second FF (`sync2_q`) resolves metastability
    //   when the source holds its request stable until acknowledged (2-phase handshake).
    // - Unsynchronized direct crossing (`unsync_dst_q`) observes metastability directly -> CEX!
    // - Unsynchronized RDC (`rdc_unsync_q` fed by async-reset domain without reset sync) -> CEX!
    // - Synchronized 2-FF RDC (`rdc_sync2_q`) with destination reset release -> PROVEN!
    let sv = dir.join("async_cdc_rdc.sv");
    std::fs::write(
        &sv,
        r#"
module async_cdc_rdc (
  input  logic clk,
  input  logic rst_n,
  input  logic src_tick,
  input  logic dst_tick,
  input  logic meta_cdc,
  input  logic meta_rdc,
  input  logic send_req,
  input  logic src_local_rst,
  output logic hs_err_sync,
  output logic hs_err_unsync,
  output logic rdc_glitch_unsync,
  output logic rdc_glitch_sync
);
  // 2-phase (toggle) CDC handshake with 2-FF synchronizers in both directions.
  logic src_req_q, src_req_prev_q;
  logic dst_sync1_q, dst_sync2_q, dst_ack_q, dst_ack_prev_q;
  logic src_ack_s1_q, src_ack_s2_q;
  logic unsync_dst_q;

  wire src_req_changed = (src_req_q != src_req_prev_q);
  wire dst_ack_changed = (dst_ack_q != dst_ack_prev_q);

  // Source domain (advances on arbitrary `src_tick`):
  always_ff @(posedge clk) begin
    if (!rst_n) begin
      src_req_q      <= 1'b0;
      src_req_prev_q <= 1'b0;
      src_ack_s1_q   <= 1'b0;
      src_ack_s2_q   <= 1'b0;
    end else begin
      // Track actual single-step edge transitions of `src_req_q` (metastability window).
      src_req_prev_q <= src_req_q;
      if (src_tick) begin
        // 2-FF sync of dst_ack back into src domain (metastable only while dst_ack changes).
        src_ack_s1_q <= dst_ack_changed ? meta_cdc : dst_ack_q;
        src_ack_s2_q <= src_ack_s1_q;
        // Only launch a new toggle when previous toggle was acknowledged!
        if (send_req && (src_req_q == src_ack_s2_q))
          src_req_q <= ~src_req_q;
      end
    end
  end

  // Destination domain (advances on arbitrary `dst_tick`):
  always_ff @(posedge clk) begin
    if (!rst_n) begin
      dst_sync1_q    <= 1'b0;
      dst_sync2_q    <= 1'b0;
      dst_ack_q      <= 1'b0;
      dst_ack_prev_q <= 1'b0;
      unsync_dst_q   <= 1'b0;
    end else begin
      dst_ack_prev_q <= dst_ack_q;
      if (dst_tick) begin
        // Stage-1 FF may go metastable ONLY when src_req actually transitions!
        dst_sync1_q  <= src_req_changed ? meta_cdc : src_req_q;
        dst_sync2_q  <= dst_sync1_q;
        // Ack follows resolved 2-FF synchronizer output.
        dst_ack_q    <= dst_sync2_q;
        // Unsynchronized crossing: single-stage direct capture with metastability injection!
        unsync_dst_q <= src_req_changed ? meta_cdc : src_req_q;
      end
    end
  end

  // Safety of 2-FF handshake: when source and destination agree AND no transition is in flight
  // (`!src_req_changed`), once `dst_sync1_q == src_req_q`, the resolved stage-2 output
  // `dst_sync2_q` never disagrees with `dst_ack_q` on idle; equivalently, the synchronizer
  // never launches a new `src_req_q` toggle while a prior toggle is unacknowledged
  // (`src_req_q != dst_ack_q` -> `src_req_q` stays held stable!).
  logic src_launched_while_pending_q;
  always_ff @(posedge clk) begin
    if (!rst_n)
      src_launched_while_pending_q <= 1'b0;
    else if (src_tick && send_req && (src_req_q == src_ack_s2_q))
      src_launched_while_pending_q <= (src_req_q != dst_ack_q) && (src_req_q != dst_sync2_q);
    else
      src_launched_while_pending_q <= 1'b0;
  end
  assign hs_err_sync = src_launched_while_pending_q;

  // Unsynchronized single-stage capture can corrupt `unsync_dst_q` to disagree with `src_req_q`
  // on the very cycle after `dst_tick` sampled during the `src_req_changed` metastability window!
  logic unsync_meta_window_q;
  always_ff @(posedge clk) begin
    if (!rst_n)
      unsync_meta_window_q <= 1'b0;
    else
      unsync_meta_window_q <= dst_tick && src_req_changed;
  end
  assign hs_err_unsync = unsync_meta_window_q && (unsync_dst_q != src_req_q);

  // RDC (Reset Domain Crossing):
  // Source flop `rdc_src_q` is reset by `src_local_rst` while destination runs on `dst_tick`.
  logic rdc_src_q, rdc_src_prev_q;
  logic rdc_unsync_cap_q;
  logic rdc_rst_s1_q, rdc_rst_s2_q, rdc_sync_cap_q;
  wire  rdc_src_changed = (rdc_src_q != rdc_src_prev_q);

  always_ff @(posedge clk) begin
    if (!rst_n || src_local_rst) begin
      rdc_src_q      <= 1'b0;
      rdc_src_prev_q <= 1'b0;
    end else begin
      rdc_src_prev_q <= rdc_src_q;
      if (src_tick)
        rdc_src_q <= 1'b1;
    end
  end

  // Unsynchronized RDC destination flop (no reset synchronizer!):
  always_ff @(posedge clk) begin
    if (!rst_n) begin
      rdc_unsync_cap_q <= 1'b0;
    end else if (dst_tick) begin
      // Captures metastable value when src_local_rst asserts asynchronously!
      rdc_unsync_cap_q <= (src_local_rst || rdc_src_changed) ? meta_rdc : rdc_src_q;
    end
  end

  // Synchronized RDC destination domain: async-assert, sync-deassert 2-FF reset synchronizer!
  always_ff @(posedge clk) begin
    if (!rst_n || src_local_rst) begin
      rdc_rst_s1_q   <= 1'b1;
      rdc_rst_s2_q   <= 1'b1;
      rdc_sync_cap_q <= 1'b0;
    end else if (dst_tick) begin
      rdc_rst_s1_q   <= 1'b0;
      rdc_rst_s2_q   <= rdc_rst_s1_q;
      rdc_sync_cap_q <= rdc_rst_s2_q ? 1'b0 : rdc_src_q;
    end
  end

  // While reset synchronizer is asserted (`rdc_rst_s2_q == 1`) after local reset asserts,
  // a synchronized RDC guarantees destination output is strictly 0 (zero glitch!), whereas
  // the unsynchronized RDC flop can still glitch high under `src_local_rst`!
  assign rdc_glitch_unsync = src_local_rst && rdc_unsync_cap_q;
  assign rdc_glitch_sync   = rdc_rst_s2_q && rdc_sync_cap_q;

  // Fairness constraints for asynchronous clocks (both clocks keep ticking infinitely often):
  m_fair_src: assume property (@(posedge clk) disable iff (!rst_n) s_eventually src_tick);
  m_fair_dst: assume property (@(posedge clk) disable iff (!rst_n) s_eventually dst_tick);

  // 1. 2-FF CDC synchronizer safety (PROVEN unbounded by IC3 + Certifaiger):
  a_cdc_2ff_safe: assert property (@(posedge clk) disable iff (!rst_n) !hs_err_sync);
  // 2. Unsynchronized CDC metastability bug (CAUGHT via bounded CEX + VCD):
  a_cdc_unsync_bug: assert property (@(posedge clk) disable iff (!rst_n) !hs_err_unsync);
  // 3. Synchronized RDC safety (PROVEN unbounded by IC3 + Certifaiger):
  a_rdc_sync_safe: assert property (@(posedge clk) disable iff (!rst_n) !rdc_glitch_sync);
  // 4. Unsynchronized RDC glitch bug (CAUGHT via bounded CEX + VCD):
  a_rdc_unsync_bug: assert property (@(posedge clk) disable iff (!rst_n) !rdc_glitch_unsync);
  // 5. Liveness (l2s) under fair asynchronous clock ticks: any pending CDC toggle is eventually acknowledged!
  a_cdc_live_ack: assert property (@(posedge clk) disable iff (!rst_n)
    (src_req_q != dst_ack_q) |-> s_eventually (src_req_q == dst_ack_q));
endmodule
"#,
    )
    .unwrap();

    // 1. Unbounded IC3/PDR + Certifaiger witnesses for 2-FF CDC & synchronized RDC safety.
    let cert_dir = dir.join("certs_cdc_rdc");
    let mut s = Session::new(eng.clone(), dir.join("work_cdc"));
    s.certificates = Some(cert_dir.clone());
    let sh = Shell::new(s, Flavor::Jg);
    sh.eval(&format!(
        "analyze -sv12 {{{}}}\n\
         elaborate -top async_cdc_rdc\n\
         clock clk; reset {{!rst_n}}\n\
         set_engines informal-ic3; set_prove_time_limit 30s\n\
         prove -property async_cdc_rdc.a_cdc_2ff_safe\n\
         prove -property async_cdc_rdc.a_rdc_sync_safe",
        sv.display()
    ))
    .unwrap();
    assert_eq!(
        prop_status(&sh, "async_cdc_rdc.a_cdc_2ff_safe").word(),
        "proven"
    );
    assert_eq!(
        prop_status(&sh, "async_cdc_rdc.a_rdc_sync_safe").word(),
        "proven"
    );
    assert!(verify_certifaiger_dir(&cert_dir) >= 2);

    // 2. Bounded CEX + VCD replay catching unsynchronized CDC & RDC metastability bugs!
    sh.eval(
        "set_engines informal-bmc\n\
         prove -property async_cdc_rdc.a_cdc_unsync_bug\n\
         prove -property async_cdc_rdc.a_rdc_unsync_bug",
    )
    .unwrap();
    assert_eq!(
        prop_status(&sh, "async_cdc_rdc.a_cdc_unsync_bug").word(),
        "cex"
    );
    assert_eq!(
        prop_status(&sh, "async_cdc_rdc.a_rdc_unsync_bug").word(),
        "cex"
    );
    {
        let sess = sh.session.borrow();
        for pname in [
            "async_cdc_rdc.a_cdc_unsync_bug",
            "async_cdc_rdc.a_rdc_unsync_bug",
        ] {
            let p = sess.props.iter().find(|p| p.name == pname).unwrap();
            assert!(p.trace.is_some(), "{pname} must write a replayed VCD trace");
        }
    }

    // 3. Liveness-to-safety (`l2s`) proving async CDC handshake completion under fair async ticks!
    let sh_live = Shell::new(Session::new(eng, dir.join("work_cdc_live")), Flavor::Jg);
    sh_live
        .eval(&format!(
            "analyze -sv12 {{{}}}\n\
             elaborate -top async_cdc_rdc\n\
             clock clk; reset {{!rst_n}}\n\
             set_prove_time_limit 30s\n\
             prove -property async_cdc_rdc.a_cdc_live_ack",
            sv.display()
        ))
        .unwrap();
    assert_eq!(
        prop_status(&sh_live, "async_cdc_rdc.a_cdc_live_ack").word(),
        "proven"
    );
}
