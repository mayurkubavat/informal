//! Wave 3B UPF 3.1 Conformance Suite:
//! - `UPF-08`: `sim_corruption_control` (domain/element enable/disable + precedence + lint)
//! - `UPF-09`: `set_inrush_limit` staggered power-switch ramp & inrush current verification

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use informal_fpv::lp::{check_lp, load_upf, CheckLpOpts, LpStage};
use informal_fpv::session::{Clock, Kind, Session, Status};

static SEQ: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn new_temp(tag: &str) -> TempDir {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let p = std::env::temp_dir().join(format!("informal_upf31_{tag}_{}_{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    TempDir(p)
}

fn make_session(dir: &TempDir, sv_name: &str, sv: &str, top: &str) -> Option<Session> {
    let eng = informal_bmc::engines();
    if eng.is_empty() {
        informal_engine::tool_missing("needs CaDiCaL");
        return None;
    }
    let sv_path = dir.0.join(sv_name);
    std::fs::write(&sv_path, sv).unwrap();
    let mut s = Session::new(eng, dir.0.join("work"));
    s.design.files.push(sv_path);
    s.elaborate(Some(top.to_string())).expect("elaborate");
    s.clocks.push(Clock {
        signal: "clk".into(),
        edge: "posedge",
        factor: 1,
        phase: 0,
    });
    s.reset = Some("!rst_n".into());
    Some(s)
}

/// UPF-08: `sim_corruption_control` suppresses corruption per domain/element,
/// respects last-directive precedence, and flags unresolved domains in Stage 1.
#[test]
fn upf_08_sim_corruption_control() {
    let sv = r#"
module sw_blk (
  input  logic       clk,
  input  logic       rst_n,
  input  logic [3:0] din,
  output logic [3:0] dout
);
  logic [3:0] data_q;
  always_ff @(posedge clk) begin
    if (!rst_n) data_q <= 4'd0;
    else        data_q <= din;
  end
  assign dout = data_q;
endmodule

module corr_top (
  input  logic       clk,
  input  logic       rst_n,
  input  logic       pwr_en,
  input  logic [3:0] din,
  output logic [3:0] y
);
  logic [3:0] blk_out;
  sw_blk u_sw (.clk(clk), .rst_n(rst_n), .din(din), .dout(blk_out));
  assign y = blk_out;
endmodule
"#;

    let base_upf = r#"
upf_version 3.1
create_supply_net VDD
create_supply_net VDD_SW
create_supply_net VSS
create_supply_set SS_AON -function {power VDD} -function {ground VSS}
create_supply_set SS_SW  -function {power VDD_SW} -function {ground VSS}

create_power_domain PD_TOP -include_scope -supply {primary SS_AON}
create_power_domain PD_SW  -elements {u_sw} -supply {primary SS_SW}

create_power_switch SW_CORE \
  -domain PD_SW \
  -input_supply_port {in VDD} \
  -output_supply_port {out VDD_SW} \
  -control_port {ctrl pwr_en} \
  -on_state {ON in {ctrl}} \
  -off_state {OFF {!ctrl}}

add_power_state SS_AON \
  -state {ON -supply_expr {power == {FULL_ON 0.9} && ground == {FULL_ON 0.0}} -simstate NORMAL}
add_power_state SS_SW \
  -state {ON  -supply_expr {power == {FULL_ON 0.9} && ground == {FULL_ON 0.0}} -simstate NORMAL} \
  -state {OFF -supply_expr {power == {OFF} && ground == {FULL_ON 0.0}} -simstate CORRUPT}
"#;

    // 1. Baseline (corruption enabled by default): unisolated crossing produces CEX.
    {
        let dir = new_temp("upf08_default");
        let Some(mut s) = make_session(&dir, "corr_top.sv", sv, "corr_top") else {
            return;
        };
        let upf = dir.0.join("base.upf");
        std::fs::write(&upf, base_upf).unwrap();
        load_upf(&mut s, &upf, None, None, false).unwrap();
        check_lp(
            &mut s,
            &CheckLpOpts {
                stage: LpStage::Rtl,
                prove_corruption: true,
                ..Default::default()
            },
        )
        .unwrap();
        let p = s
            .props
            .iter()
            .find(|p| p.name.contains("lp_corrupt_y"))
            .expect("lp_corrupt_y");
        assert!(
            matches!(p.status, Status::Cex { .. }),
            "expected CEX without sim_corruption_control: {p:#?}"
        );
    }

    // 2. With `sim_corruption_control disable -domain PD_SW`: corruption suppressed -> Proven!
    {
        let dir = new_temp("upf08_disable");
        let Some(mut s) = make_session(&dir, "corr_top.sv", sv, "corr_top") else {
            return;
        };
        let upf = dir.0.join("disable.upf");
        std::fs::write(
            &upf,
            format!("{base_upf}\nsim_corruption_control disable -domain PD_SW\n"),
        )
        .unwrap();
        load_upf(&mut s, &upf, None, None, false).unwrap();
        check_lp(
            &mut s,
            &CheckLpOpts {
                stage: LpStage::Rtl,
                prove_corruption: true,
                ..Default::default()
            },
        )
        .unwrap();
        let p = s
            .props
            .iter()
            .find(|p| p.name.contains("lp_corrupt_y"))
            .expect("lp_corrupt_y");
        assert!(
            matches!(p.status, Status::Proven { .. }),
            "expected Proven when sim_corruption_control disabled PD_SW: {p:#?}"
        );
        assert!(
            s.lp.violations
                .iter()
                .any(|v| v.rule_id == "UPF_SIM_CORRUPTION_CONTROL"),
            "expected UPF_SIM_CORRUPTION_CONTROL audit note"
        );
    }

    // 3. Precedence override: disable domain then re-enable element -> CEX returns!
    {
        let dir = new_temp("upf08_override");
        let Some(mut s) = make_session(&dir, "corr_top.sv", sv, "corr_top") else {
            return;
        };
        let upf = dir.0.join("override.upf");
        std::fs::write(
            &upf,
            format!(
                "{base_upf}\n\
                 sim_corruption_control disable -domain PD_SW\n\
                 sim_corruption_control enable -elements {{u_sw/data_q}}\n"
            ),
        )
        .unwrap();
        load_upf(&mut s, &upf, None, None, false).unwrap();
        check_lp(
            &mut s,
            &CheckLpOpts {
                stage: LpStage::Rtl,
                prove_corruption: true,
                ..Default::default()
            },
        )
        .unwrap();
        let p = s
            .props
            .iter()
            .find(|p| p.name.contains("lp_corrupt_y"))
            .expect("lp_corrupt_y");
        assert!(
            matches!(p.status, Status::Cex { .. }),
            "expected CEX when element re-enabled corruption: {p:#?}"
        );
    }

    // 4. Unresolved domain reported in Stage 1 (`UPF_UNRESOLVED_TARGET`).
    {
        let dir = new_temp("upf08_bad_dom");
        let Some(mut s) = make_session(&dir, "corr_top.sv", sv, "corr_top") else {
            return;
        };
        let upf = dir.0.join("bad_dom.upf");
        std::fs::write(
            &upf,
            format!("{base_upf}\nsim_corruption_control -disable -domain PD_NO_SUCH\n"),
        )
        .unwrap();
        load_upf(&mut s, &upf, None, None, false).unwrap();
        check_lp(
            &mut s,
            &CheckLpOpts {
                stage: LpStage::Upf,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            s.lp.violations
                .iter()
                .any(|v| v.rule_id == "UPF_UNRESOLVED_TARGET" && v.message.contains("PD_NO_SUCH")),
            "expected UPF_UNRESOLVED_TARGET for PD_NO_SUCH: {:?}",
            s.lp.violations
        );
    }
}

/// UPF-09: Staggered power-switch ramp / inrush current budget verification:
/// simultaneous switch turn-on violates budget (CEX + `LP_INRUSH_BUDGET`),
/// while daisy-chain ack sequencing proves safe (`Proven`).
#[test]
fn upf_09_staggered_inrush_current_limits() {
    let upf_body = r#"
upf_version 3.1
create_supply_net VDD
create_supply_net VDD_A
create_supply_net VDD_B
create_supply_net VSS
create_supply_set SS_AON -function {power VDD}   -function {ground VSS}
create_supply_set SS_A   -function {power VDD_A} -function {ground VSS}
create_supply_set SS_B   -function {power VDD_B} -function {ground VSS}

create_power_domain PD_TOP -include_scope -supply {primary SS_AON}
create_power_domain PD_A   -elements {u_a} -supply {primary SS_A}
create_power_domain PD_B   -elements {u_b} -supply {primary SS_B}

create_power_switch SW_A \
  -domain PD_A \
  -input_supply_port {in VDD} \
  -output_supply_port {out VDD_A} \
  -control_port {ctrl sw_a_en} \
  -ack_port {ack sw_a_ack} \
  -inrush_current 60mA \
  -on_state {ON in {ctrl}} \
  -off_state {OFF {!ctrl}}

create_power_switch SW_B \
  -domain PD_B \
  -input_supply_port {in VDD} \
  -output_supply_port {out VDD_B} \
  -control_port {ctrl sw_b_en} \
  -ack_port {ack sw_b_ack} \
  -inrush_current 60mA \
  -on_state {ON in {ctrl}} \
  -off_state {OFF {!ctrl}}

add_power_state SS_AON \
  -state {ON -supply_expr {power == {FULL_ON 0.9} && ground == {FULL_ON 0.0}} -simstate NORMAL}
add_power_state SS_A \
  -state {ON  -supply_expr {power == {FULL_ON 0.9} && ground == {FULL_ON 0.0}} -simstate NORMAL} \
  -state {OFF -supply_expr {power == {OFF} && ground == {FULL_ON 0.0}} -simstate CORRUPT}
add_power_state SS_B \
  -state {ON  -supply_expr {power == {FULL_ON 0.9} && ground == {FULL_ON 0.0}} -simstate NORMAL} \
  -state {OFF -supply_expr {power == {OFF} && ground == {FULL_ON 0.0}} -simstate CORRUPT}

set_inrush_limit rail_budget -switches {SW_A SW_B} -max_concurrent 1 -max_current 80mA
"#;

    // 1. Buggy simultaneous PMU: asserts sw_a_en and sw_b_en together -> inrush CEX!
    let sv_bug = r#"
module leaf(input logic clk, input logic rst_n, input logic d, output logic q);
  always_ff @(posedge clk) if (!rst_n) q <= 1'b0; else q <= d;
endmodule

module inrush_bug (
  input  logic clk,
  input  logic rst_n,
  input  logic wake,
  output logic qa,
  output logic qb
);
  logic sw_a_en, sw_b_en;
  logic sw_a_ack, sw_b_ack;

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      sw_a_en  <= 1'b0;
      sw_b_en  <= 1'b0;
      sw_a_ack <= 1'b0;
      sw_b_ack <= 1'b0;
    end else begin
      // BUG: enables both switches simultaneously before sw_a_ack settles!
      sw_a_en  <= wake;
      sw_b_en  <= wake;
      sw_a_ack <= sw_a_en;
      sw_b_ack <= sw_b_en;
    end
  end

  leaf u_a (.clk(clk), .rst_n(rst_n), .d(sw_a_ack), .q(qa));
  leaf u_b (.clk(clk), .rst_n(rst_n), .d(sw_b_ack), .q(qb));
endmodule
"#;
    {
        let dir = new_temp("upf09_bug");
        let Some(mut s) = make_session(&dir, "inrush_bug.sv", sv_bug, "inrush_bug") else {
            return;
        };
        let upf = dir.0.join("inrush.upf");
        std::fs::write(&upf, upf_body).unwrap();
        load_upf(&mut s, &upf, None, None, false).unwrap();
        check_lp(
            &mut s,
            &CheckLpOpts {
                stage: LpStage::Formal,
                ..Default::default()
            },
        )
        .unwrap();

        let p_conc = s
            .props
            .iter()
            .find(|p| p.name.contains("lp_inrush_concurrent_rail_budget") && p.kind == Kind::Assert)
            .expect("lp_inrush_concurrent_rail_budget");
        let p_curr = s
            .props
            .iter()
            .find(|p| p.name.contains("lp_inrush_current_rail_budget") && p.kind == Kind::Assert)
            .expect("lp_inrush_current_rail_budget");
        assert!(matches!(p_conc.status, Status::Cex { .. }), "{p_conc:#?}");
        assert!(matches!(p_curr.status, Status::Cex { .. }), "{p_curr:#?}");
        assert!(
            s.lp.violations
                .iter()
                .any(|v| v.rule_id == "LP_INRUSH_BUDGET"),
            "expected LP_INRUSH_BUDGET violation: {:?}",
            s.lp.violations
        );
    }

    // 2. Safe staggered daisy-chain ack PMU: SW_B waits for sw_a_ack -> Proven!
    let sv_safe = r#"
module leaf(input logic clk, input logic rst_n, input logic d, output logic q);
  always_ff @(posedge clk) if (!rst_n) q <= 1'b0; else q <= d;
endmodule

module inrush_safe (
  input  logic clk,
  input  logic rst_n,
  input  logic wake,
  output logic qa,
  output logic qb
);
  logic sw_a_en, sw_b_en;
  logic sw_a_ack, sw_b_ack;

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      sw_a_en  <= 1'b0;
      sw_b_en  <= 1'b0;
      sw_a_ack <= 1'b0;
      sw_b_ack <= 1'b0;
    end else begin
      // Safe staggered ramp: SW_B only turns on once SW_A is ON and acknowledged.
      sw_a_en  <= wake || sw_b_en;
      sw_a_ack <= sw_a_en;
      sw_b_en  <= wake && sw_a_en && sw_a_ack;
      sw_b_ack <= sw_b_en;
    end
  end

  leaf u_a (.clk(clk), .rst_n(rst_n), .d(sw_a_ack), .q(qa));
  leaf u_b (.clk(clk), .rst_n(rst_n), .d(sw_b_ack), .q(qb));
endmodule
"#;
    {
        let dir = new_temp("upf09_safe");
        let Some(mut s) = make_session(&dir, "inrush_safe.sv", sv_safe, "inrush_safe") else {
            return;
        };
        let upf = dir.0.join("inrush.upf");
        std::fs::write(&upf, upf_body).unwrap();
        load_upf(&mut s, &upf, None, None, false).unwrap();
        check_lp(
            &mut s,
            &CheckLpOpts {
                stage: LpStage::Formal,
                ..Default::default()
            },
        )
        .unwrap();

        let p_conc = s
            .props
            .iter()
            .find(|p| p.name.contains("lp_inrush_concurrent_rail_budget") && p.kind == Kind::Assert)
            .expect("lp_inrush_concurrent_rail_budget");
        let p_curr = s
            .props
            .iter()
            .find(|p| p.name.contains("lp_inrush_current_rail_budget") && p.kind == Kind::Assert)
            .expect("lp_inrush_current_rail_budget");
        assert!(
            matches!(p_conc.status, Status::Proven { .. }),
            "{p_conc:#?}"
        );
        assert!(
            matches!(p_curr.status, Status::Proven { .. }),
            "{p_curr:#?}"
        );
        assert!(
            !s.lp
                .violations
                .iter()
                .any(|v| v.rule_id == "LP_INRUSH_BUDGET"),
            "unexpected LP_INRUSH_BUDGET violation: {:?}",
            s.lp.violations
        );
    }
}
