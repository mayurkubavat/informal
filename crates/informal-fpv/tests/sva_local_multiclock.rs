//! IEEE 1800-2023 formal conformance suite covering SVA sequence/property local
//! variables, multiple & chained match items, and multi-clock sequences &
//! implications (`|->`, `|=>`, `##1`, both-edges, and CDC local-variable flow)
//! (§16.10–§16.13).

mod common;

use common::{make_shell, prop_status as status_of, verify_certifaiger_dir, TempDir};
use informal_fpv::Status;

fn new_temp(tag: &str) -> TempDir {
    common::new_temp("informal_sva_local", tag)
}

/// Proves SVA sequence/property local variables and sequence match items via
/// IC3/PDR + Certifaiger and detects data-corruption bugs with BMC CEX:
/// - Named `sequence` declaring a local variable (`sequence s; logic [7:0] v; (req, v = din) ##2 (ack && dout == v); endsequence`).
/// - Property local variables with overlapping back-to-back pipeline transactions.
/// - Multiple match items in one cycle (`(req, v = din, w = din ^ 8'h5A)`).
/// - Chained match-item updates (`(a, v = x) ##1 (b, v = v + 8'd1) |=> (dout == v)` and `v++`).
/// - Unbounded prophecy local variables (`##[1:$]`).
#[test]
fn sva_local_variables_and_match_items() {
    let dir = new_temp("sva_local");
    let cert_dir = dir.0.join("certs");
    let Some(sh) = make_shell(&dir, "work", Some(cert_dir.clone())) else {
        return;
    };
    let sv_path = dir.0.join("sva_local_pipe.sv");
    std::fs::write(
        &sv_path,
        r#"
module sva_local_pipe (
  input  logic       clk,
  input  logic       rst,
  input  logic       req,
  input  logic       step_b,
  input  logic [7:0] din,
  output logic       ack,
  output logic [7:0] dout,
  output logic [7:0] dout_xor,
  output logic [7:0] dout_inc,
  output logic [7:0] dout_bug
);
  logic       v1;
  logic [7:0] d1;
  logic [7:0] x1;
  logic [7:0] inc1;

  always_ff @(posedge clk) begin
    if (rst) begin
      v1       <= 1'b0;
      ack      <= 1'b0;
      d1       <= 8'd0;
      dout     <= 8'd0;
      x1       <= 8'd0;
      dout_xor <= 8'd0;
      inc1     <= 8'd0;
      dout_inc <= 8'd0;
      dout_bug <= 8'd0;
    end else begin
      v1       <= req;
      ack      <= v1;
      d1       <= din;
      dout     <= d1;
      x1       <= din ^ 8'h5A;
      dout_xor <= x1;
      // Stage 1 captures `din`; stage 2 increments by 1 when `step_b` holds.
      inc1     <= din;
      dout_inc <= step_b ? (inc1 + 8'd1) : inc1;
      // Buggy datapath flips bit 0 when din == 8'hA5.
      dout_bug <= (d1 == 8'hA5) ? (d1 ^ 8'h01) : d1;
    end
  end

  // 1. Named sequence with local variable used in cover property.
  sequence s_capture_match;
    logic [7:0] v;
    (req, v = din) ##2 (ack && dout == v);
  endsequence
  c_seq_local_hit: cover property (@(posedge clk) disable iff (rst) s_capture_match);

  // 2. Property with single local variable across 2-cycle overlapping pipeline.
  property p_pipe_data;
    logic [7:0] v;
    @(posedge clk) disable iff (rst)
      (req, v = din) |-> ##2 (ack && dout == v);
  endproperty
  a_pipe_local_ok: assert property (p_pipe_data);

  // 3. Multiple match items in a single cycle `(req, v = din, w = din ^ 8'h5A)`.
  property p_multi_match_items;
    logic [7:0] v, w;
    @(posedge clk) disable iff (rst)
      (req, v = din, w = din ^ 8'h5A) |-> ##2 (ack && dout == v && dout_xor == w);
  endproperty
  a_multi_match_ok: assert property (p_multi_match_items);

  // 4. Chained local-variable update across cycles `(req, v = din) ##1 (step_b, v = v + 8'd1)`.
  property p_chained_update;
    logic [7:0] v;
    @(posedge clk) disable iff (rst)
      (req, v = din) ##1 (step_b, v = v + 8'd1) |=> (dout_inc == v);
  endproperty
  a_chained_update_ok: assert property (p_chained_update);

  // 5. Postfix increment match item `(step_b, v++)`.
  property p_chained_inc_op;
    logic [7:0] v;
    @(posedge clk) disable iff (rst)
      (req, v = din) ##1 (step_b, v++) |=> (dout_inc == v);
  endproperty
  a_chained_inc_op_ok: assert property (p_chained_inc_op);

  // 6. Named sequence with chained updates in cover property.
  sequence s_chained_cover;
    logic [7:0] v;
    (req, v = din) ##1 (step_b, v = v + 8'd1) ##1 (dout_inc == v);
  endsequence
  c_chained_seq_hit: cover property (@(posedge clk) disable iff (rst) s_chained_cover);

  // 7. Unbounded prophecy local variable (`##[1:$]`).
  property p_unbounded_prophecy;
    logic [7:0] v;
    @(posedge clk) disable iff (rst)
      (req, v = din) |-> ##[1:$] (ack && dout == v);
  endproperty
  a_unbounded_local_ok: assert property (p_unbounded_prophecy);

  // --- Negative assertions (must be caught with BMC CEX) ---

  // Catches bit-0 corruption in `dout_bug` when `din == 8'hA5`.
  property p_pipe_bug;
    logic [7:0] v;
    @(posedge clk) disable iff (rst)
      (req, v = din) |-> ##2 (ack && dout_bug == v);
  endproperty
  a_pipe_local_bug: assert property (p_pipe_bug);

  // Catches wrong chained arithmetic (`v + 8'd2` vs DUT's `+ 8'd1`).
  property p_chained_bug;
    logic [7:0] v;
    @(posedge clk) disable iff (rst)
      (req, v = din) ##1 (step_b, v = v + 8'd2) |=> (dout_inc == v);
  endproperty
  a_chained_update_bug: assert property (p_chained_bug);
endmodule
"#,
    )
    .unwrap();

    sh.eval(&format!(
        "analyze -sv {{{}}}\n\
         elaborate -top sva_local_pipe\n\
         clock clk\n\
         reset -expression {{rst}}\n\
         set_prove_time_limit 20s\n\
         set_engines informal-ic3\n\
         prove -property sva_local_pipe.a_pipe_local_ok\n\
         prove -property sva_local_pipe.a_multi_match_ok\n\
         prove -property sva_local_pipe.a_chained_update_ok\n\
         prove -property sva_local_pipe.a_chained_inc_op_ok\n\
         prove -property sva_local_pipe.a_unbounded_local_ok\n\
         set_engines informal-bmc\n\
         prove -property sva_local_pipe.c_seq_local_hit\n\
         prove -property sva_local_pipe.c_chained_seq_hit\n\
         prove -property sva_local_pipe.a_pipe_local_bug\n\
         prove -property sva_local_pipe.a_chained_update_bug",
        sv_path.display()
    ))
    .unwrap();

    for p in [
        "sva_local_pipe.a_pipe_local_ok",
        "sva_local_pipe.a_multi_match_ok",
        "sva_local_pipe.a_chained_update_ok",
        "sva_local_pipe.a_chained_inc_op_ok",
        "sva_local_pipe.a_unbounded_local_ok",
    ] {
        let st = status_of(&sh, p);
        assert!(matches!(st, Status::Proven { .. }), "{p}: {st:?}");
    }

    for c in [
        "sva_local_pipe.c_seq_local_hit",
        "sva_local_pipe.c_chained_seq_hit",
    ] {
        let st = status_of(&sh, c);
        assert!(matches!(st, Status::Covered { .. }), "{c}: {st:?}");
    }

    for p in [
        "sva_local_pipe.a_pipe_local_bug",
        "sva_local_pipe.a_chained_update_bug",
    ] {
        let st = status_of(&sh, p);
        assert!(matches!(st, Status::Cex { .. }), "{p}: {st:?}");
    }

    assert!(
        verify_certifaiger_dir(&cert_dir) >= 1,
        "expected Certifaiger witness for proved SVA local-variable properties"
    );
}

// ============================================================================
// 3B. IEEE 1800-2023 §16.13 — Multi-clock sequences & properties
// ============================================================================

/// Proves multi-clock SVA sequences and implications across distinct clock domains
/// via IC3/PDR + Certifaiger and catches timing/phase/data bugs with BMC CEX:
/// - `@(posedge clk_a) req |-> @(posedge clk_b) ack` under BOTH non-coinciding edges
///   (`phase 0`) and coinciding edges (`phase 1`), verifying exact IEEE 1800-2023 §16.13.3
///   overlapped vs non-overlapped (`|=>`) semantics.
/// - `@(posedge clk_a) req |=> @(posedge clk_b) ack` across 2:1 and 1:2 clock ratios,
///   including simultaneous-edge back-to-back requests.
/// - Multi-clock sequence concatenation `@(posedge clk_a) a ##1 @(posedge clk_b) b`
///   as bare assertion, cover property, and implication antecedent.
/// - Local variable captured on `clk_a` checked on `clk_b` across clock domains.
/// - Both-edges (`@(posedge clk) ... |=> @(negedge clk) ...`) multi-clock implication.
#[test]
fn sva_multiclock_sequences_and_implications() {
    let dir = new_temp("sva_multiclk");
    let cert_dir = dir.0.join("certs");

    // --- Part 1: Coinciding edges (clk_a factor 1 phase 0, clk_b factor 2 phase 1) ---
    // clk_a rises at steps 0, 2, 4, 6, ...
    // clk_b rises at steps 2, 6, 10, ... (coincides with every odd clk_a tick!).
    let sv_coincide = dir.0.join("mc_coincide.sv");
    std::fs::write(
        &sv_coincide,
        r#"
module mc_coincide (
  input  logic       clk_a,
  input  logic       clk_b,
  input  logic       rst,
  input  logic       req,
  input  logic [7:0] din,
  output logic       ack_aligned,
  output logic       ack_strict,
  output logic [7:0] dout_b,
  output logic       always_a,
  output logic       always_b,
  output logic       bad_b
);
  // Hold a pending flag from clk_a to clk_b:
  // When `req` fires on clk_a, `hold_a` latches for non-coinciding ticks and
  // `ack_aligned = req || hold_a` is 1 at the nearest clk_b tick (t2 >= t1).
  logic [1:0] src_s;
  logic [1:0] dst_s;
  logic       pend_strict;
  assign pend_strict = (src_s != dst_s);

  always_ff @(posedge clk_a or posedge rst) begin
    if (rst) begin
      src_s <= 2'd0;
    end else if (req) begin
      if (src_s == dst_s)
        src_s <= (dst_s == 2'd0) ? 2'd1 : (dst_s == 2'd1) ? 2'd2 : 2'd0;
      else
        src_s <= 2'd3 - src_s - dst_s;
    end
  end

  always_ff @(posedge clk_b or posedge rst) begin
    if (rst) begin
      dst_s      <= 2'd0;
      ack_strict <= 1'b0;
      bad_b      <= 1'b0;
    end else begin
      dst_s      <= src_s;
      ack_strict <= pend_strict;
      // Drops ack when req happens to be 1 at the same time as pend_strict.
      bad_b      <= pend_strict && !req;
    end
  end

  // Combinational aligned ack: high whenever a request arrived strictly earlier
  // OR is arriving right now on a coinciding edge.
  assign ack_aligned = pend_strict || req;

  // Steady data transfer across clock domains: hold `din` stable while `req` is set
  // until clk_b captures it.
  logic [7:0] latch_data;
  always_ff @(posedge clk_a or posedge rst) begin
    if (rst) latch_data <= 8'd0;
    else if (req) latch_data <= din;
  end
  // For CDC local-variable check, assume `req` is separated so `latch_data` is not
  // overwritten before `clk_b` samples `dout_b <= latch_data`.
  m_single_inflight: assume property (@(posedge clk_a) disable iff (rst)
    req |=> !req);
  always_ff @(posedge clk_b or posedge rst) begin
    if (rst) dout_b <= 8'd0;
    else dout_b <= latch_data;
  end

  assign always_a = !rst;
  assign always_b = !rst;

  // 1. Overlapped `|->` across coinciding edges: must see `ack_aligned` at t2 >= t1.
  a_mc_overlap_ok: assert property (@(posedge clk_a) disable iff (rst)
    req |-> @(posedge clk_b) ack_aligned);

  // 2. Non-overlapped `|=>` across coinciding edges: must see `pend_strict` at strictly
  //    next clk_b tick (t2 > t1), and `ack_strict` one clk_b cycle after that (`##1`).
  a_mc_nonoverlap_ok: assert property (@(posedge clk_a) disable iff (rst)
    req |=> @(posedge clk_b) pend_strict);

  a_mc_nonoverlap_d1_ok: assert property (@(posedge clk_a) disable iff (rst)
    req |=> @(posedge clk_b) ##1 ack_strict);

  // 3. Distinguishes `|->` from `|=>` on coinciding edges:
  //    When `req` arrives ON a coinciding edge (with no prior pending request),
  //    `pend_strict` is STILL 0 at that coinciding tick — so `|-> pend_strict` MUST FAIL
  //    while `|=> pend_strict` PROVES!
  a_mc_overlap_strict_cex: assert property (@(posedge clk_a) disable iff (rst)
    req |-> @(posedge clk_b) pend_strict);

  // 4. Multi-clock sequence concatenation `@(posedge clk_a) a ##1 @(posedge clk_b) b`.
  a_mc_concat_ok: assert property (@(posedge clk_a) disable iff (rst)
    always_a ##1 @(posedge clk_b) always_b);

  c_mc_concat_hit: cover property (@(posedge clk_a) disable iff (rst)
    req ##1 @(posedge clk_b) pend_strict);

  // 5. Multi-clock sequence as implication antecedent.
  a_mc_seq_ant_ok: assert property (@(posedge clk_a) disable iff (rst)
    (req ##1 @(posedge clk_b) pend_strict) |=> @(posedge clk_b) ack_strict);

  // 6. Local variable captured on `clk_a` verified across `clk_b`!
  property p_mc_local_data;
    logic [7:0] v;
    @(posedge clk_a) disable iff (rst)
      (req, v = din) |=> @(posedge clk_b) ##1 (dout_b == v);
  endproperty
  a_mc_local_ok: assert property (p_mc_local_data);

  // 7. Buggy multi-clock response (`bad_b` drops when `req` coincides with `pend_strict`).
  a_mc_bad_cex: assert property (@(posedge clk_a) disable iff (rst)
    req |=> @(posedge clk_b) ##1 bad_b);

  // 8. Buggy bare multi-clock sequence assertion (`req` is not always high on `clk_a`).
  a_mc_concat_cex: assert property (@(posedge clk_a) disable iff (rst)
    req ##1 @(posedge clk_b) always_b);
endmodule
"#,
    )
    .unwrap();

    let Some(sh) = make_shell(&dir, "work_coincide", Some(cert_dir.clone())) else {
        return;
    };
    sh.eval(&format!(
        "analyze -sv {{{}}}\n\
         elaborate -top mc_coincide\n\
         clock clk_a\n\
         clock clk_b -factor 2 -phase 1\n\
         reset -expression {{rst}}\n\
         set_prove_time_limit 20s\n\
         assert -name a_cmd_mc_strict {{@(posedge clk_a) disable iff (rst) req |=> @(posedge clk_b) pend_strict}}\n\
         set_engines informal-ic3\n\
         prove -property mc_coincide.a_mc_overlap_ok\n\
         prove -property mc_coincide.a_mc_nonoverlap_ok\n\
         prove -property mc_coincide.a_mc_nonoverlap_d1_ok\n\
         prove -property mc_coincide.a_mc_concat_ok\n\
         prove -property mc_coincide.a_mc_seq_ant_ok\n\
         prove -property mc_coincide.a_mc_local_ok\n\
         prove -property a_cmd_mc_strict\n\
         set_engines informal-bmc\n\
         prove -property mc_coincide.c_mc_concat_hit\n\
         prove -property mc_coincide.a_mc_overlap_strict_cex\n\
         prove -property mc_coincide.a_mc_bad_cex\n\
         prove -property mc_coincide.a_mc_concat_cex",
        sv_coincide.display()
    ))
    .unwrap();

    for p in [
        "mc_coincide.a_mc_overlap_ok",
        "mc_coincide.a_mc_nonoverlap_ok",
        "mc_coincide.a_mc_nonoverlap_d1_ok",
        "mc_coincide.a_mc_concat_ok",
        "mc_coincide.a_mc_seq_ant_ok",
        "mc_coincide.a_mc_local_ok",
        "a_cmd_mc_strict",
    ] {
        let st = status_of(&sh, p);
        assert!(matches!(st, Status::Proven { .. }), "{p}: {st:?}");
    }

    assert!(matches!(
        status_of(&sh, "mc_coincide.c_mc_concat_hit"),
        Status::Covered { .. }
    ));

    for p in [
        "mc_coincide.a_mc_overlap_strict_cex",
        "mc_coincide.a_mc_bad_cex",
        "mc_coincide.a_mc_concat_cex",
    ] {
        let st = status_of(&sh, p);
        assert!(matches!(st, Status::Cex { .. }), "{p}: {st:?}");
    }

    assert!(
        verify_certifaiger_dir(&cert_dir) >= 2,
        "expected Certifaiger witnesses for proved multi-clock SVA properties"
    );

    // --- Part 1b: Non-coinciding edges (clk_a factor 1 phase 0, clk_b factor 2 phase 0) ---
    // Edges NEVER coincide (clk_a at 0,2,4...; clk_b at 1,5,9...), so `|-> pend_strict`
    // now PROVES (identical to `|=> pend_strict`) while `a_mc_bad_cex` still fails!
    let Some(sh_nc) = make_shell(&dir, "work_noncoincide", None) else {
        return;
    };
    sh_nc
        .eval(&format!(
            "analyze -sv {{{}}}\n\
             elaborate -top mc_coincide\n\
             clock clk_a\n\
             clock clk_b -factor 2 -phase 0\n\
             reset -expression {{rst}}\n\
             set_prove_time_limit 20s\n\
             set_engines informal-ic3\n\
             prove -property mc_coincide.a_mc_overlap_strict_cex\n\
             prove -property mc_coincide.a_mc_nonoverlap_ok\n\
             set_engines informal-bmc\n\
             prove -property mc_coincide.a_mc_bad_cex",
            sv_coincide.display()
        ))
        .unwrap();
    assert!(matches!(
        status_of(&sh_nc, "mc_coincide.a_mc_overlap_strict_cex"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh_nc, "mc_coincide.a_mc_nonoverlap_ok"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh_nc, "mc_coincide.a_mc_bad_cex"),
        Status::Cex { .. }
    ));

    // --- Part 2: Non-coinciding edges (clk_a phase 0, clk_b factor 2 phase 0) + posedge->negedge ---
    let sv_noncoincide = dir.0.join("mc_edges.sv");
    std::fs::write(
        &sv_noncoincide,
        r#"
module mc_edges (
  input  logic clk,
  input  logic rst,
  input  logic req,
  output logic pos_q,
  output logic neg_q
);
  always_ff @(posedge clk) begin
    if (rst) pos_q <= 1'b0;
    else     pos_q <= req;
  end

  always_ff @(negedge clk) begin
    if (rst) neg_q <= 1'b0;
    else     neg_q <= pos_q;
  end

  // On posedge `req`, `pos_q` becomes 1 at the very next negedge (`|->` and `|=>`
  // agree on non-coinciding edges, both targeting the strictly next negedge!).
  a_pos_to_neg_overlap: assert property (@(posedge clk) disable iff (rst)
    req |-> @(negedge clk) pos_q);

  a_pos_to_neg_strict: assert property (@(posedge clk) disable iff (rst)
    req |=> @(negedge clk) pos_q);

  // `neg_q` only sees `pos_q` one negedge later (`##1`).
  a_pos_to_neg_d1: assert property (@(posedge clk) disable iff (rst)
    req |=> @(negedge clk) ##1 neg_q);

  // Bug: expecting `neg_q` already high on the first negedge after `req`.
  a_pos_to_neg_early_cex: assert property (@(posedge clk) disable iff (rst)
    req |=> @(negedge clk) neg_q);
endmodule
"#,
    )
    .unwrap();

    let Some(sh_edges) = make_shell(&dir, "work_edges", None) else {
        return;
    };
    sh_edges
        .eval(&format!(
            "analyze -sv {{{}}}\n\
             elaborate -top mc_edges\n\
             clock clk\n\
             reset -expression {{rst}}\n\
             set_prove_time_limit 20s\n\
             prove -all",
            sv_noncoincide.display()
        ))
        .unwrap();

    for p in [
        "mc_edges.a_pos_to_neg_overlap",
        "mc_edges.a_pos_to_neg_strict",
        "mc_edges.a_pos_to_neg_d1",
    ] {
        let st = status_of(&sh_edges, p);
        assert!(matches!(st, Status::Proven { .. }), "{p}: {st:?}");
    }
    assert!(matches!(
        status_of(&sh_edges, "mc_edges.a_pos_to_neg_early_cex"),
        Status::Cex { .. }
    ));
}
