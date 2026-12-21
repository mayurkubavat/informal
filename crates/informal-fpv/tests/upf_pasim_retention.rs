//! IEEE 1801-2018 (UPF 3.1) Power-Aware Formal Protocol Proofs:
//! Retention balloon-latch save/restore protocol ordering, backup supply
//! continuity, and clock/reset quiescence checks.

mod common;

use common::{find_assert, load_upf_str, make_lp_session as make_session, TempDir};
use informal_fpv::lp::{check_lp, CheckLpOpts, LpStage};
use informal_fpv::session::Status;

fn new_temp(tag: &str) -> TempDir {
    common::new_temp("informal_upf_ret", tag)
}

/// Retention balloon-latch save/restore protocol proof alignment:
/// PROVEN when save/restore is ordered with retention supply alive and clock/reset quiescent;
/// CEX on save during shutoff, restore during shutoff, backup supply droop/off, or clock/reset conflict.
#[test]
fn retention_balloon_latch_save_restore_protocol() {
    let make_ret_sv = |bug_mode: u32| -> String {
        format!(
            r#"
module ret_core (
  input  logic       clk,
  input  logic       core_rst_n,
  input  logic       core_clk_en,
  input  logic       we,
  input  logic [7:0] din,
  output logic [7:0] core_out
);
  logic [7:0] cfg_q;
  always_ff @(posedge clk or negedge core_rst_n) begin
    if (!core_rst_n)          cfg_q <= 8'h00;
    else if (core_clk_en && we) cfg_q <= din;
  end
  assign core_out = cfg_q;
endmodule

module ret_soc (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       sleep_req,
  input  logic       we,
  input  logic [7:0] din,
  output logic [7:0] dout
);
  localparam int BUG_MODE = {bug_mode};

  localparam logic [2:0] ST_RUN      = 3'd0;
  localparam logic [2:0] ST_CLK_GATE = 3'd1;
  localparam logic [2:0] ST_ISO_ON   = 3'd2;
  localparam logic [2:0] ST_SAVE     = 3'd3;
  localparam logic [2:0] ST_PWR_OFF  = 3'd4;
  localparam logic [2:0] ST_PWR_ON   = 3'd5;
  localparam logic [2:0] ST_RESTORE  = 3'd6;
  localparam logic [2:0] ST_ISO_OFF  = 3'd7;

  logic [2:0] st;
  logic       pwr_ctrl;
  logic       pwr_ack;
  logic       ret_bk_en;
  logic       iso_en;
  logic       ret_save;
  logic       ret_restore;
  logic       core_clk_en;
  logic       core_rst_n;
  logic [7:0] core_out;

  always_ff @(posedge clk or negedge rst_n) begin
    if (!rst_n) pwr_ack <= 1'b1;
    else        pwr_ack <= pwr_ctrl;
  end

  always_ff @(posedge clk or negedge rst_n) begin
    if (!rst_n) begin
      st          <= ST_RUN;
      pwr_ctrl    <= 1'b1;
      ret_bk_en   <= 1'b1;
      iso_en      <= 1'b0;
      ret_save    <= 1'b0;
      ret_restore <= 1'b0;
      core_clk_en <= 1'b1;
      core_rst_n  <= 1'b0;
    end else begin
      core_rst_n <= 1'b1;
      case (st)
        ST_RUN: begin
          pwr_ctrl    <= 1'b1;
          ret_bk_en   <= 1'b1;
          iso_en      <= 1'b0;
          ret_save    <= 1'b0;
          ret_restore <= 1'b0;
          if (sleep_req) begin
            // BUG_MODE 3: leaves core_clk_en HIGH during save (clock-quiescence violation).
            core_clk_en <= (BUG_MODE == 3) ? 1'b1 : 1'b0;
            st          <= ST_CLK_GATE;
          end else begin
            core_clk_en <= 1'b1;
          end
        end
        ST_CLK_GATE: begin
          iso_en <= 1'b1;
          st     <= ST_ISO_ON;
        end
        ST_ISO_ON: begin
          if (BUG_MODE == 1) begin
            // BUG_MODE 1: powers off BEFORE asserting ret_save!
            pwr_ctrl <= 1'b0;
            st       <= ST_SAVE;
          end else begin
            ret_save <= 1'b1;
            st       <= ST_SAVE;
          end
        end
        ST_SAVE: begin
          if (BUG_MODE == 1) begin
            ret_save <= 1'b1;
            st       <= ST_PWR_OFF;
          end else begin
            ret_save <= 1'b0;
            pwr_ctrl <= 1'b0;
            st       <= ST_PWR_OFF;
          end
        end
        ST_PWR_OFF: begin
          ret_save <= 1'b0;
          // BUG_MODE 2: drops retention backup supply while domain is powered off!
          if (BUG_MODE == 2) begin
            ret_bk_en <= 1'b0;
          end
          if (!sleep_req) begin
            ret_bk_en <= 1'b1;
            pwr_ctrl  <= 1'b1;
            st        <= ST_PWR_ON;
          end
        end
        ST_PWR_ON: begin
          if (pwr_ack) begin
            ret_restore <= 1'b1;
            // BUG_MODE 4: asserts domain async reset during retention restore!
            if (BUG_MODE == 4) begin
              core_rst_n <= 1'b0;
            end
            st <= ST_RESTORE;
          end
        end
        ST_RESTORE: begin
          ret_restore <= 1'b0;
          iso_en      <= 1'b0;
          st          <= ST_ISO_OFF;
        end
        ST_ISO_OFF: begin
          core_clk_en <= 1'b1;
          st          <= ST_RUN;
        end
        default: st <= ST_RUN;
      endcase
    end
  end

  ret_core u_core (
    .clk        (clk),
    .core_rst_n (core_rst_n),
    .core_clk_en(core_clk_en),
    .we         (we),
    .din        (din),
    .core_out   (core_out)
  );

  assign dout = core_out;
endmodule
"#
        )
    };

    let ret_upf = r#"
upf_version 3.1
set_design_top ret_soc

create_supply_net VDD_AON
create_supply_net VDD_CORE
create_supply_net VDD_RET
create_supply_net VSS

create_supply_set SS_AON  -function {power VDD_AON}  -function {ground VSS}
create_supply_set SS_CORE -function {power VDD_CORE} -function {ground VSS}
create_supply_set SS_RET  -function {power VDD_RET}  -function {ground VSS}

create_power_domain PD_TOP  -include_scope    -supply {primary SS_AON}
create_power_domain PD_CORE -elements {u_core} -supply {primary SS_CORE}

create_power_switch PSW_CORE -domain PD_CORE \
  -input_supply_port  {in VDD_AON} \
  -output_supply_port {out VDD_CORE} \
  -control_port       {ctrl pwr_ctrl} \
  -ack_port           {ack pwr_ack} \
  -on_state           {ON  in {ctrl}} \
  -off_state          {OFF {!ctrl}}

create_power_switch PSW_RET -domain PD_TOP \
  -input_supply_port  {in VDD_AON} \
  -output_supply_port {out VDD_RET} \
  -control_port       {ctrl ret_bk_en} \
  -on_state           {ON  in {ctrl}} \
  -off_state          {OFF {!ctrl}}

add_power_state SS_AON \
  -state {ON  -supply_expr {power == {FULL_ON 0.90} && ground == {FULL_ON 0.0}} -simstate NORMAL}
add_power_state SS_CORE \
  -state {ON  -supply_expr {power == {FULL_ON 0.90} && ground == {FULL_ON 0.0}} -logic_expr {pwr_ctrl}  -simstate NORMAL} \
  -state {OFF -supply_expr {power == {OFF}          && ground == {FULL_ON 0.0}} -logic_expr {!pwr_ctrl} -simstate CORRUPT}
add_power_state SS_RET \
  -state {ON  -supply_expr {power == {FULL_ON 0.90} && ground == {FULL_ON 0.0}} -logic_expr {ret_bk_en}  -simstate NORMAL} \
  -state {OFF -supply_expr {power == {OFF}          && ground == {FULL_ON 0.0}} -logic_expr {!ret_bk_en} -simstate CORRUPT}

set_isolation iso_core -domain PD_CORE -applies_to outputs -clamp_value 0 \
  -isolation_supply_set SS_AON -isolation_signal iso_en -isolation_sense high -location parent

set_retention ret_core -domain PD_CORE -retention_supply_set SS_RET \
  -save_signal {ret_save high} \
  -save_condition {!core_clk_en && core_rst_n} \
  -restore_signal {ret_restore high} \
  -restore_condition {!core_clk_en && core_rst_n} \
  -retention_condition {!core_clk_en && core_rst_n}

set_retention_elements ret_elems -domain PD_CORE -elements {u_core/cfg_q}
"#;

    // 1. Clean retention sequence (BUG_MODE = 0) -> ALL LowPower assertions PROVEN!
    {
        let dir = new_temp("ret_clean");
        let Some(mut s) = make_session(&dir, "ret_soc.sv", &make_ret_sv(0), "ret_soc") else {
            return;
        };
        load_upf_str(&dir, &mut s, "ret.upf", ret_upf);
        check_lp(
            &mut s,
            &CheckLpOpts {
                stage: LpStage::Formal,
                ..Default::default()
            },
        )
        .unwrap();

        for expected in [
            "lp_ret_save_order_PD_CORE",
            "lp_ret_restore_order_PD_CORE",
            "lp_ret_save_restore_mutex_PD_CORE",
            "lp_ret_save_cond_PD_CORE",
            "lp_ret_restore_cond_PD_CORE",
            "lp_ret_hold_cond_PD_CORE",
            "lp_ret_async_rst_clean_PD_CORE",
            "lp_ret_value_preserved_",
        ] {
            let p = find_assert(&s, expected);
            assert!(
                matches!(p.status, Status::Proven { .. }),
                "clean retention must prove `{expected}`, got {p:#?}"
            );
        }
    }

    // 2. Save during shutoff (BUG_MODE = 1) -> lp_ret_save_order CEX + lp_ret_value_preserved CEX!
    {
        let dir = new_temp("ret_save_off");
        let Some(mut s) = make_session(&dir, "ret_soc.sv", &make_ret_sv(1), "ret_soc") else {
            return;
        };
        load_upf_str(&dir, &mut s, "ret.upf", ret_upf);
        check_lp(
            &mut s,
            &CheckLpOpts {
                stage: LpStage::Formal,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(matches!(
            find_assert(&s, "lp_ret_save_order_PD_CORE").status,
            Status::Cex { .. }
        ));
        assert!(matches!(
            find_assert(&s, "lp_ret_value_preserved_").status,
            Status::Cex { .. }
        ));
    }

    // 3. Retention backup supply turns OFF during sleep (BUG_MODE = 2) -> lp_ret_value_preserved CEX!
    {
        let dir = new_temp("ret_bk_off");
        let Some(mut s) = make_session(&dir, "ret_soc.sv", &make_ret_sv(2), "ret_soc") else {
            return;
        };
        load_upf_str(&dir, &mut s, "ret.upf", ret_upf);
        check_lp(
            &mut s,
            &CheckLpOpts {
                stage: LpStage::Formal,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            matches!(
                find_assert(&s, "lp_ret_value_preserved_").status,
                Status::Cex { .. }
            ),
            "retention backup collapse must corrupt retained flop"
        );
        assert!(s
            .lp
            .violations
            .iter()
            .any(|v| v.rule_id == "LP_RET_VALUE_CORRUPTED"));
    }

    // 4. Clock active during save (BUG_MODE = 3) -> lp_ret_save_cond CEX + lp_ret_value_preserved CEX!
    {
        let dir = new_temp("ret_clk_conflict");
        let Some(mut s) = make_session(&dir, "ret_soc.sv", &make_ret_sv(3), "ret_soc") else {
            return;
        };
        load_upf_str(&dir, &mut s, "ret.upf", ret_upf);
        check_lp(
            &mut s,
            &CheckLpOpts {
                stage: LpStage::Formal,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(matches!(
            find_assert(&s, "lp_ret_save_cond_PD_CORE").status,
            Status::Cex { .. }
        ));
        assert!(matches!(
            find_assert(&s, "lp_ret_value_preserved_").status,
            Status::Cex { .. }
        ));
    }

    // 5. Async reset conflict during restore (BUG_MODE = 4) -> lp_ret_async_rst_clean & lp_ret_restore_cond CEX!
    {
        let dir = new_temp("ret_rst_conflict");
        let Some(mut s) = make_session(&dir, "ret_soc.sv", &make_ret_sv(4), "ret_soc") else {
            return;
        };
        load_upf_str(&dir, &mut s, "ret.upf", ret_upf);
        check_lp(
            &mut s,
            &CheckLpOpts {
                stage: LpStage::Formal,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(matches!(
            find_assert(&s, "lp_ret_async_rst_clean_PD_CORE").status,
            Status::Cex { .. }
        ));
        assert!(matches!(
            find_assert(&s, "lp_ret_restore_cond_PD_CORE").status,
            Status::Cex { .. }
        ));
    }
}
