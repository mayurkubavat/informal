//! IEEE 1801-2018 (UPF 3.1) Power-Aware Formal Protocol Proofs:
//! Isolation clamping (`0`, `1`, `latch`, `Z`), `isolation_sense` polarity
//! (`high`/`low`), LP-SEC clamp equivalence, and engagement/release sequencing.

mod common;

use common::{find_assert, load_upf_str, make_lp_session as make_session, TempDir};
use informal_fpv::lp::{check_lp, CheckLpOpts, LpStage};
use informal_fpv::sec::{setup_sec, SecSetup, SecStatus};
use informal_fpv::session::Status;

fn new_temp(tag: &str) -> TempDir {
    common::new_temp("informal_upf_iso", tag)
}

/// Isolation clamping (`0`, `1`, `latch`, `Z`), active-high and active-low `isolation_sense`,
/// exact clamp value equivalence via LP-SEC, and isolation-before-shutoff / release-after-powerup
/// sequencing proofs (both PROVEN and CEX).
#[test]
fn isolation_clamp_modes_sense_and_sequencing() {
    let clean_sv = |active_low: bool, mask_z: bool| -> String {
        let iso_rst = if active_low { "1'b1" } else { "1'b0" };
        let iso_on = if active_low { "1'b0" } else { "1'b1" };
        let iso_off = if active_low { "1'b1" } else { "1'b0" };
        let iso_sig = if active_low { "iso_n" } else { "iso_en" };
        let out_assign = if mask_z {
            if active_low {
                "assign dout = (!iso_n) ? 8'hA5 : sw_out;"
            } else {
                "assign dout = iso_en ? 8'hA5 : sw_out;"
            }
        } else {
            "assign dout = sw_out;"
        };
        format!(
            r#"
module sw_unit (
  input  logic       clk,
  input  logic       rst_n,
  input  logic [7:0] din,
  output logic [7:0] dout
);
  assign dout = din ^ 8'h5A;
endmodule

module iso_top (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       sleep_req,
  input  logic [7:0] din,
  output logic [7:0] dout
);
  localparam logic [2:0] S_RUN     = 3'd0;
  localparam logic [2:0] S_ISO_ON  = 3'd1;
  localparam logic [2:0] S_OFF     = 3'd2;
  localparam logic [2:0] S_PWR_ON  = 3'd3;
  localparam logic [2:0] S_ISO_OFF = 3'd4;

  logic [2:0] st;
  logic       pwr_en;
  logic       pwr_ack;
  logic       {iso_sig};
  logic [7:0] sw_out;

  always_ff @(posedge clk or negedge rst_n) begin
    if (!rst_n) pwr_ack <= 1'b1;
    else        pwr_ack <= pwr_en;
  end

  always_ff @(posedge clk or negedge rst_n) begin
    if (!rst_n) begin
      st        <= S_RUN;
      pwr_en    <= 1'b1;
      {iso_sig} <= {iso_rst};
    end else begin
      case (st)
        S_RUN: begin
          pwr_en    <= 1'b1;
          {iso_sig} <= {iso_off};
          if (sleep_req) begin
            {iso_sig} <= {iso_on};
            st        <= S_ISO_ON;
          end
        end
        S_ISO_ON: begin
          pwr_en <= 1'b0;
          st     <= S_OFF;
        end
        S_OFF: begin
          if (!sleep_req) begin
            pwr_en <= 1'b1;
            st     <= S_PWR_ON;
          end
        end
        S_PWR_ON: begin
          if (pwr_ack) begin
            {iso_sig} <= {iso_off};
            st        <= S_ISO_OFF;
          end
        end
        S_ISO_OFF: begin
          st <= S_RUN;
        end
        default: begin
          st        <= S_RUN;
          pwr_en    <= 1'b1;
          {iso_sig} <= {iso_off};
        end
      endcase
    end
  end

  sw_unit u_sw (.clk(clk), .rst_n(rst_n), .din(din), .dout(sw_out));
  {out_assign}
endmodule
"#
        )
    };

    let make_upf = |clamp: &str, sense: &str, iso_sig: &str| -> String {
        format!(
            r#"
upf_version 3.1
set_design_top iso_top

create_supply_net VDD_AON
create_supply_net VDD_SW
create_supply_net VSS

create_supply_set SS_AON -function {{power VDD_AON}} -function {{ground VSS}}
create_supply_set SS_SW  -function {{power VDD_SW}}  -function {{ground VSS}}

create_power_domain PD_TOP -include_scope -supply {{primary SS_AON}}
create_power_domain PD_SW  -elements {{u_sw}} -supply {{primary SS_SW}}

create_power_switch SW_CORE -domain PD_SW \
  -input_supply_port  {{in VDD_AON}} \
  -output_supply_port {{out VDD_SW}} \
  -control_port       {{ctrl pwr_en}} \
  -ack_port           {{ack pwr_ack}} \
  -on_state           {{ON  in {{ctrl}}}} \
  -off_state          {{OFF {{!ctrl}}}}

add_power_state SS_AON \
  -state {{ON  -supply_expr {{power == {{FULL_ON 0.90}} && ground == {{FULL_ON 0.0}}}} -simstate NORMAL}}
add_power_state SS_SW \
  -state {{ON  -supply_expr {{power == {{FULL_ON 0.90}} && ground == {{FULL_ON 0.0}}}} -logic_expr {{pwr_en}}  -simstate NORMAL}} \
  -state {{OFF -supply_expr {{power == {{OFF}}          && ground == {{FULL_ON 0.0}}}} -logic_expr {{!pwr_en}} -simstate CORRUPT}}

set_isolation ISO_SW -domain PD_SW -applies_to outputs \
  -clamp_value {clamp} \
  -isolation_supply_set SS_AON \
  -isolation_signal {iso_sig} \
  -isolation_sense {sense} \
  -location parent
"#
        )
    };

    // 1. Deterministic clamp modes: 0, 1, latch with active-high isolation_sense -> PROVEN.
    for (tag, clamp) in [("c0", "0"), ("c1", "1"), ("clatch", "latch")] {
        let dir = new_temp(tag);
        let sv = clean_sv(false, false);
        let Some(mut s) = make_session(&dir, "iso_top.sv", &sv, "iso_top") else {
            return;
        };
        load_upf_str(&dir, &mut s, "iso.upf", &make_upf(clamp, "high", "iso_en"));
        check_lp(
            &mut s,
            &CheckLpOpts {
                stage: LpStage::Formal,
                prove_corruption: true,
                ..Default::default()
            },
        )
        .unwrap();

        assert!(
            matches!(
                find_assert(&s, "lp_iso_before_pwroff_PD_SW").status,
                Status::Proven { .. }
            ),
            "clamp={clamp}: expected lp_iso_before_pwroff_PD_SW Proven"
        );
        assert!(
            matches!(
                find_assert(&s, "lp_iso_hold_after_pwron_PD_SW").status,
                Status::Proven { .. }
            ),
            "clamp={clamp}: expected lp_iso_hold_after_pwron_PD_SW Proven"
        );
        assert!(
            matches!(
                find_assert(&s, "lp_corrupt_dout").status,
                Status::Proven { .. }
            ),
            "clamp={clamp}: expected lp_corrupt_dout Proven"
        );
    }

    // 2. LP-SEC equivalence against golden clamp-0, clamp-1, and clamp-latch behavioral specs.
    for (tag, clamp, golden_expr) in [
        ("sec_c0", "0", "assign dout = iso_en ? 8'h00 : (din ^ 8'h5A);"),
        ("sec_c1", "1", "assign dout = iso_en ? 8'hFF : (din ^ 8'h5A);"),
        (
            "sec_clatch",
            "latch",
            "logic [7:0] lat_q;\n  always_ff @(posedge clk or negedge rst_n) if (!rst_n) lat_q <= 8'h00; else if (!iso_en) lat_q <= (din ^ 8'h5A);\n  assign dout = iso_en ? lat_q : (din ^ 8'h5A);",
        ),
    ] {
        let dir = new_temp(tag);
        let imp_sv = clean_sv(false, false);
        let spec_sv = format!(
            r#"
module golden_iso_top (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       sleep_req,
  input  logic [7:0] din,
  output logic [7:0] dout
);
  localparam logic [2:0] S_RUN     = 3'd0;
  localparam logic [2:0] S_ISO_ON  = 3'd1;
  localparam logic [2:0] S_OFF     = 3'd2;
  localparam logic [2:0] S_PWR_ON  = 3'd3;
  localparam logic [2:0] S_ISO_OFF = 3'd4;
  logic [2:0] st;
  logic       pwr_en, pwr_ack, iso_en;
  always_ff @(posedge clk or negedge rst_n) if (!rst_n) pwr_ack <= 1'b1; else pwr_ack <= pwr_en;
  always_ff @(posedge clk or negedge rst_n) begin
    if (!rst_n) begin st <= S_RUN; pwr_en <= 1'b1; iso_en <= 1'b0; end
    else case (st)
      S_RUN:     begin pwr_en <= 1'b1; iso_en <= 1'b0; if (sleep_req) begin iso_en <= 1'b1; st <= S_ISO_ON; end end
      S_ISO_ON:  begin pwr_en <= 1'b0; st <= S_OFF; end
      S_OFF:     if (!sleep_req) begin pwr_en <= 1'b1; st <= S_PWR_ON; end
      S_PWR_ON:  if (pwr_ack) begin iso_en <= 1'b0; st <= S_ISO_OFF; end
      S_ISO_OFF: st <= S_RUN;
      default:   begin st <= S_RUN; pwr_en <= 1'b1; iso_en <= 1'b0; end
    endcase
  end
  {golden_expr}
endmodule
"#
        );
        let spec_path = dir.0.join("golden_iso_top.sv");
        std::fs::write(&spec_path, spec_sv).unwrap();
        let Some(mut s) = make_session(&dir, "iso_top.sv", &imp_sv, "iso_top") else {
            return;
        };
        load_upf_str(&dir, &mut s, "iso.upf", &make_upf(clamp, "high", "iso_en"));
        setup_sec(
            &mut s,
            SecSetup {
                spec_files: vec![spec_path],
                spec_top: Some("golden_iso_top".into()),
                imp_files: vec![dir.0.join("iso_top.sv")],
                imp_top: Some("iso_top".into()),
                clock: Some("clk".into()),
                reset: Some("!rst_n".into()),
                ..Default::default()
            },
        )
        .unwrap();
        check_lp(
            &mut s,
            &CheckLpOpts {
                sec: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!s.sec.checks.is_empty());
        assert!(
            s.sec.checks.iter().all(|c| c.status == SecStatus::Proven),
            "clamp={clamp} SEC mismatch: {:#?}",
            s.sec.checks
        );
    }

    // 3. ClampValue::Z: unmasked consumer sees floating Z corruption (CEX), masked consumer Proves.
    {
        let dir_z_bad = new_temp("cz_unmasked");
        let Some(mut s_bad) =
            make_session(&dir_z_bad, "iso_top.sv", &clean_sv(false, false), "iso_top")
        else {
            return;
        };
        load_upf_str(
            &dir_z_bad,
            &mut s_bad,
            "iso_z.upf",
            &make_upf("Z", "high", "iso_en"),
        );
        check_lp(
            &mut s_bad,
            &CheckLpOpts {
                stage: LpStage::Formal,
                prove_corruption: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            matches!(
                find_assert(&s_bad, "lp_corrupt_dout").status,
                Status::Cex { .. }
            ),
            "unmasked Z-clamp must produce CEX"
        );

        let dir_z_ok = new_temp("cz_masked");
        let Some(mut s_ok) =
            make_session(&dir_z_ok, "iso_top.sv", &clean_sv(false, true), "iso_top")
        else {
            return;
        };
        load_upf_str(
            &dir_z_ok,
            &mut s_ok,
            "iso_z.upf",
            &make_upf("Z", "high", "iso_en"),
        );
        check_lp(
            &mut s_ok,
            &CheckLpOpts {
                stage: LpStage::Formal,
                prove_corruption: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            matches!(
                find_assert(&s_ok, "lp_corrupt_dout").status,
                Status::Proven { .. }
            ),
            "masked Z-clamp consumer must Prove"
        );
    }

    // 4. Active-low isolation_sense (`low`): properly polarized PMU -> PROVEN; inverted polarity -> CEX.
    {
        let dir_low_ok = new_temp("sense_low_ok");
        let Some(mut s_ok) =
            make_session(&dir_low_ok, "iso_top.sv", &clean_sv(true, false), "iso_top")
        else {
            return;
        };
        load_upf_str(
            &dir_low_ok,
            &mut s_ok,
            "iso_low.upf",
            &make_upf("0", "low", "iso_n"),
        );
        check_lp(
            &mut s_ok,
            &CheckLpOpts {
                stage: LpStage::Formal,
                prove_corruption: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(matches!(
            find_assert(&s_ok, "lp_iso_before_pwroff_PD_SW").status,
            Status::Proven { .. }
        ));
        assert!(matches!(
            find_assert(&s_ok, "lp_iso_hold_after_pwron_PD_SW").status,
            Status::Proven { .. }
        ));
        assert!(matches!(
            find_assert(&s_ok, "lp_corrupt_dout").status,
            Status::Proven { .. }
        ));

        // Polarity mismatch: UPF declares `isolation_sense low` on active-high `iso_en`!
        let dir_low_bad = new_temp("sense_low_bad");
        let Some(mut s_bad) = make_session(
            &dir_low_bad,
            "iso_top.sv",
            &clean_sv(false, false),
            "iso_top",
        ) else {
            return;
        };
        load_upf_str(
            &dir_low_bad,
            &mut s_bad,
            "iso_low_bad.upf",
            &make_upf("0", "low", "iso_en"),
        );
        check_lp(
            &mut s_bad,
            &CheckLpOpts {
                stage: LpStage::Formal,
                prove_corruption: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(matches!(
            find_assert(&s_bad, "lp_iso_before_pwroff_PD_SW").status,
            Status::Cex { .. }
        ));
        assert!(matches!(
            find_assert(&s_bad, "lp_corrupt_dout").status,
            Status::Cex { .. }
        ));
    }

    // 5. Mis-sequenced PMU: isolation released BEFORE power-up ack settles -> CEX!
    {
        let sv_early_release = r#"
module sw_unit (
  input  logic       clk,
  input  logic       rst_n,
  input  logic [7:0] din,
  output logic [7:0] dout
);
  assign dout = din ^ 8'h5A;
endmodule

module iso_top (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       sleep_req,
  input  logic [7:0] din,
  output logic [7:0] dout
);
  localparam logic [1:0] S_RUN    = 2'd0;
  localparam logic [1:0] S_ISO_ON = 2'd1;
  localparam logic [1:0] S_OFF    = 2'd2;
  logic [1:0] st;
  logic       pwr_en, pwr_ack, iso_en;
  logic [7:0] sw_out;

  always_ff @(posedge clk or negedge rst_n) begin
    if (!rst_n) pwr_ack <= 1'b1;
    else        pwr_ack <= pwr_en;
  end

  always_ff @(posedge clk or negedge rst_n) begin
    if (!rst_n) begin
      st     <= S_RUN;
      pwr_en <= 1'b1;
      iso_en <= 1'b0;
    end else case (st)
      S_RUN: if (sleep_req) begin iso_en <= 1'b1; st <= S_ISO_ON; end
      S_ISO_ON: begin pwr_en <= 1'b0; st <= S_OFF; end
      S_OFF: if (!sleep_req) begin
        // BUG: deasserts iso_en on the same cycle pwr_en rises, before pwr_ack settles!
        pwr_en <= 1'b1;
        iso_en <= 1'b0;
        st     <= S_RUN;
      end
      default: st <= S_RUN;
    endcase
  end

  sw_unit u_sw (.clk(clk), .rst_n(rst_n), .din(din), .dout(sw_out));
  assign dout = sw_out;
endmodule
"#;
        let dir = new_temp("early_release");
        let Some(mut s) = make_session(&dir, "iso_top.sv", sv_early_release, "iso_top") else {
            return;
        };
        load_upf_str(&dir, &mut s, "iso.upf", &make_upf("0", "high", "iso_en"));
        check_lp(
            &mut s,
            &CheckLpOpts {
                stage: LpStage::Formal,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(matches!(
            find_assert(&s, "lp_iso_before_pwroff_PD_SW").status,
            Status::Proven { .. }
        ));
        assert!(
            matches!(
                find_assert(&s, "lp_iso_hold_after_pwron_PD_SW").status,
                Status::Cex { .. }
            ),
            "early isolation release before pwr_ack must produce CEX"
        );
        assert!(s
            .lp
            .violations
            .iter()
            .any(|v| v.rule_id == "LP_PMU_SEQ_FAIL"));
    }
}
