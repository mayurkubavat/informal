//! IEEE 1801-2018 (UPF 3.1) Power-Aware Formal Protocol Proofs:
//! Level-shifter voltage-crossing direction (`high_to_low`, `low_to_high`, `both`)
//! and switchable shifter-supply continuity proofs.

mod common;

use common::{find_assert, load_upf_str, make_lp_session as make_session, TempDir};
use informal_fpv::lp::{check_lp, CheckLpOpts, LpStage};
use informal_fpv::session::Status;

fn new_temp(tag: &str) -> TempDir {
    common::new_temp("informal_upf_ls", tag)
}

/// Level-shifter formal crossing proofs (`high_to_low`, `low_to_high`, `both`,
/// missing shifter, wrong direction, and shifter supply OFF -> CEX; valid powered shifter -> PROVEN).
#[test]
fn level_shifter_voltage_crossing_and_supply_proofs() {
    let sv_static = r#"
module src_blk (
  input  logic       clk,
  input  logic       rst_n,
  input  logic [7:0] din,
  output logic [7:0] src_out
);
  logic [7:0] q;
  always_ff @(posedge clk or negedge rst_n) begin
    if (!rst_n) q <= 8'h00;
    else        q <= din;
  end
  assign src_out = q;
endmodule

module ls_top (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       dvfs_hi,
  input  logic       ls_pwr_en,
  input  logic [7:0] din,
  output logic [7:0] dout
);
  logic [7:0] bus_x;
  src_blk u_src (.clk(clk), .rst_n(rst_n), .din(din), .src_out(bus_x));
  assign dout = bus_x;
endmodule
"#;

    // Helper for static two-voltage domains (`v_src` -> `v_dst`).
    // Explicit `-no_shift` on `PD_SRC` inputs isolates verification to the `u_src/src_out` output crossing.
    let make_static_upf = |v_src: &str, v_dst: &str, ls_stmt: &str| -> String {
        format!(
            r#"
upf_version 3.1
set_design_top ls_top

create_supply_net VDD_SRC
create_supply_net VDD_DST
create_supply_net VSS

create_supply_set SS_SRC -function {{power VDD_SRC}} -function {{ground VSS}}
create_supply_set SS_DST -function {{power VDD_DST}} -function {{ground VSS}}

create_power_domain PD_DST -include_scope    -supply {{primary SS_DST}}
create_power_domain PD_SRC -elements {{u_src}} -supply {{primary SS_SRC}}

add_power_state SS_SRC \
  -state {{ON -supply_expr {{power == {{FULL_ON {v_src}}} && ground == {{FULL_ON 0.0}}}} -simstate NORMAL}}
add_power_state SS_DST \
  -state {{ON -supply_expr {{power == {{FULL_ON {v_dst}}} && ground == {{FULL_ON 0.0}}}} -simstate NORMAL}}

set_level_shifter LS_IN_WAIVE -domain PD_SRC -applies_to inputs -no_shift
{ls_stmt}
"#
        )
    };

    // 1. High-to-Low (1.10V -> 0.75V): missing -> CEX, wrong dir -> CEX, valid high_to_low -> PROVEN.
    for (tag, ls_stmt, expect_proven) in [
        ("hl_missing", "", false),
        (
            "hl_wrong_dir",
            "set_level_shifter LS_BAD -domain PD_SRC -applies_to outputs -rule low_to_high -location parent",
            false,
        ),
        (
            "hl_valid",
            "set_level_shifter LS_OK -domain PD_SRC -applies_to outputs -rule high_to_low -location parent",
            true,
        ),
    ] {
        let dir = new_temp(tag);
        let Some(mut s) = make_session(&dir, "ls_top.sv", sv_static, "ls_top") else {
            return;
        };
        load_upf_str(&dir, &mut s, "ls.upf", &make_static_upf("1.10", "0.75", ls_stmt));
        check_lp(
            &mut s,
            &CheckLpOpts {
                stage: LpStage::Formal,
                prove_corruption: true,
                ..Default::default()
            },
        )
        .unwrap();
        let p_ls = find_assert(&s, "lp_ls_crossing_");
        let p_cor = find_assert(&s, "lp_corrupt_dout");
        if expect_proven {
            assert!(matches!(p_ls.status, Status::Proven { .. }), "{tag}: {p_ls:#?}");
            assert!(matches!(p_cor.status, Status::Proven { .. }), "{tag}: {p_cor:#?}");
            assert!(!s.lp.violations.iter().any(|v| v.rule_id == "LP_LS_CORRUPTION"));
        } else {
            assert!(matches!(p_ls.status, Status::Cex { .. }), "{tag}: {p_ls:#?}");
            assert!(matches!(p_cor.status, Status::Cex { .. }), "{tag}: {p_cor:#?}");
            assert!(s.lp.violations.iter().any(|v| v.rule_id == "LP_LS_CORRUPTION"));
        }
    }

    // 2. Low-to-High (0.75V -> 1.10V): missing -> CEX, wrong dir -> CEX, valid low_to_high -> PROVEN.
    for (tag, ls_stmt, expect_proven) in [
        ("lh_missing", "", false),
        (
            "lh_wrong_dir",
            "set_level_shifter LS_BAD -domain PD_SRC -applies_to outputs -rule high_to_low -location parent",
            false,
        ),
        (
            "lh_valid",
            "set_level_shifter LS_OK -domain PD_SRC -applies_to outputs -rule low_to_high -location parent",
            true,
        ),
    ] {
        let dir = new_temp(tag);
        let Some(mut s) = make_session(&dir, "ls_top.sv", sv_static, "ls_top") else {
            return;
        };
        load_upf_str(&dir, &mut s, "ls.upf", &make_static_upf("0.75", "1.10", ls_stmt));
        check_lp(
            &mut s,
            &CheckLpOpts {
                stage: LpStage::Formal,
                prove_corruption: true,
                ..Default::default()
            },
        )
        .unwrap();
        let p_ls = find_assert(&s, "lp_ls_crossing_");
        let p_cor = find_assert(&s, "lp_corrupt_dout");
        if expect_proven {
            assert!(matches!(p_ls.status, Status::Proven { .. }), "{tag}: {p_ls:#?}");
            assert!(matches!(p_cor.status, Status::Proven { .. }), "{tag}: {p_cor:#?}");
        } else {
            assert!(matches!(p_ls.status, Status::Cex { .. }), "{tag}: {p_ls:#?}");
            assert!(matches!(p_cor.status, Status::Cex { .. }), "{tag}: {p_cor:#?}");
            assert!(s.lp.violations.iter().any(|v| v.rule_id == "LP_LS_CORRUPTION"));
        }
    }

    // 3. Bidirectional DVFS (`both`): PD_SRC operates at 0.75V (!dvfs_hi) and 1.10V (dvfs_hi),
    //    crossing into PD_DST at 0.90V -> unidirectional rule CEX, `-rule both` PROVEN!
    let make_dvfs_upf = |rule: &str| -> String {
        format!(
            r#"
upf_version 3.1
set_design_top ls_top

create_supply_net VDD_DVFS
create_supply_net VDD_DST
create_supply_net VSS

create_supply_set SS_DVFS -function {{power VDD_DVFS}} -function {{ground VSS}}
create_supply_set SS_DST  -function {{power VDD_DST}}  -function {{ground VSS}}

create_power_domain PD_DST -include_scope    -supply {{primary SS_DST}}
create_power_domain PD_SRC -elements {{u_src}} -supply {{primary SS_DVFS}}

add_power_state SS_DVFS \
  -state {{LO -supply_expr {{power == {{FULL_ON 0.75}} && ground == {{FULL_ON 0.0}}}} -logic_expr {{!dvfs_hi}} -simstate NORMAL}} \
  -state {{HI -supply_expr {{power == {{FULL_ON 1.10}} && ground == {{FULL_ON 0.0}}}} -logic_expr {{dvfs_hi}}  -simstate NORMAL}}
add_power_state SS_DST \
  -state {{NOM -supply_expr {{power == {{FULL_ON 0.90}} && ground == {{FULL_ON 0.0}}}} -simstate NORMAL}}

set_level_shifter LS_IN_WAIVE -domain PD_SRC -applies_to inputs -no_shift
set_level_shifter LS_DVFS -domain PD_SRC -applies_to outputs -rule {rule} -location parent
"#
        )
    };
    for (tag, rule, expect_proven) in [
        ("dvfs_hl_only", "high_to_low", false),
        ("dvfs_lh_only", "low_to_high", false),
        ("dvfs_both", "both", true),
    ] {
        let dir = new_temp(tag);
        let Some(mut s) = make_session(&dir, "ls_top.sv", sv_static, "ls_top") else {
            return;
        };
        load_upf_str(&dir, &mut s, "dvfs.upf", &make_dvfs_upf(rule));
        check_lp(
            &mut s,
            &CheckLpOpts {
                stage: LpStage::Formal,
                prove_corruption: true,
                ..Default::default()
            },
        )
        .unwrap();
        let p_ls = find_assert(&s, "lp_ls_crossing_");
        let p_cor = find_assert(&s, "lp_corrupt_dout");
        if expect_proven {
            assert!(
                matches!(p_ls.status, Status::Proven { .. }),
                "{tag}: {p_ls:#?}"
            );
            assert!(
                matches!(p_cor.status, Status::Proven { .. }),
                "{tag}: {p_cor:#?}"
            );
        } else {
            assert!(
                matches!(p_ls.status, Status::Cex { .. }),
                "{tag}: {p_ls:#?}"
            );
            assert!(
                matches!(p_cor.status, Status::Cex { .. }),
                "{tag}: {p_cor:#?}"
            );
        }
    }

    // 4. Switchable level-shifter supply: OFF during active crossing -> CEX; kept ON -> PROVEN!
    let make_ls_sup_sv = |keep_ls_on: bool| -> String {
        let ls_en_expr = if keep_ls_on { "1'b1" } else { "ls_drop_req" };
        format!(
            r#"
module src_blk (
  input  logic       clk,
  input  logic       rst_n,
  input  logic [7:0] din,
  output logic [7:0] src_out
);
  logic [7:0] q;
  always_ff @(posedge clk or negedge rst_n) if (!rst_n) q <= 8'h00; else q <= din;
  assign src_out = q;
endmodule

module ls_sup_top (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       ls_drop_req,
  input  logic [7:0] din,
  output logic [7:0] dout
);
  logic       ls_pwr_en;
  logic [7:0] bus_x;

  always_ff @(posedge clk or negedge rst_n) begin
    if (!rst_n) ls_pwr_en <= 1'b1;
    else        ls_pwr_en <= {ls_en_expr};
  end

  src_blk u_src (.clk(clk), .rst_n(rst_n), .din(din), .src_out(bus_x));
  assign dout = bus_x;
endmodule
"#
        )
    };
    let ls_sup_upf = r#"
upf_version 3.1
set_design_top ls_sup_top

create_supply_net VDD_LO
create_supply_net VDD_HI
create_supply_net VDD_LS_SW
create_supply_net VSS

create_supply_set SS_LO    -function {power VDD_LO}    -function {ground VSS}
create_supply_set SS_HI    -function {power VDD_HI}    -function {ground VSS}
create_supply_set SS_LS_SW -function {power VDD_LS_SW} -function {ground VSS}

create_power_domain PD_HI -include_scope    -supply {primary SS_HI}
create_power_domain PD_LO -elements {u_src} -supply {primary SS_LO}

create_power_switch PSW_LS -domain PD_HI \
  -input_supply_port  {in VDD_HI} \
  -output_supply_port {out VDD_LS_SW} \
  -control_port       {ctrl ls_pwr_en} \
  -on_state           {ON  in {ctrl}} \
  -off_state          {OFF {!ctrl}}

add_power_state SS_LO \
  -state {ON  -supply_expr {power == {FULL_ON 0.75} && ground == {FULL_ON 0.0}} -simstate NORMAL}
add_power_state SS_HI \
  -state {ON  -supply_expr {power == {FULL_ON 1.10} && ground == {FULL_ON 0.0}} -simstate NORMAL}
add_power_state SS_LS_SW \
  -state {ON  -supply_expr {power == {FULL_ON 1.10} && ground == {FULL_ON 0.0}} -logic_expr {ls_pwr_en}  -simstate NORMAL} \
  -state {OFF -supply_expr {power == {OFF}          && ground == {FULL_ON 0.0}} -logic_expr {!ls_pwr_en} -simstate CORRUPT}

set_level_shifter LS_IN_WAIVE -domain PD_LO -applies_to inputs -no_shift
set_level_shifter LS_SW -domain PD_LO -applies_to outputs \
  -rule low_to_high \
  -input_supply_set SS_LO \
  -output_supply_set SS_HI \
  -internal_supply_set SS_LS_SW \
  -location parent
"#;
    for (tag, keep_on) in [("ls_sup_off_cex", false), ("ls_sup_on_proven", true)] {
        let dir = new_temp(tag);
        let Some(mut s) = make_session(
            &dir,
            "ls_sup_top.sv",
            &make_ls_sup_sv(keep_on),
            "ls_sup_top",
        ) else {
            return;
        };
        load_upf_str(&dir, &mut s, "ls_sup.upf", ls_sup_upf);
        check_lp(
            &mut s,
            &CheckLpOpts {
                stage: LpStage::Formal,
                prove_corruption: true,
                ..Default::default()
            },
        )
        .unwrap();
        let p_ls = find_assert(&s, "lp_ls_crossing_");
        let p_cor = find_assert(&s, "lp_corrupt_dout");
        if keep_on {
            assert!(
                matches!(p_ls.status, Status::Proven { .. }),
                "{tag}: {p_ls:#?}"
            );
            assert!(
                matches!(p_cor.status, Status::Proven { .. }),
                "{tag}: {p_cor:#?}"
            );
        } else {
            assert!(
                matches!(p_ls.status, Status::Cex { .. }),
                "{tag}: {p_ls:#?}"
            );
            assert!(
                matches!(p_cor.status, Status::Cex { .. }),
                "{tag}: {p_cor:#?}"
            );
            assert!(s
                .lp
                .violations
                .iter()
                .any(|v| v.rule_id == "LP_LS_CORRUPTION"));
        }
    }
}
