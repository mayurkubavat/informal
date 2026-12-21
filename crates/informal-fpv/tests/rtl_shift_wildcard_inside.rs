//! IEEE 1800-2023 formal conformance suite covering:
//! 1. Shift operator width, signedness, self-determined RHS, and overshift semantics (§11.4.10).
//! 2. Wildcard equality (`==?`, `!=?`) asymmetry/complement and set membership (`inside`)
//!    with ranges, wildcard literals, and dynamic element lists (§11.4.6, §11.4.13).

mod common;

use common::{make_shell, prop_status as status_of, verify_certifaiger_dir, TempDir};
use informal_fpv::Status;

fn new_temp(tag: &str) -> TempDir {
    common::new_temp("informal_rtl_shift", tag)
}

/// Proves shift width/signedness/overshift semantics via IC3/PDR + Certifaiger
/// and detects shift-sign/width bugs with BMC CEX:
/// - RHS shift amount is strictly self-determined unsigned (does not widen LHS
///   or make LHS signed, and a signed negative RHS is interpreted as a large unsigned shift).
/// - Logical shifts (`<<`, `>>`) zero-fill regardless of LHS signedness.
/// - Arithmetic right shift (`>>>`) sign-extends iff LHS is signed in context,
///   and zero-fills when LHS is unsigned OR placed in an unsigned context.
/// - Context-determined width expansion widens LHS before shifting, whereas
///   self-determined shifts inside concatenations keep their operand width.
/// - Overshift (`shift >= width`, including non-power-of-2 width 5) produces 0
///   for logical / unsigned `>>>` and `{W{lhs[W-1]}}` for signed `>>>`.
#[test]
fn shift_width_signedness_and_overshift_semantics() {
    let dir = new_temp("shift_sem");
    let cert_dir = dir.0.join("certs");
    let Some(sh) = make_shell(&dir, "work", Some(cert_dir.clone())) else {
        return;
    };
    let sv_path = dir.0.join("shift_unit.sv");
    std::fs::write(
        &sv_path,
        r#"
module shift_unit (
  input  logic               clk,
  input  logic               rst,
  input  logic        [7:0]  u8,
  input  logic signed [7:0]  s8,
  input  logic signed [4:0]  s5,
  input  logic        [4:0]  u5,
  input  logic        [3:0]  sh4,
  input  logic        [15:0] wide_sh,
  input  logic signed [3:0]  neg_sh
);
  // 1. Self-determined RHS: 16-bit `wide_sh` does NOT widen 8-bit `u8` in `u8 << wide_sh`
  //    when assigned to an 8-bit result or inside concatenation.
  logic [15:0] cat_self_shl;
  logic [15:0] ctx_wide_shl;
  assign cat_self_shl = {8'd0, (u8 << 16'd4)};
  assign ctx_wide_shl = u8 << 16'd4;

  // 2. Logical right shift `>>` zero-fills even on signed operands.
  logic signed [7:0] lshr_on_signed;
  assign lshr_on_signed = s8 >> 2;

  // 3. Arithmetic right shift `>>>`:
  //    - signed LHS in signed context sign-extends
  //    - unsigned LHS zero-fills
  //    - signed LHS in unsigned context (`+ 8'd0`) zero-fills!
  logic signed [7:0] ashr_signed_ctx;
  logic        [7:0] ashr_unsigned_lhs;
  logic        [7:0] ashr_signed_in_unsigned_ctx;
  assign ashr_signed_ctx             = s8 >>> 2;
  assign ashr_unsigned_lhs           = u8 >>> 2;
  assign ashr_signed_in_unsigned_ctx = (s8 >>> 2) + 8'd0;

  // 4. Signed LHS `>>>` assigned directly to wider unsigned LHS:
  //    IEEE 1800-2023 §11.8.1: assignment LHS widens RHS to 12 bits, preserving
  //    RHS signedness (so `s8` sign-extends to 12 bits and `>>>` sign-fills!).
  logic [11:0] ashr_to_wide_u;
  assign ashr_to_wide_u = s8 >>> 2;

  // 5. Variable-amount overshift (`sh4 >= 5` on 5-bit non-power-of-two width,
  //    and `sh4 >= 8` on 8-bit width, plus negative signed shift amount treated
  //    as unsigned `>= 8`).
  logic signed [4:0] s5_ashr;
  logic        [4:0] u5_ashr;
  logic        [4:0] u5_shl;
  logic        [7:0] u8_lshr_var;
  logic signed [7:0] s8_ashr_neg_sh;
  logic        [7:0] u8_lshr_neg_sh;
  assign s5_ashr        = s5 >>> sh4;
  assign u5_ashr        = u5 >>> sh4;
  assign u5_shl         = u5 << sh4;
  assign u8_lshr_var    = u8 >> sh4;
  assign s8_ashr_neg_sh = s8 >>> neg_sh;
  assign u8_lshr_neg_sh = u8 >> neg_sh;

  // Register a shadow copy to keep a clean clocked state for IC3/PDR + Certifaiger.
  logic [7:0] q_ashr_s;
  logic [7:0] q_ashr_u_ctx;
  always_ff @(posedge clk) begin
    if (rst) begin
      q_ashr_s     <= 8'd0;
      q_ashr_u_ctx <= 8'd0;
    end else begin
      q_ashr_s     <= ashr_signed_ctx;
      q_ashr_u_ctx <= ashr_signed_in_unsigned_ctx;
    end
  end

  // --- Positive IEEE 1800-2023 §11.4.10 assertions (must be Proven) ---

  // Self-determined shift inside concat truncates to 8 bits; context-determined widens to 16 bits.
  a_self_vs_ctx_width: assert property (@(posedge clk) disable iff (rst)
    cat_self_shl == {8'd0, u8[3:0], 4'b0000} &&
    ctx_wide_shl == {4'b0000, u8, 4'b0000});

  // `>>` on signed ALWAYS zero-fills.
  a_lshr_signed_zero_fill: assert property (@(posedge clk) disable iff (rst)
    lshr_on_signed == {2'b00, s8[7:2]});

  // `>>>` sign-extends on signed context, zero-fills on unsigned LHS and unsigned context.
  a_ashr_signed_extends: assert property (@(posedge clk) disable iff (rst)
    ashr_signed_ctx == {{2{s8[7]}}, s8[7:2]});

  a_ashr_unsigned_zero_fills: assert property (@(posedge clk) disable iff (rst)
    ashr_unsigned_lhs == {2'b00, u8[7:2]});

  a_ashr_unsigned_ctx_zero_fills: assert property (@(posedge clk) disable iff (rst)
    ashr_signed_in_unsigned_ctx == {2'b00, s8[7:2]});

  a_ashr_wide_assign_sign_ext: assert property (@(posedge clk) disable iff (rst)
    ashr_to_wide_u == {{6{s8[7]}}, s8[7:2]});

  // Registered pipeline consistency (exercises sequential IC3/PDR + Certifaiger).
  a_reg_shift_sign_split: assert property (@(posedge clk) disable iff (rst)
    1'b1 |=> (q_ashr_s[7:6] == {2{$past(s8[7])}} && q_ashr_u_ctx[7:6] == 2'b00));

  // Overshift on non-power-of-2 width (5-bit) and 8-bit width.
  a_overshift_5b: assert property (@(posedge clk) disable iff (rst)
    (sh4 >= 4'd5) |-> (s5_ashr == {5{s5[4]}} && u5_ashr == 5'd0 && u5_shl == 5'd0));

  a_overshift_8b: assert property (@(posedge clk) disable iff (rst)
    (sh4 >= 4'd8) |-> (u8_lshr_var == 8'd0));

  // Negative signed shift amount (`neg_sh < 0`, i.e. `neg_sh[3] == 1`) is treated as
  // self-determined unsigned (`8..15`), causing overshift on 8-bit LHS!
  a_neg_rhs_is_unsigned_overshift: assert property (@(posedge clk) disable iff (rst)
    (neg_sh < 0) |-> (s8_ashr_neg_sh == {8{s8[7]}} && u8_lshr_neg_sh == 8'd0));

  // --- Negative mutant assertions (must be caught with BMC CEX) ---

  // Mutant 1: wrongly assumes `>>` on signed sign-extends.
  a_bug_lshr_sign_ext: assert property (@(posedge clk) disable iff (rst)
    lshr_on_signed == {{2{s8[7]}}, s8[7:2]});

  // Mutant 2: wrongly assumes `>>>` in unsigned context still sign-extends.
  a_bug_ashr_unctx_sign_ext: assert property (@(posedge clk) disable iff (rst)
    ashr_signed_in_unsigned_ctx == {{2{s8[7]}}, s8[7:2]});

  // Mutant 3: wrongly assumes wide RHS `16'd4` widens self-determined LHS inside concat.
  a_bug_rhs_widens_lhs: assert property (@(posedge clk) disable iff (rst)
    cat_self_shl == ctx_wide_shl);

  // Mutant 4: wrongly assumes signed `>>>` overshift yields zero instead of all-sign-bit.
  a_bug_signed_overshift_zero: assert property (@(posedge clk) disable iff (rst)
    (sh4 >= 4'd5) |-> (s5_ashr == 5'd0));
endmodule
"#,
    )
    .unwrap();

    sh.eval(&format!(
        "analyze -sv {{{}}}\n\
         elaborate -top shift_unit\n\
         clock clk\n\
         reset -expression {{rst}}\n\
         set_prove_time_limit 20s\n\
         set_engines informal-ic3\n\
         prove -property shift_unit.a_self_vs_ctx_width\n\
         prove -property shift_unit.a_lshr_signed_zero_fill\n\
         prove -property shift_unit.a_ashr_signed_extends\n\
         prove -property shift_unit.a_ashr_unsigned_zero_fills\n\
         prove -property shift_unit.a_ashr_unsigned_ctx_zero_fills\n\
         prove -property shift_unit.a_ashr_wide_assign_sign_ext\n\
         prove -property shift_unit.a_reg_shift_sign_split\n\
         prove -property shift_unit.a_overshift_5b\n\
         prove -property shift_unit.a_overshift_8b\n\
         prove -property shift_unit.a_neg_rhs_is_unsigned_overshift\n\
         set_engines informal-bmc\n\
         prove -property shift_unit.a_bug_lshr_sign_ext\n\
         prove -property shift_unit.a_bug_ashr_unctx_sign_ext\n\
         prove -property shift_unit.a_bug_rhs_widens_lhs\n\
         prove -property shift_unit.a_bug_signed_overshift_zero",
        sv_path.display()
    ))
    .unwrap();

    for p in [
        "shift_unit.a_self_vs_ctx_width",
        "shift_unit.a_lshr_signed_zero_fill",
        "shift_unit.a_ashr_signed_extends",
        "shift_unit.a_ashr_unsigned_zero_fills",
        "shift_unit.a_ashr_unsigned_ctx_zero_fills",
        "shift_unit.a_ashr_wide_assign_sign_ext",
        "shift_unit.a_reg_shift_sign_split",
        "shift_unit.a_overshift_5b",
        "shift_unit.a_overshift_8b",
        "shift_unit.a_neg_rhs_is_unsigned_overshift",
    ] {
        let st = status_of(&sh, p);
        assert!(matches!(st, Status::Proven { .. }), "{p}: {st:?}");
    }

    for p in [
        "shift_unit.a_bug_lshr_sign_ext",
        "shift_unit.a_bug_ashr_unctx_sign_ext",
        "shift_unit.a_bug_rhs_widens_lhs",
        "shift_unit.a_bug_signed_overshift_zero",
    ] {
        let st = status_of(&sh, p);
        assert!(matches!(st, Status::Cex { .. }), "{p}: {st:?}");
    }

    assert!(
        verify_certifaiger_dir(&cert_dir) >= 1,
        "expected Certifaiger witness for proved shift properties"
    );
}

// ============================================================================
// 2. IEEE 1800-2023 §11.4.6 / §11.4.13 — Wildcard equality (`==?`, `!=?`) & `inside`
// ============================================================================

/// Proves wildcard equality (`==?`, `!=?`) masking, complement, width extension,
/// and asymmetry, plus `inside` with constant & dynamic ranges `[lo:hi]`,
/// wildcard literals, and unpacked-array element lists via IC3/PDR + Certifaiger,
/// and catches mask/range mutants with BMC CEX (plus fail-closed rejection of
/// non-constant RHS on `==?`).
#[test]
fn wildcard_equality_and_inside_set_membership() {
    let dir = new_temp("wild_inside");
    let cert_dir = dir.0.join("certs");
    let Some(sh) = make_shell(&dir, "work", Some(cert_dir.clone())) else {
        return;
    };
    let sv_path = dir.0.join("wild_inside.sv");
    std::fs::write(
        &sv_path,
        r#"
module wild_inside (
  input  logic              clk,
  input  logic              rst,
  input  logic       [3:0]  nib,
  input  logic       [7:0]  byte_in,
  input  logic signed [7:0] sbyte,
  input  logic       [3:0]  dyn_lo,
  input  logic       [3:0]  dyn_hi,
  input  logic       [3:0]  elem0,
  input  logic       [3:0]  elem1
);
  logic [3:0] arr [0:1];
  assign arr[0] = elem0;
  assign arr[1] = elem1;

  // Wildcard equality with `?`, `z`, and `x` don't-care bits on RHS.
  logic weq_q, wneq_q, weq_zx, weq_wide;
  assign weq_q    = (nib ==? 4'b1?0?);
  assign wneq_q   = (nib !=? 4'b1?0?);
  assign weq_zx   = (byte_in ==? 8'b10??_0z1x);
  // Width-extended wildcard comparison: 4'b1?0? zero-extends to 8'b0000_1?0?.
  assign weq_wide = (byte_in ==? 4'b1?0?);

  // Set membership (`inside`) with:
  // (a) constant range + wildcard literal + scalar
  logic in_const_mix;
  assign in_const_mix = nib inside { [4'd2:4'd5], 4'b1?0?, 4'd15 };

  // (b) dynamic range [dyn_lo:dyn_hi] + unpacked array elements
  logic in_dyn_arr;
  assign in_dyn_arr = nib inside { [dyn_lo:dyn_hi], arr[0], arr[1] };

  // (c) signed range membership
  logic in_signed_rng;
  assign in_signed_rng = sbyte inside { [-8'sd4 : 8'sd3] };

  // Registered hit flags to exercise IC3/PDR + Certifaiger.
  logic q_weq_q, q_in_mix;
  always_ff @(posedge clk) begin
    if (rst) begin
      q_weq_q  <= 1'b0;
      q_in_mix <= 1'b0;
    end else begin
      q_weq_q  <= weq_q;
      q_in_mix <= in_const_mix;
    end
  end

  // --- Positive IEEE 1800-2023 §11.4.6 / §11.4.13 assertions (must be Proven) ---

  a_weq_mask_equiv: assert property (@(posedge clk) disable iff (rst)
    weq_q == ((nib & 4'b1010) == 4'b1000));

  a_weq_wneq_complement: assert property (@(posedge clk) disable iff (rst)
    wneq_q == !weq_q);

  a_weq_zx_mask_equiv: assert property (@(posedge clk) disable iff (rst)
    weq_zx == ((byte_in & 8'b1100_1010) == 8'b1000_0010));

  a_weq_width_zero_ext: assert property (@(posedge clk) disable iff (rst)
    weq_wide == ((byte_in[7:4] == 4'b0000) && ((byte_in[3:0] & 4'b1010) == 4'b1000)));

  a_inside_const_mix_equiv: assert property (@(posedge clk) disable iff (rst)
    in_const_mix == ((nib >= 4'd2 && nib <= 4'd5) || ((nib & 4'b1010) == 4'b1000) || (nib == 4'd15)));

  a_inside_dyn_arr_equiv: assert property (@(posedge clk) disable iff (rst)
    in_dyn_arr == ((nib >= dyn_lo && nib <= dyn_hi) || (nib == elem0) || (nib == elem1)));

  a_inside_signed_rng_equiv: assert property (@(posedge clk) disable iff (rst)
    in_signed_rng == ((sbyte >= -8'sd4) && (sbyte <= 8'sd3)));

  a_reg_wild_inside_implies: assert property (@(posedge clk) disable iff (rst)
    1'b1 |=> (!q_weq_q || q_in_mix));

  // --- Negative mutant assertions (must be caught with BMC CEX) ---

  // Mutant 1: forgets that upper bits of width-extended `byte_in ==? 4'b1?0?` must be 0.
  a_bug_weq_ignores_upper: assert property (@(posedge clk) disable iff (rst)
    weq_wide == ((byte_in[3:0] & 4'b1010) == 4'b1000));

  // Mutant 2: off-by-one exclusive range check on `inside { [4'd2:4'd5], ... }`.
  a_bug_inside_exclusive_hi: assert property (@(posedge clk) disable iff (rst)
    in_const_mix == ((nib >= 4'd2 && nib < 4'd5) || ((nib & 4'b1010) == 4'b1000) || (nib == 4'd15)));

  // Mutant 3: treats signed `inside { [-4:3] }` as unsigned comparison.
  a_bug_inside_unsigned_cmp: assert property (@(posedge clk) disable iff (rst)
    (sbyte == -8'sd1) |-> !in_signed_rng);
endmodule
"#,
    )
    .unwrap();

    sh.eval(&format!(
        "analyze -sv {{{}}}\n\
         elaborate -top wild_inside\n\
         clock clk\n\
         reset -expression {{rst}}\n\
         set_prove_time_limit 20s\n\
         set_engines informal-ic3\n\
         prove -property wild_inside.a_weq_mask_equiv\n\
         prove -property wild_inside.a_weq_wneq_complement\n\
         prove -property wild_inside.a_weq_zx_mask_equiv\n\
         prove -property wild_inside.a_weq_width_zero_ext\n\
         prove -property wild_inside.a_inside_const_mix_equiv\n\
         prove -property wild_inside.a_inside_dyn_arr_equiv\n\
         prove -property wild_inside.a_inside_signed_rng_equiv\n\
         prove -property wild_inside.a_reg_wild_inside_implies\n\
         set_engines informal-bmc\n\
         prove -property wild_inside.a_bug_weq_ignores_upper\n\
         prove -property wild_inside.a_bug_inside_exclusive_hi\n\
         prove -property wild_inside.a_bug_inside_unsigned_cmp",
        sv_path.display()
    ))
    .unwrap();

    for p in [
        "wild_inside.a_weq_mask_equiv",
        "wild_inside.a_weq_wneq_complement",
        "wild_inside.a_weq_zx_mask_equiv",
        "wild_inside.a_weq_width_zero_ext",
        "wild_inside.a_inside_const_mix_equiv",
        "wild_inside.a_inside_dyn_arr_equiv",
        "wild_inside.a_inside_signed_rng_equiv",
        "wild_inside.a_reg_wild_inside_implies",
    ] {
        let st = status_of(&sh, p);
        assert!(matches!(st, Status::Proven { .. }), "{p}: {st:?}");
    }

    for p in [
        "wild_inside.a_bug_weq_ignores_upper",
        "wild_inside.a_bug_inside_exclusive_hi",
        "wild_inside.a_bug_inside_unsigned_cmp",
    ] {
        let st = status_of(&sh, p);
        assert!(matches!(st, Status::Cex { .. }), "{p}: {st:?}");
    }

    assert!(
        verify_certifaiger_dir(&cert_dir) >= 1,
        "expected Certifaiger witness for proved wildcard/inside properties"
    );

    // Fail-closed asymmetry check: non-constant RHS on `==?` (`4'b1?0? ==? nib`) must be
    // rejected at lowering/prove time (LHS `?` is NOT treated as a symmetric wildcard).
    let neg_sv = dir.0.join("wild_asym_neg.sv");
    std::fs::write(
        &neg_sv,
        r#"
module wild_asym_neg (
  input  logic       clk,
  input  logic [3:0] nib,
  output logic       y
);
  assign y = (4'b1?0? ==? nib);
endmodule
"#,
    )
    .unwrap();
    let Some(sh_neg) = make_shell(&dir, "neg_work", None) else {
        return;
    };
    sh_neg
        .eval(&format!(
            "analyze -sv {{{}}}; elaborate -top wild_asym_neg; clock clk; assert -name a_chk {{y == 1'b1}}",
            neg_sv.display()
        ))
        .unwrap();
    let prove_out = sh_neg.eval("prove -all");
    let failed_msg = match prove_out {
        Err(e) => e.to_string(),
        Ok(_) => match status_of(&sh_neg, "a_chk") {
            Status::Error { message } => message,
            other => {
                panic!("expected fail-closed rejection for non-constant RHS ==?, got {other:?}")
            }
        },
    };
    assert!(
        failed_msg.to_lowercase().contains("wildcard")
            || failed_msg.to_lowercase().contains("constant"),
        "unexpected error for non-constant RHS ==?: {failed_msg}"
    );
}
