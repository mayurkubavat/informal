//! End-to-end formal verification tests for:
//! 1. `reset -non_resettable_regs 0|1|x` (combined, standalone, partial-X, `anyconst`, reset preservation).
//! 2. Subroutine formal/return non-zero-LSB `packed_bounds` (e.g. `logic [63:6]`, `typedef`).
//! 3. Instance-array wide packed port actual slicing (`u[3:0]` with wide `[31:0]` ports + scalar fanout).

mod common;

use common::{make_shell, new_temp};

#[test]
fn reset_non_resettable_regs_0_1_x_end_to_end() {
    let dir = new_temp("informal", "nonreset-regs");
    let sv = dir.0.join("top.sv");
    std::fs::write(
        &sv,
        r#"
module top (
    input  logic       clk,
    input  logic       rst,
    output logic [3:0] o_nr,
    output logic [3:0] o_rst,
    output logic [3:0] o_partial,
    output logic [3:0] o_any
);
    (* anyconst *) logic [3:0] k;
    logic [3:0] r_nr;
    logic [3:0] r_rst;
    logic [3:0] r_partial = 4'b10x0;

    always_ff @(posedge clk) begin
        if (!rst) r_nr <= r_nr;
        if (rst)  r_rst <= 4'h5;
        else      r_rst <= r_rst;
        r_partial <= r_partial;
    end

    assign o_nr      = r_nr;
    assign o_rst     = r_rst;
    assign o_partial = r_partial;
    assign o_any     = k;
endmodule
"#,
    )
    .unwrap();

    // 1. Default `x`: non-resettable `r_nr` is unconstrained (CEX), resettable `r_rst` resets to 5 (Proven).
    let Some(sh_x) = make_shell(&dir, "mode_x", None) else {
        return;
    };
    sh_x.eval(&format!(
        "analyze -sv {{{}}}; elaborate -top top; clock clk; reset -expression {{rst}}",
        sv.display()
    ))
    .unwrap();
    sh_x.eval("assert -name a_nr_zero {o_nr == 4'h0}").unwrap();
    sh_x.eval("assert -name a_rst_five {o_rst == 4'h5}")
        .unwrap();
    sh_x.eval("assert -name a_any_zero {o_any == 4'h0}")
        .unwrap();
    sh_x.eval("prove -all").unwrap();
    assert_eq!(sh_x.eval("get_status a_nr_zero").unwrap(), "cex");
    assert_eq!(sh_x.eval("get_status a_rst_five").unwrap(), "proven");
    assert_eq!(sh_x.eval("get_status a_any_zero").unwrap(), "cex");

    // 2. Combined `reset -expression {rst} -non_resettable_regs 0`:
    //    `r_nr == 0` Proven, partial `4'b10x0` -> `4'b1000` Proven, `r_rst == 5` Proven, `anyconst` still CEX.
    let Some(sh_0) = make_shell(&dir, "mode_0", None) else {
        return;
    };
    sh_0.eval(&format!(
        "analyze -sv {{{}}}; elaborate -top top; clock clk; reset -expression {{rst}} -non_resettable_regs 0",
        sv.display()
    ))
    .unwrap();
    sh_0.eval("assert -name a_nr_zero {o_nr == 4'h0}").unwrap();
    sh_0.eval("assert -name a_partial_zero {o_partial == 4'b1000}")
        .unwrap();
    sh_0.eval("assert -name a_rst_five {o_rst == 4'h5}")
        .unwrap();
    sh_0.eval("assert -name a_any_zero {o_any == 4'h0}")
        .unwrap();
    sh_0.eval("prove -all").unwrap();
    assert_eq!(sh_0.eval("get_status a_nr_zero").unwrap(), "proven");
    assert_eq!(sh_0.eval("get_status a_partial_zero").unwrap(), "proven");
    assert_eq!(sh_0.eval("get_status a_rst_five").unwrap(), "proven");
    assert_eq!(sh_0.eval("get_status a_any_zero").unwrap(), "cex");

    // 3. Standalone `reset -non_resettable_regs 1` after `reset -expression {rst}`:
    //    Preserves `rst`, initializes `r_nr` to `4'hF`, `r_partial` to `4'b1010`, keeps `anyconst` free.
    let Some(sh_1) = make_shell(&dir, "mode_1", None) else {
        return;
    };
    sh_1.eval(&format!(
        "analyze -sv {{{}}}; elaborate -top top; clock clk; reset -expression {{rst}}; reset -non_resettable_regs 1",
        sv.display()
    ))
    .unwrap();
    sh_1.eval("assert -name a_nr_ones {o_nr == 4'hF}").unwrap();
    sh_1.eval("assert -name a_partial_one {o_partial == 4'b1010}")
        .unwrap();
    sh_1.eval("assert -name a_rst_five {o_rst == 4'h5}")
        .unwrap();
    sh_1.eval("assert -name a_any_ones {o_any == 4'hF}")
        .unwrap();
    sh_1.eval("prove -all").unwrap();
    assert_eq!(sh_1.eval("get_status a_nr_ones").unwrap(), "proven");
    assert_eq!(sh_1.eval("get_status a_partial_one").unwrap(), "proven");
    assert_eq!(sh_1.eval("get_status a_rst_five").unwrap(), "proven");
    assert_eq!(sh_1.eval("get_status a_any_ones").unwrap(), "cex");

    // 4. Reverting back via standalone `reset -non_resettable_regs x` restores `Init::Free`.
    sh_0.eval("reset -non_resettable_regs x").unwrap();
    sh_0.eval("assert -name a_nr_zero_after_x {o_nr == 4'h0}")
        .unwrap();
    sh_0.eval("prove -property a_nr_zero_after_x").unwrap();
    assert_eq!(sh_0.eval("get_status a_nr_zero_after_x").unwrap(), "cex");
}

#[test]
fn subroutine_packed_bounds_and_instance_array_slicing_e2e() {
    let dir = new_temp("informal", "pbounds-instarr");
    let sv = dir.0.join("top.sv");
    std::fs::write(
        &sv,
        r#"
module lane (
    input  logic [7:0] a,
    input  logic [7:0] mask,
    output logic [7:0] y
);
    assign y = a ^ mask;
endmodule

module top (
    input  logic        clk,
    input  logic        rst,
    input  logic [63:6] addr,
    input  logic [31:0] bus_in,
    input  logic [7:0]  mask,
    output logic [4:0]  lo5_inline,
    output logic [4:0]  lo5_typedef,
    output logic [7:0]  ret_vec,
    output logic [31:0] bus_out
);
    typedef logic [63:6] addr_t;

    function automatic logic [4:0] get_lo5(input logic [63:6] a);
        return a[10:6];
    endfunction

    function automatic logic [4:0] get_lo5_td(input addr_t a);
        return a[10:6];
    endfunction

    function automatic logic [13:6] build_ret(input logic [3:0] hi, input logic [3:0] lo);
        build_ret = '0;
        build_ret[13:10] = hi;
        build_ret[9:6]   = lo;
    endfunction

    always_comb begin
        lo5_inline  = get_lo5(addr);
        lo5_typedef = get_lo5_td(addr);
        ret_vec     = build_ret(addr[13:10], addr[9:6]);
    end

    lane u_lanes [3:0] (
        .a    (bus_in),
        .mask (mask),
        .y    (bus_out)
    );
endmodule
"#,
    )
    .unwrap();

    let Some(sh) = make_shell(&dir, "e2e", None) else {
        return;
    };
    sh.eval(&format!(
        "analyze -sv {{{}}}; elaborate -top top; clock clk; reset -expression {{rst}}",
        sv.display()
    ))
    .unwrap();
    sh.eval("assert -name a_inline {lo5_inline == addr[10:6]}")
        .unwrap();
    sh.eval("assert -name a_typedef {lo5_typedef == addr[10:6]}")
        .unwrap();
    sh.eval("assert -name a_ret {ret_vec == addr[13:6]}")
        .unwrap();
    sh.eval("assert -name a_inst_arr {bus_out == (bus_in ^ {4{mask}})}")
        .unwrap();
    sh.eval("prove -all").unwrap();

    assert_eq!(sh.eval("get_status a_inline").unwrap(), "proven");
    assert_eq!(sh.eval("get_status a_typedef").unwrap(), "proven");
    assert_eq!(sh.eval("get_status a_ret").unwrap(), "proven");
    assert_eq!(sh.eval("get_status a_inst_arr").unwrap(), "proven");
}

#[test]
fn case_eq_known_proves_by_default_and_xz_literal_respects_isunknown_is_false() {
    let dir = new_temp("informal", "case-eq-modes");
    let sv_known = dir.0.join("known_rst.sv");
    std::fs::write(
        &sv_known,
        r#"
module known_rst (
    input  logic       clk,
    input  logic       creset,
    input  logic [3:0] d,
    output logic [3:0] q
);
    always_ff @(posedge clk) begin
        if (creset === 1'b1) q <= 4'd0;
        else                 q <= d;
    end
    p_rst_guard: assert property (@(posedge clk) disable iff (creset !== 1'b0) (q === q));
    p_track:     assert property (@(posedge clk) disable iff (creset !== 1'b0) ($past(creset) === 1'b0) |-> (q === $past(d)));
endmodule
"#,
    )
    .unwrap();

    // 1. Default mode (`TwoStateKnown`): `disable iff (creset !== 1'b0)` and `===` on known 4-state
    //    signals prove cleanly out of the box.
    let Some(sh) = make_shell(&dir, "known", None) else {
        return;
    };
    sh.eval(&format!(
        "analyze -sv {{{}}}; elaborate -top known_rst; clock clk; reset -expression {{creset}}; prove -all",
        sv_known.display()
    ))
    .unwrap();
    assert_eq!(
        sh.eval("get_status known_rst.p_rst_guard").unwrap(),
        "proven"
    );
    assert_eq!(sh.eval("get_status known_rst.p_track").unwrap(), "proven");

    // 2. `set_lowering strict_case_eq on`: rejects 4-state `===`/`!==` with actionable hint.
    sh.eval("set_lowering strict_case_eq on").unwrap();
    assert!(sh
        .eval("set_lowering")
        .unwrap()
        .contains("strict_case_eq on"));
    sh.eval("elaborate -top known_rst; clock clk; reset -expression {creset}; prove -all")
        .unwrap();
    assert_eq!(
        sh.eval("get_status known_rst.p_rst_guard").unwrap(),
        "error"
    );
    let strict_detail = match &sh
        .session
        .borrow()
        .props
        .iter()
        .find(|p| p.name == "known_rst.p_rst_guard")
        .unwrap()
        .status
    {
        informal_fpv::session::Status::Error { message: msg } => msg.clone(),
        other => panic!("expected Error status, got {other:?}"),
    };
    assert!(
        strict_detail.contains("===") && strict_detail.contains("strict_case_eq off"),
        "expected strict_case_eq hint, got: {strict_detail}"
    );
    sh.eval("set_lowering strict_case_eq off").unwrap();

    // 3. Explicit X/Z literal comparison fails closed by default with `isunknown_is_false` hint,
    //    and proves cleanly (along with external-property `$isunknown`) when `isunknown_is_false on`.
    let sv_xz = dir.0.join("xz_case_eq.sv");
    std::fs::write(
        &sv_xz,
        r#"
module xz_case_eq (
    input  logic       clk,
    input  logic       rst,
    input  logic [3:0] a,
    output logic [3:0] q
);
    always_ff @(posedge clk) begin
        if (rst) q <= 4'd0;
        else     q <= a;
    end
    p_not_x: assert property (@(posedge clk) disable iff (rst !== 1'b0) (q !== 4'bxxxx));
endmodule
"#,
    )
    .unwrap();

    let Some(sh_xz) = make_shell(&dir, "xz", None) else {
        return;
    };
    sh_xz
        .eval(&format!(
            "analyze -sv {{{}}}; elaborate -top xz_case_eq; clock clk; reset -expression {{rst}}; prove -all",
            sv_xz.display()
        ))
        .unwrap();
    assert_eq!(
        sh_xz.eval("get_status xz_case_eq.p_not_x").unwrap(),
        "error"
    );
    let xz_detail = match &sh_xz
        .session
        .borrow()
        .props
        .iter()
        .find(|p| p.name == "xz_case_eq.p_not_x")
        .unwrap()
        .status
    {
        informal_fpv::session::Status::Error { message: msg } => msg.clone(),
        other => panic!("expected Error status, got {other:?}"),
    };
    assert!(
        xz_detail.contains("X/Z literal") && xz_detail.contains("isunknown_is_false on"),
        "expected isunknown_is_false hint, got: {xz_detail}"
    );

    sh_xz.eval("set_lowering isunknown_is_false on").unwrap();
    sh_xz
        .eval("elaborate -top xz_case_eq; clock clk; reset -expression {rst}")
        .unwrap();
    sh_xz
        .eval("assert -name a_ext_no_x {!$isunknown(q)}")
        .unwrap();
    sh_xz.eval("prove -all").unwrap();
    assert_eq!(
        sh_xz.eval("get_status xz_case_eq.p_not_x").unwrap(),
        "proven"
    );
    assert_eq!(sh_xz.eval("get_status a_ext_no_x").unwrap(), "proven");
}
