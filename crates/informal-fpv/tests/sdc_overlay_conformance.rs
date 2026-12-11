//! Wave 3B Auxiliary Standards Conformance Suite:
//! - `SDC-01`: Native SDC 2.1 ingestion (`create_clock`, `create_generated_clock`,
//!   `set_clock_groups`, `set_input_delay`, `set_output_delay`, `set_false_path`,
//!   `set_multicycle_path`, `set_case_analysis`)
//! - `SDC-02`: Multi-mode (`func` / `scan` / `mbist`) clock & case-analysis overlays
//!   driving formal clock ratios and mode-scoped proofs
//! - `OVL-01`: DesignGraph (`design_graph/1`) multi-domain overlay ingestion,
//!   cross-domain links (RTL + CSR/RDL + UPF + SDC), and SHA-256 provenance reporting

use informal_fpv::sdc::ClockGroupKind;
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
    let p = std::env::temp_dir().join(format!("informal_sdc_ovl_{tag}_{}_{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    TempDir(p)
}

fn status_of(sh: &Shell, name: &str) -> Status {
    sh.session
        .borrow()
        .props
        .iter()
        .find(|p| p.name == name)
        .unwrap_or_else(|| panic!("property `{name}` not found"))
        .status
        .clone()
}

/// SDC-01 & SDC-02: Native SDC 2.1 parsing + multi-mode `func`/`scan`/`mbist`
/// formal clock ratio & case-analysis switching.
#[test]
fn sdc_01_02_native_and_multimode_overlays() {
    let eng = informal_bmc::engines();
    if eng.is_empty() {
        informal_engine::tool_missing("needs CaDiCaL");
        return;
    }
    let dir = new_temp("sdc_modes");

    let sv_path = dir.0.join("mode_dut.sv");
    std::fs::write(
        &sv_path,
        r#"
module mode_dut (
  input  logic       clk,
  input  logic       clk2,
  input  logic       rst,
  input  logic       scan_en,
  input  logic       mbist_en,
  input  logic [3:0] din,
  output logic [3:0] dout,
  output logic [3:0] f_cnt,
  output logic [3:0] s_cnt
);
  always_ff @(posedge clk) begin
    if (rst) begin
      f_cnt <= 4'd0;
      dout  <= 4'd0;
    end else begin
      f_cnt <= f_cnt + 4'd1;
      dout  <= scan_en ? 4'hA : (mbist_en ? 4'h5 : din);
    end
  end
  always_ff @(posedge clk2) begin
    if (rst) s_cnt <= 4'd0;
    else     s_cnt <= s_cnt + 4'd1;
  end
endmodule
"#,
    )
    .unwrap();

    // Functional mode SDC: clk=10ns, clk2=20ns (2:1 ratio), generated clock, clock groups,
    // I/O delays, false path, multicycle path, scan_en=0, mbist_en=0.
    let func_sdc = dir.0.join("func.sdc");
    std::fs::write(
        &func_sdc,
        r#"
# Functional mode SDC 2.1
create_clock -name clk_fast -period 10.0 -waveform {0.0 5.0} [get_ports clk]
create_clock -name clk_slow -period 20.0 [get_ports clk2]
create_generated_clock -name clk_div4 -source [get_ports clk] -master_clock clk_fast -divide_by 4 [get_pins u_div/q]
set_clock_groups -asynchronous -group [get_clocks clk_fast] -group [get_clocks clk_slow]
set_input_delay -clock clk_fast -max 2.5 [get_ports din]
set_output_delay -clock clk_fast -max 1.5 [get_ports dout]
set_false_path -from [get_ports rst] -to [all_outputs]
set_multicycle_path -setup 2 -from [get_clocks clk_fast] -to [get_clocks clk_slow]
set_case_analysis 0 [get_ports scan_en]
set_case_analysis 0 [get_ports mbist_en]
"#,
    )
    .unwrap();

    // Scan mode SDC: clk & clk2 same period (1:1), scan_en=1, mbist_en=0.
    let scan_sdc = dir.0.join("scan.sdc");
    std::fs::write(
        &scan_sdc,
        r#"
create_clock -name clk_scan -period 40.0 [get_ports clk]
create_clock -name clk2_scan -period 40.0 [get_ports clk2]
set_clock_groups -logically_exclusive -group {clk_scan} -group {clk2_scan}
set_case_analysis 1 [get_ports scan_en]
set_case_analysis 0 [get_ports mbist_en]
"#,
    )
    .unwrap();

    // MBIST mode SDC: mbist_en=1, scan_en=0.
    let mbist_sdc = dir.0.join("mbist.sdc");
    std::fs::write(
        &mbist_sdc,
        r#"
create_clock -name clk_mbist -period 20.0 [get_ports clk]
create_clock -name clk2_mbist -period 20.0 [get_ports clk2]
set_case_analysis 0 [get_ports scan_en]
set_case_analysis 1 [get_ports mbist_en]
"#,
    )
    .unwrap();

    let sh = Shell::new(Session::new(eng, dir.0.join("work")), Flavor::Jg);
    sh.eval(&format!(
        r#"
        analyze -sv {{{sv}}}
        elaborate -top mode_dut
        reset -expression {{rst}}
        read_sdc -mode func -apply {{{func}}}
        read_sdc -mode scan {{{scan}}}
        load_sdc -mode mbist {{{mbist}}}
        "#,
        sv = sv_path.display(),
        func = func_sdc.display(),
        scan = scan_sdc.display(),
        mbist = mbist_sdc.display(),
    ))
    .unwrap();

    // Verify all SDC 2.1 constructs parsed in `func` mode.
    {
        let sess = sh.session.borrow();
        let fc = sess.sdc.mode_constraints("func").expect("func mode");
        assert_eq!(fc.clocks.len(), 2);
        assert_eq!(fc.generated_clocks.len(), 1);
        assert_eq!(fc.generated_clocks[0].divide_by, Some(4));
        assert_eq!(fc.clock_groups.len(), 1);
        assert_eq!(fc.io_delays.len(), 2);
        assert_eq!(fc.exceptions.len(), 2);
        assert_eq!(fc.case_analyses.len(), 2);
        let cdc_pairs = sess.sdc.cdc_clock_pairs("func");
        assert_eq!(
            cdc_pairs,
            vec![(
                "clk_fast".to_string(),
                "clk_slow".to_string(),
                ClockGroupKind::Asynchronous
            )]
        );
    }

    // 1. Activate `func` mode: clk2 has factor=2, scan_en==0, mbist_en==0 -> dout follows din!
    sh.eval("set_sdc_mode func -apply").unwrap();
    {
        let sess = sh.session.borrow();
        let clk2 = sess
            .clocks
            .iter()
            .find(|c| c.signal == "clk2")
            .expect("clk2 clock");
        assert_eq!(clk2.factor, 2, "func mode clk2 must have period factor 2");
    }
    sh.eval("assert -name a_func_data {1'b1 |=> dout == $past(din)}")
        .unwrap();
    sh.eval("assert -name a_scan_const {1'b1 |=> dout == 4'hA}")
        .unwrap();
    sh.eval("assert -name a_mbist_const {1'b1 |=> dout == 4'h5}")
        .unwrap();
    sh.eval("prove -all").unwrap();
    assert!(matches!(
        status_of(&sh, "a_func_data"),
        Status::Proven { .. }
    ));
    assert!(matches!(status_of(&sh, "a_scan_const"), Status::Cex { .. }));
    assert!(matches!(
        status_of(&sh, "a_mbist_const"),
        Status::Cex { .. }
    ));

    // 2. Switch to `scan` mode: clk2 factor becomes 1, scan_en==1 -> dout == 4'hA proves!
    sh.eval("set_sdc_mode scan -apply").unwrap();
    {
        let sess = sh.session.borrow();
        let clk2 = sess
            .clocks
            .iter()
            .find(|c| c.signal == "clk2")
            .expect("clk2 clock");
        assert_eq!(clk2.factor, 1, "scan mode clk2 must have period factor 1");
    }
    sh.eval("prove -all").unwrap();
    assert!(matches!(
        status_of(&sh, "a_scan_const"),
        Status::Proven { .. }
    ));
    assert!(matches!(status_of(&sh, "a_func_data"), Status::Cex { .. }));

    // 3. Switch to `mbist` mode: mbist_en==1 -> dout == 4'h5 proves!
    sh.eval("set_sdc_mode mbist -apply").unwrap();
    sh.eval("prove -all").unwrap();
    assert!(matches!(
        status_of(&sh, "a_mbist_const"),
        Status::Proven { .. }
    ));
    assert!(matches!(status_of(&sh, "a_scan_const"), Status::Cex { .. }));

    // Verify JSON report includes all 3 modes.
    let sdc_json: serde_json::Value =
        serde_json::from_str(&sh.eval("report_sdc -json").unwrap()).unwrap();
    assert_eq!(sdc_json["active_mode"], "mbist");
    assert!(sdc_json["modes"]["func"].is_object());
    assert!(sdc_json["modes"]["scan"].is_object());
    assert!(sdc_json["modes"]["mbist"].is_object());
}

/// OVL-01: DesignGraph (`design_graph/1`) multi-domain overlay ingestion &
/// SHA-256 provenance unifying RTL + CSR/RDL + UPF + SDC.
#[test]
fn ovl_01_design_graph_multidomain_overlay_and_provenance() {
    let dir = new_temp("design_graph");

    let sv_path = dir.0.join("soc_ovl.sv");
    std::fs::write(
        &sv_path,
        r#"
module core_leaf (
  input  logic       clk,
  input  logic       rst_n,
  input  logic [3:0] d,
  output logic [3:0] q
);
  always_ff @(posedge clk) if (!rst_n) q <= 4'd0; else q <= d;
endmodule

module soc_ovl (
  input  logic        clk,
  input  logic        rst_n,
  input  logic        pwr_en,
  input  logic        we,
  input  logic        re,
  input  logic [7:0]  addr,
  input  logic [31:0] wdata,
  output logic [31:0] rdata,
  output logic [3:0]  core_q
);
  logic [3:0] ctrl_mode_q;
  always_ff @(posedge clk) begin
    if (!rst_n) ctrl_mode_q <= 4'h5;
    else if (we && addr == 8'h00) ctrl_mode_q <= wdata[3:0];
  end
  assign rdata = (re && !we && addr == 8'h00) ? {28'd0, ctrl_mode_q} : 32'd0;
  core_leaf u_core (.clk(clk), .rst_n(rst_n), .d(ctrl_mode_q), .q(core_q));
endmodule
"#,
    )
    .unwrap();

    let rdl_path = dir.0.join("soc.rdl");
    std::fs::write(
        &rdl_path,
        r#"
addrmap soc_regs {
  reg {
    field { sw = rw; reset = 4'h5; } mode[3:0];
  } CTRL @ 0x00;
};
"#,
    )
    .unwrap();

    let upf_path = dir.0.join("soc.upf");
    std::fs::write(
        &upf_path,
        r#"
upf_version 3.1
create_supply_net VDD
create_supply_net VDD_CORE
create_supply_net VSS
create_supply_set SS_AON  -function {power VDD}      -function {ground VSS}
create_supply_set SS_CORE -function {power VDD_CORE} -function {ground VSS}
create_power_domain PD_TOP  -include_scope -supply {primary SS_AON}
create_power_domain PD_CORE -elements {u_core} -supply {primary SS_CORE}
create_power_switch SW_CORE \
  -domain PD_CORE \
  -input_supply_port {in VDD} \
  -output_supply_port {out VDD_CORE} \
  -control_port {ctrl pwr_en} \
  -on_state {ON in {ctrl}} \
  -off_state {OFF {!ctrl}}
add_power_state SS_AON  -state {ON  -supply_expr {power == {FULL_ON 0.9} && ground == {FULL_ON 0.0}} -simstate NORMAL}
add_power_state SS_CORE -state {ON  -supply_expr {power == {FULL_ON 0.9} && ground == {FULL_ON 0.0}} -simstate NORMAL} \
                        -state {OFF -supply_expr {power == {OFF} && ground == {FULL_ON 0.0}} -simstate CORRUPT}
"#,
    )
    .unwrap();

    let sdc_path = dir.0.join("soc_func.sdc");
    std::fs::write(
        &sdc_path,
        "create_clock -name sys_clk -period 10.0 [get_ports clk]\n",
    )
    .unwrap();

    // DesignGraph multi-domain overlay JSON referencing UPF and SDC provenance artifacts.
    let overlay_path = dir.0.join("design_graph.json");
    std::fs::write(
        &overlay_path,
        serde_json::to_string_pretty(&serde_json::json!({
            "schema": "design_graph/1",
            "design_top": "soc_ovl",
            "provenance": {
                "sources": [
                    { "domain": "upf", "path": "soc.upf", "format": "upf" },
                    { "domain": "sdc", "path": "soc_func.sdc", "format": "sdc", "mode": "func" }
                ]
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let sh = Shell::new(Session::new(Vec::new(), dir.0.join("work")), Flavor::Jg);
    sh.eval(&format!(
        r#"
        analyze -sv {{{sv}}}
        elaborate -top soc_ovl
        clock clk
        reset !rst_n
        check_csr -load {{{rdl}}}
        load_overlay {{{ovl}}}
        check_lp -stage upf
        "#,
        sv = sv_path.display(),
        rdl = rdl_path.display(),
        ovl = overlay_path.display(),
    ))
    .unwrap();

    let rep_raw = sh.eval("report_overlay -json").unwrap();
    let rep: serde_json::Value = serde_json::from_str(&rep_raw).unwrap();
    assert_eq!(rep["schema"], "design_graph/1");
    assert_eq!(rep["design_top"], "soc_ovl");

    // Verify provenance covers all 5 domains (`rtl`, `csr`, `upf`, `sdc`, `overlay`) with SHA-256.
    let sources = rep["provenance"]["sources"].as_array().unwrap();
    for dom in ["rtl", "csr", "upf", "sdc", "overlay"] {
        let entry = sources
            .iter()
            .find(|s| s["domain"] == dom)
            .unwrap_or_else(|| panic!("missing provenance domain `{dom}` in {sources:?}"));
        let sha = entry["sha256"].as_str().unwrap_or("");
        assert_eq!(
            sha.len(),
            64,
            "expected 64-hex SHA-256 for `{dom}`: {entry:?}"
        );
    }

    // Verify unified multi-domain payload.
    assert_eq!(rep["domains"]["csr"].as_array().unwrap().len(), 1);
    assert!(rep["domains"]["upf"]["domains"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d == "PD_CORE"));
    assert!(rep["domains"]["sdc"]["func"]["clocks"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["name"] == "sys_clk"));

    // Verify cross-domain links unify RTL <-> CSR, RTL <-> UPF, and RTL <-> SDC.
    let links = rep["cross_links"].as_array().unwrap();
    assert!(
        links
            .iter()
            .any(|l| l["relation"] == "implements_csr_field" && l["dst_id"] == "CTRL.mode"),
        "missing RTL<->CSR cross-link: {links:?}"
    );
    assert!(
        links
            .iter()
            .any(|l| l["relation"] == "belongs_to_power_domain" && l["dst_id"] == "PD_CORE"),
        "missing RTL<->UPF cross-link: {links:?}"
    );
    assert!(
        links
            .iter()
            .any(|l| l["relation"] == "clocked_by" && l["dst_id"] == "func:sys_clk"),
        "missing RTL<->SDC cross-link: {links:?}"
    );
}
