//! Wave 3B IEEE 1800-2023 SystemVerilog Conformance Suite (Part A Clauses 1–8):
//! - `SV-6.7.1-TWO-STATE-NET-NEG`: fail-closed rejection of 2-state net types
//! - `SV-6.24.1-PACKED-RANGE-CAST`: static width / signedness / packed-typedef casts
//! - `SV-7.2.2-UNPACKED-STRUCT-DEFAULT` & `-NEG`: unpacked struct defaults + packed/union rejections
//! - `SV-10.9-TYPED-ASSIGN-PATTERN`: typed, named, default, and replicated assignment patterns
//! - `SV-12.7.3-FOREACH-MULTIDIM` & `-NEG`: multidimensional `foreach` unrolling + negative checks
//! - `SV-14.12-DEFAULT-CLOCKING-NEG`: duplicate `default clocking` rejection
//! - `SV-17-CHECKER-CONSTRUCT`: `checker`/`endchecker` with `rand` free vars, instance & `bind`
//! - `SV-20-UTILITY-SYSTASKS`: `$clog2`, `$bits`, `$onehot`, `$onehot0`, `$countones`,
//!   `$countbits`, `$signed`, `$unsigned`, `$isunknown` (default D13 & opt-in), `$error`/`$fatal`, `$display`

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
    let p = std::env::temp_dir().join(format!("informal_sv_conf_{tag}_{}_{n}", std::process::id()));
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

fn eval_expect_elab_err(tag: &str, sv: &str, top: &str) -> String {
    let dir = new_temp(tag);
    let path = dir.0.join(format!("{top}.sv"));
    std::fs::write(&path, sv).unwrap();
    let sh = Shell::new(Session::new(Vec::new(), dir.0.join("work")), Flavor::Jg);
    sh.eval(&format!("analyze -sv {{{}}}", path.display()))
        .expect("analyze should record file");
    match sh.eval(&format!("elaborate -top {top}")) {
        Ok(out) => panic!("{tag}: expected elaboration error, but succeeded with: {out}"),
        Err(e) => e.to_string(),
    }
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

/// SV-6.7.1-TWO-STATE-NET-NEG: fail-closed rejection of 2-state data types on nets.
#[test]
fn sv_6_7_1_two_state_net_neg() {
    let e_int = eval_expect_elab_err(
        "two_state_net_int",
        "module top(input logic clk); wire int x; endmodule\n",
        "top",
    );
    assert!(
        e_int.to_lowercase().contains("two-state")
            || e_int.to_lowercase().contains("2-state")
            || e_int.to_lowercase().contains("4-state")
            || e_int.to_lowercase().contains("net"),
        "unexpected error for `wire int`: {e_int}"
    );

    let e_bit = eval_expect_elab_err(
        "two_state_net_bit",
        "module top(input logic clk); wire bit [3:0] y; endmodule\n",
        "top",
    );
    assert!(
        e_bit.to_lowercase().contains("two-state")
            || e_bit.to_lowercase().contains("2-state")
            || e_bit.to_lowercase().contains("4-state")
            || e_bit.to_lowercase().contains("net"),
        "unexpected error for `wire bit`: {e_bit}"
    );

    let e_struct = eval_expect_elab_err(
        "two_state_net_packed_struct",
        "module top(input logic clk);\n\
         typedef struct packed { int a; bit b; } ps2_t;\n\
         wire ps2_t z;\n\
         endmodule\n",
        "top",
    );
    assert!(
        e_struct.to_lowercase().contains("two-state")
            || e_struct.to_lowercase().contains("2-state")
            || e_struct.to_lowercase().contains("4-state")
            || e_struct.to_lowercase().contains("net"),
        "unexpected error for `wire ps2_t`: {e_struct}"
    );
}

/// SV-6.24.1-PACKED-RANGE-CAST: static width, signedness, and packed typedef casts.
#[test]
fn sv_6_24_1_packed_range_cast() {
    let dir = new_temp("packed_cast");
    let Some(sh) = make_shell(&dir, "work") else {
        return;
    };
    let sv = dir.0.join("packed_range_cast.sv");
    std::fs::write(
        &sv,
        r#"
module packed_range_cast (
  input  logic        clk,
  input  logic        rst,
  input  logic [7:0]  x,
  input  logic [3:0]  y,
  output logic [3:0]  lo_cast,
  output logic        signed_neg,
  output logic [7:0]  struct_pack
);
  typedef struct packed {
    logic [3:0] hi;
    logic [3:0] lo;
  } nibble_pair_t;

  nibble_pair_t pair_v;

  always_ff @(posedge clk) begin
    if (rst) begin
      lo_cast     <= 4'd0;
      signed_neg  <= 1'b0;
      struct_pack <= 8'd0;
    end else begin
      lo_cast     <= 4'(x);
      signed_neg  <= (signed'(y) < 0);
      pair_v      = nibble_pair_t'({x[3:0], y});
      struct_pack <= {pair_v.lo, pair_v.hi};
    end
  end

  a_width_cast:  assert property (@(posedge clk) disable iff (rst)
                    1'b1 |=> lo_cast == $past(x[3:0]));
  a_signed_cast: assert property (@(posedge clk) disable iff (rst)
                    1'b1 |=> signed_neg == $past(y[3]));
  a_struct_cast: assert property (@(posedge clk) disable iff (rst)
                    1'b1 |=> struct_pack == {$past(y), $past(x[3:0])});
  a_signed_cex:  assert property (@(posedge clk) disable iff (rst)
                    1'b1 |=> signed_neg == 1'b0);
endmodule
"#,
    )
    .unwrap();

    sh.eval(&format!(
        "analyze -sv {{{}}}; elaborate -top packed_range_cast; clock clk; reset -expression {{rst}}; set_prove_time_limit 20s; prove -all",
        sv.display()
    ))
    .unwrap();

    assert!(matches!(
        status_of(&sh, "packed_range_cast.a_width_cast"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh, "packed_range_cast.a_signed_cast"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh, "packed_range_cast.a_struct_cast"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh, "packed_range_cast.a_signed_cex"),
        Status::Cex { .. }
    ));
}

/// SV-7.2.2-UNPACKED-STRUCT-DEFAULT: positive unpacked struct member defaults.
#[test]
fn sv_7_2_2_unpacked_struct_default_pos() {
    let dir = new_temp("unpacked_struct_def");
    let Some(sh) = make_shell(&dir, "work") else {
        return;
    };
    let sv = dir.0.join("unpacked_struct_default.sv");
    std::fs::write(
        &sv,
        r#"
module unpacked_struct_default (
  input  logic       clk,
  input  logic       we,
  input  logic [7:0] din,
  output logic [7:0] a_out,
  output logic [3:0] b_out
);
  typedef struct {
    logic [7:0] a = 8'hA5;
    logic [3:0] b = 4'h3;
  } cfg_t;

  cfg_t cfg;
  logic written = 1'b0;

  always_ff @(posedge clk) begin
    if (we) begin
      cfg.a   <= din;
      written <= 1'b1;
    end
  end

  assign a_out = cfg.a;
  assign b_out = cfg.b;

  a_default_a: assert property (@(posedge clk) !written |-> a_out == 8'hA5);
  a_default_b: assert property (@(posedge clk) b_out == 4'h3);
  a_wrong_b:   assert property (@(posedge clk) b_out == 4'h0);
endmodule
"#,
    )
    .unwrap();

    sh.eval(&format!(
        "analyze -sv {{{}}}; elaborate -top unpacked_struct_default; clock clk; set_prove_time_limit 20s; prove -all",
        sv.display()
    ))
    .unwrap();

    assert!(matches!(
        status_of(&sh, "unpacked_struct_default.a_default_a"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh, "unpacked_struct_default.a_default_b"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh, "unpacked_struct_default.a_wrong_b"),
        Status::Cex { .. }
    ));
}

/// SV-7.2.2-UNPACKED-STRUCT-DEFAULT-NEG: reject packed struct member defaults and invalid union defaults.
#[test]
fn sv_7_2_2_unpacked_struct_default_neg() {
    let e_packed = eval_expect_elab_err(
        "packed_struct_default_neg",
        r#"
module top(input logic clk);
  typedef struct packed {
    int a = 1;
    logic [7:0] b;
  } bad_ps_t;
  bad_ps_t v;
endmodule
"#,
        "top",
    );
    assert!(
        e_packed.to_lowercase().contains("default")
            || e_packed.to_lowercase().contains("packed")
            || e_packed.to_lowercase().contains("member"),
        "unexpected error for packed struct default: {e_packed}"
    );

    let e_union_packed = eval_expect_elab_err(
        "packed_union_default_neg",
        r#"
module top(input logic clk);
  typedef union packed {
    int a = 1;
    logic [31:0] b;
  } bad_pu_t;
  bad_pu_t v;
endmodule
"#,
        "top",
    );
    assert!(
        e_union_packed.to_lowercase().contains("default")
            || e_union_packed.to_lowercase().contains("union")
            || e_union_packed.to_lowercase().contains("packed"),
        "unexpected error for packed union default: {e_union_packed}"
    );

    let e_union_unpacked = eval_expect_elab_err(
        "unpacked_union_default_neg",
        r#"
module top(input logic clk);
  typedef union {
    int a = 1;
    logic [31:0] b;
  } bad_uu_t;
  bad_uu_t v;
endmodule
"#,
        "top",
    );
    assert!(
        e_union_unpacked.to_lowercase().contains("default")
            || e_union_unpacked.to_lowercase().contains("union"),
        "unexpected error for unpacked union default: {e_union_unpacked}"
    );
}

/// SV-10.9-TYPED-ASSIGN-PATTERN: named, default, positional, and replicated assignment patterns.
#[test]
fn sv_10_9_typed_assign_pattern() {
    let dir = new_temp("typed_assign_pat");
    let Some(sh) = make_shell(&dir, "work") else {
        return;
    };
    let sv = dir.0.join("typed_assign_pattern.sv");
    std::fs::write(
        &sv,
        r#"
module typed_assign_pattern (
  input  logic       clk,
  input  logic       rst,
  input  logic       sel,
  output logic [7:0] out_a,
  output logic [7:0] out_b,
  output logic [7:0] rep_out
);
  typedef struct packed {
    logic [7:0] a;
    logic [7:0] b;
  } pair_t;

  pair_t p;
  logic [1:0] rep_arr [0:3];

  always_ff @(posedge clk) begin
    if (rst) begin
      p <= pair_t'{default: '0};
    end else if (sel) begin
      p <= pair_t'{a: 8'hAA, b: 8'h55};
    end else begin
      p <= pair_t'{8'h12, 8'h34};
    end
  end

  always_comb begin
    rep_arr = '{4{2'b10}};
    rep_out = {rep_arr[3], rep_arr[2], rep_arr[1], rep_arr[0]};
  end

  assign out_a = p.a;
  assign out_b = p.b;

  a_sel_hi:  assert property (@(posedge clk) disable iff (rst)
               sel |=> (out_a == 8'hAA && out_b == 8'h55));
  a_sel_lo:  assert property (@(posedge clk) disable iff (rst)
               !sel |=> (out_a == 8'h12 && out_b == 8'h34));
  a_rep:     assert property (@(posedge clk) disable iff (rst)
               rep_out == 8'hAA);
  a_rep_cex: assert property (@(posedge clk) disable iff (rst)
               rep_out == 8'h55);
endmodule
"#,
    )
    .unwrap();

    sh.eval(&format!(
        "analyze -sv {{{}}}; elaborate -top typed_assign_pattern; clock clk; reset -expression {{rst}}; set_prove_time_limit 20s; prove -all",
        sv.display()
    ))
    .unwrap();

    assert!(matches!(
        status_of(&sh, "typed_assign_pattern.a_sel_hi"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh, "typed_assign_pattern.a_sel_lo"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh, "typed_assign_pattern.a_rep"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh, "typed_assign_pattern.a_rep_cex"),
        Status::Cex { .. }
    ));
}

/// SV-12.7.3-FOREACH-MULTIDIM: multidimensional foreach unrolling and formal proof.
#[test]
fn sv_12_7_3_foreach_multidim_pos() {
    let dir = new_temp("foreach_md");
    let Some(sh) = make_shell(&dir, "work") else {
        return;
    };
    let sv = dir.0.join("foreach_multidim.sv");
    std::fs::write(
        &sv,
        r#"
module foreach_multidim (
  input  logic       clk,
  input  logic       rst,
  input  logic [3:0] base,
  output logic [7:0] total
);
  logic [3:0] grid [0:1][0:2];

  always_ff @(posedge clk) begin
    if (rst) begin
      foreach (grid[i, j]) begin
        grid[i][j] <= 4'd0;
      end
    end else begin
      foreach (grid[i, j]) begin
        grid[i][j] <= base + 4'(i) + 4'(j);
      end
    end
  end

  always_comb begin
    total = 8'd0;
    foreach (grid[i, j]) begin
      total = total + {4'd0, grid[i][j]};
    end
  end

  // When base == 1, grid values are:
  // row 0: 1, 2, 3 (sum=6); row 1: 2, 3, 4 (sum=9); total = 15.
  a_sum_one:  assert property (@(posedge clk) disable iff (rst)
                (base == 4'd1) |=> (total == 8'd15));
  a_sum_zero: assert property (@(posedge clk) disable iff (rst)
                (base == 4'd0) |=> (total == 8'd9));
  a_sum_cex:  assert property (@(posedge clk) disable iff (rst)
                (base == 4'd1) |=> (total == 8'd14));
endmodule
"#,
    )
    .unwrap();

    sh.eval(&format!(
        "analyze -sv {{{}}}; elaborate -top foreach_multidim; clock clk; reset -expression {{rst}}; set_prove_time_limit 20s; prove -all",
        sv.display()
    ))
    .unwrap();

    assert!(matches!(
        status_of(&sh, "foreach_multidim.a_sum_one"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh, "foreach_multidim.a_sum_zero"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh, "foreach_multidim.a_sum_cex"),
        Status::Cex { .. }
    ));
}

fn eval_expect_elab_or_prove_err(tag: &str, sv: &str, top: &str) -> String {
    let dir = new_temp(tag);
    let path = dir.0.join(format!("{top}.sv"));
    std::fs::write(&path, sv).unwrap();
    let sh = Shell::new(Session::new(Vec::new(), dir.0.join("work")), Flavor::Jg);
    sh.eval(&format!("analyze -sv {{{}}}", path.display()))
        .expect("analyze should record file");
    if let Err(e) = sh.eval(&format!("elaborate -top {top}")) {
        return e.to_string();
    }
    let _ = sh.eval("clock clk");
    match sh.eval("prove -all") {
        Ok(out) => panic!("{tag}: expected elaborate or prove error, but succeeded with: {out}"),
        Err(e) => e.to_string(),
    }
}

/// SV-12.7.3-FOREACH-MULTIDIM-NEG: excess vars, duplicate vars, non-array target, write to index.
#[test]
fn sv_12_7_3_foreach_multidim_neg() {
    let e_excess = eval_expect_elab_or_prove_err(
        "foreach_excess_vars",
        r#"
module top(input logic clk);
  logic [7:0] arr [0:3];
  int s;
  always_comb begin
    s = 0;
    foreach (arr[i, j, k]) s += i + j + k;
  end
endmodule
"#,
        "top",
    );
    assert!(
        e_excess.to_lowercase().contains("foreach")
            || e_excess.to_lowercase().contains("dimension")
            || e_excess.to_lowercase().contains("loop variable"),
        "unexpected error for excess foreach vars: {e_excess}"
    );

    let e_dup = eval_expect_elab_or_prove_err(
        "foreach_dup_vars",
        r#"
module top(input logic clk);
  logic [7:0] grid [0:1][0:2];
  int s;
  always_comb begin
    s = 0;
    foreach (grid[i, i]) s += i;
  end
endmodule
"#,
        "top",
    );
    assert!(
        e_dup.to_lowercase().contains("duplicate") || e_dup.to_lowercase().contains("foreach"),
        "unexpected error for duplicate foreach vars: {e_dup}"
    );

    let e_non_arr = eval_expect_elab_or_prove_err(
        "foreach_non_array",
        r#"
module top(input logic clk);
  logic x;
  int s;
  always_comb begin
    s = 0;
    foreach (x[i]) s += i;
  end
endmodule
"#,
        "top",
    );
    assert!(
        e_non_arr.to_lowercase().contains("foreach")
            || e_non_arr.to_lowercase().contains("array")
            || e_non_arr.to_lowercase().contains("dimension"),
        "unexpected error for non-array foreach target: {e_non_arr}"
    );

    let e_write = eval_expect_elab_or_prove_err(
        "foreach_write_index",
        r#"
module top(input logic clk);
  logic [7:0] arr [0:3];
  always_comb begin
    foreach (arr[i]) begin
      i = 0;
    end
  end
endmodule
"#,
        "top",
    );
    assert!(
        e_write.to_lowercase().contains("foreach")
            || e_write.to_lowercase().contains("read-only")
            || e_write.to_lowercase().contains("assign")
            || e_write.to_lowercase().contains("loop"),
        "unexpected error for write to foreach index: {e_write}"
    );
}

/// SV-14.12-DEFAULT-CLOCKING-NEG: reject duplicate `default clocking` in same scope.
#[test]
fn sv_14_12_default_clocking_neg() {
    let e_dup = eval_expect_elab_err(
        "dup_default_clocking",
        r#"
module top(input logic clk1, input logic clk2);
  default clocking cb1 @(posedge clk1); endclocking
  default clocking cb2 @(posedge clk2); endclocking
endmodule
"#,
        "top",
    );
    assert!(
        e_dup.to_lowercase().contains("default clocking")
            || e_dup.to_lowercase().contains("duplicate"),
        "unexpected error for duplicate default clocking: {e_dup}"
    );
}

/// SV-17-CHECKER-CONSTRUCT: checker/endchecker with rand free variables, direct inst & bind.
#[test]
fn sv_17_checker_construct() {
    let dir = new_temp("checker_construct");
    let Some(sh) = make_shell(&dir, "work") else {
        return;
    };
    let sv = dir.0.join("checker_construct.sv");
    std::fs::write(
        &sv,
        r#"
checker range_chk (input logic clk, input logic rst, input logic [3:0] q);
  rand const logic [3:0] target;
  m_target_bound: assume property (@(posedge clk) target <= 4'd9);
  a_le9:          assert property (@(posedge clk) disable iff (rst) q <= 4'd9);
  a_not_target:   assert property (@(posedge clk) disable iff (rst) q != target);
  c_hit_target:   cover  property (@(posedge clk) disable iff (rst) q == target);
endchecker

module checker_dut (
  input  logic       clk,
  input  logic       rst,
  output logic [3:0] q
);
  always_ff @(posedge clk) begin
    if (rst) q <= 4'd0;
    else     q <= (q == 4'd9) ? 4'd0 : q + 4'd1;
  end
  range_chk u_direct (.clk(clk), .rst(rst), .q(q));
endmodule

checker bound_chk (input logic clk, input logic rst, input logic [3:0] q);
  a_bound_ok:  assert property (@(posedge clk) disable iff (rst) q < 4'd10);
  a_bound_cex: assert property (@(posedge clk) disable iff (rst) q < 4'd5);
endchecker

bind checker_dut bound_chk u_bound (.clk(clk), .rst(rst), .q(q));
"#,
    )
    .unwrap();

    sh.eval(&format!(
        "analyze -sv {{{}}}; elaborate -top checker_dut; clock clk; reset -expression {{rst}}; set_prove_time_limit 20s; prove -all",
        sv.display()
    ))
    .unwrap();

    assert!(matches!(
        status_of(&sh, "checker_dut.u_direct.a_le9"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh, "checker_dut.u_direct.a_not_target"),
        Status::Cex { .. }
    ));
    assert!(matches!(
        status_of(&sh, "checker_dut.u_direct.c_hit_target"),
        Status::Covered { .. }
    ));
    assert!(matches!(
        status_of(&sh, "checker_dut.u_bound.a_bound_ok"),
        Status::Proven { .. }
    ));
    assert!(matches!(
        status_of(&sh, "checker_dut.u_bound.a_bound_cex"),
        Status::Cex { .. }
    ));
}

/// SV-20-UTILITY-SYSTASKS: synthesizable §20 functions ($countbits, $isunknown D13 & opt-in, $error/$fatal, $display).
#[test]
fn sv_20_utility_systasks() {
    let dir = new_temp("utility_systasks");
    let Some(sh) = make_shell(&dir, "work_main") else {
        return;
    };
    let sv = dir.0.join("utility_systasks.sv");
    std::fs::write(
        &sv,
        r#"
module utility_systasks #(parameter int W = 8) (
  input  logic clk, rst, c1, c2,
  input  logic [W-1:0] din,
  output logic [3:0] ones, dyn_clog2, cb_zero, cb_dup1, cb_both, cb_dyn,
  output logic oh, oh0, signed_lt, unsigned_gt, c1_q, c2_q
);
  localparam int LOG_W = $clog2(W), BIT_W = $bits(din);
  localparam int CB_K0 = $countbits(8'b1010_0011, 1'b0);
  localparam int CB_KD = $countbits(8'b1010_0011, 1'b1, 1'b1);
  localparam int CB_K01 = $countbits(8'b1010_0011, 1'b0, 1'b1);
  always_ff @(posedge clk) begin
    if (rst) begin
      {ones, dyn_clog2, cb_zero, cb_dup1, cb_both, cb_dyn} <= '0;
      {oh, signed_lt, unsigned_gt, c1_q, c2_q} <= '0;
      oh0 <= 1'b1;
    end else begin
      ones        <= 4'($countones(din));
      dyn_clog2   <= 4'($clog2(din));
      oh          <= $onehot(din);
      oh0         <= $onehot0(din);
      signed_lt   <= ($signed(din) < 0);
      unsigned_gt <= ($unsigned($signed(din)) >= 8'd128);
      cb_zero     <= 4'($countbits(din, 1'b0));
      cb_dup1     <= 4'($countbits(din, 1'b1, 1'b1));
      cb_both     <= 4'($countbits(din, 1'b0, 1'b1));
      cb_dyn      <= 4'($countbits(din, c1, c2));
      c1_q <= c1; c2_q <= c2;
      $display("din=%0h ones=%0d", din, ones);
    end
  end
  a_clog2_bits: assert property (@(posedge clk) disable iff (rst) (LOG_W == 3) && (BIT_W == 8));
  a_dyn_clog2:  assert property (@(posedge clk) disable iff (rst) (din == 8'd16) |=> (dyn_clog2 == 4'd4));
  a_oh_implies: assert property (@(posedge clk) disable iff (rst) 1'b1 |=> (oh -> (oh0 && ones == 4'd1)));
  a_oh0_def:    assert property (@(posedge clk) disable iff (rst) 1'b1 |=> (oh0 == (ones <= 4'd1)));
  a_sign_equiv: assert property (@(posedge clk) disable iff (rst) 1'b1 |=> (signed_lt == unsigned_gt));
  a_oh_cex:     assert property (@(posedge clk) disable iff (rst) 1'b1 |=> oh0);
  a_cb_const:   assert property (@(posedge clk) disable iff (rst) (CB_K0 == 4) && (CB_KD == 4) && (CB_K01 == 8));
  a_cb_static:  assert property (@(posedge clk) disable iff (rst) 1'b1 |=> (cb_zero + cb_dup1 == 4'd8) && (cb_dup1 == ones) && (cb_both == 4'd8));
  a_cb_dyn:     assert property (@(posedge clk) disable iff (rst) 1'b1 |=> ((c1_q != c2_q) ? (cb_dyn == 4'd8) : (cb_dyn == (c1_q ? ones : cb_zero))));
  a_cb_cex:     assert property (@(posedge clk) disable iff (rst) 1'b1 |=> (cb_zero != 4'd3));
endmodule
"#,
    )
    .unwrap();

    sh.eval(&format!(
        "analyze -sv {{{}}}; elaborate -top utility_systasks; clock clk; reset -expression {{rst}}; set_prove_time_limit 20s; prove -all",
        sv.display()
    ))
    .unwrap();

    for p in [
        "utility_systasks.a_clog2_bits",
        "utility_systasks.a_dyn_clog2",
        "utility_systasks.a_oh_implies",
        "utility_systasks.a_oh0_def",
        "utility_systasks.a_sign_equiv",
        "utility_systasks.a_cb_const",
        "utility_systasks.a_cb_static",
        "utility_systasks.a_cb_dyn",
    ] {
        assert!(matches!(status_of(&sh, p), Status::Proven { .. }), "{p}");
    }
    for p in ["utility_systasks.a_oh_cex", "utility_systasks.a_cb_cex"] {
        assert!(matches!(status_of(&sh, p), Status::Cex { .. }), "{p}");
    }

    // $countbits with x/z control bits: fail-closed (D13) in default 2-state mode.
    for (tag, ctrl) in [("countbits_x_d13", "1'bx"), ("countbits_z_d13", "1'bz")] {
        let e = eval_expect_elab_or_prove_err(
            tag,
            &format!("module top(input logic clk, input logic [3:0] d, output logic [2:0] z); always_ff @(posedge clk) z <= 3'($countbits(d, {ctrl})); endmodule\n"),
            "top",
        );
        assert!(
            e.contains("$countbits") && e.contains("isunknown_is_false"),
            "{tag}: {e}"
        );
    }

    // $isunknown and $countbits(x/z): fail-closed by default (D13), proven with `isunknown_is_false on`.
    let sv_unk = dir.0.join("isunknown_check.sv");
    std::fs::write(
        &sv_unk,
        r#"
module isunknown_check (input logic clk, input logic [3:0] d);
  a_known: assert property (@(posedge clk) !$isunknown(d));
endmodule
"#,
    )
    .unwrap();
    if let Some(sh_d13) = make_shell(&dir, "work_unk_d13") {
        let err = sh_d13
            .eval(&format!(
                "analyze -sv {{{}}}; elaborate -top isunknown_check; clock clk; prove -all",
                sv_unk.display()
            ))
            .expect_err("expected D13 fail-closed rejection for $isunknown")
            .to_string();
        assert!(
            err.contains("$isunknown") && err.contains("isunknown_is_false"),
            "{err}"
        );
    }
    let sv_opt = dir.0.join("unk_opt_check.sv");
    std::fs::write(
        &sv_opt,
        r#"
module unk_opt_check (input logic clk, input logic [3:0] d);
  a_known: assert property (@(posedge clk) !$isunknown(d));
  a_cb_xz: assert property (@(posedge clk) ($countbits(d, 1'bx) == 0) && ($countbits(d, 1'bz) == 0) && ($countbits(d, 1'b1, 1'bx) == $countones(d)));
endmodule
"#,
    )
    .unwrap();
    if let Some(sh_opt) = make_shell(&dir, "work_unk_opt") {
        sh_opt
            .eval(&format!("analyze -sv {{{}}}; elaborate -top unk_opt_check; set_lowering isunknown_is_false on; clock clk; prove -all", sv_opt.display()))
            .unwrap();
        for p in ["unk_opt_check.a_known", "unk_opt_check.a_cb_xz"] {
            assert!(
                matches!(status_of(&sh_opt, p), Status::Proven { .. }),
                "{p}"
            );
        }
    }

    // Elaboration-time $error / $fatal checks fail elaboration cleanly.
    let e_elab_err = eval_expect_elab_err("elab_sys_error", "module top #(parameter int BAD = 1) (input logic clk); if (BAD) $error(\"invalid parameter BAD\"); endmodule\n", "top");
    assert!(
        e_elab_err.contains("invalid parameter BAD") || e_elab_err.contains("$error"),
        "{e_elab_err}"
    );
    let e_elab_fatal = eval_expect_elab_err("elab_sys_fatal", "module top #(parameter int BAD = 1) (input logic clk); if (BAD) $fatal(1, \"fatal parameter BAD\"); endmodule\n", "top");
    assert!(
        e_elab_fatal.contains("fatal parameter BAD") || e_elab_fatal.contains("$fatal"),
        "{e_elab_fatal}"
    );
}
