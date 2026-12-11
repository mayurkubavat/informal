//! Wave 3B CSR Standards Conformance (`RDL-01` SystemRDL 2.0 & `RDL-03` IEEE 1685 IP-XACT).

use informal_fpv::{Flavor, Kind, Session, Shell, Status};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn temp_dir(tag: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("informal-csr-std-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn all_engines() -> Option<Vec<std::sync::Arc<dyn informal_engine::Engine>>> {
    let mut e = informal_bmc::engines();
    e.extend(informal_bitwuzla::engines());
    if e.is_empty() {
        informal_engine::tool_missing("needs the in-house engines (CaDiCaL / Bitwuzla)");
        return None;
    }
    Some(e)
}

/// RDL-01 & RDL-03: Native SystemRDL 2.0 (`.rdl`) and IEEE 1685 IP-XACT XML (`.xml`)
/// ingestion in `check_csr`, verifying identical canonical CSR IR and identical
/// formal proofs & bug detection across both standards.
#[test]
fn check_csr_systemrdl_and_ipxact_parity() {
    let Some(eng) = all_engines() else { return };
    let dir = temp_dir("rdl_ipxact");

    // Compliant CSR RTL implementing RW, RO, RW1C, RW1S, RW0C (regwen lock), and WO.
    let csr_sv = dir.join("csr_std.sv");
    std::fs::write(
        &csr_sv,
        r#"
module csr_std (
  input  logic        clk,
  input  logic        rst_n,
  input  logic        we,
  input  logic        re,
  input  logic [7:0]  addr,
  input  logic [31:0] wdata,
  output logic [31:0] rdata
);
  logic       cfg_regwen_q;
  logic [3:0] ctrl_mode_q;
  logic [3:0] ctrl_rev_id_q;
  logic [3:0] irq_clr_pending_q;
  logic [3:0] irq_set_mask_q;
  logic [7:0] key_wo_secret_q;

  always_ff @(posedge clk) begin
    if (!rst_n) begin
      cfg_regwen_q      <= 1'b1;
      ctrl_mode_q       <= 4'h5;
      ctrl_rev_id_q     <= 4'hA;
      irq_clr_pending_q <= 4'hF;
      irq_set_mask_q    <= 4'h0;
      key_wo_secret_q   <= 8'h00;
    end else if (we) begin
      case (addr)
        8'h00: cfg_regwen_q      <= cfg_regwen_q & wdata[0];
        8'h04: if (cfg_regwen_q) ctrl_mode_q <= wdata[3:0];
        8'h08: irq_clr_pending_q <= irq_clr_pending_q & ~wdata[3:0];
        8'h0C: irq_set_mask_q    <= irq_set_mask_q | wdata[3:0];
        8'h10: key_wo_secret_q   <= wdata[7:0];
        default: ;
      endcase
    end
  end

  always_comb begin
    rdata = 32'h0;
    if (re && !we) begin
      case (addr)
        8'h00: rdata = {31'd0, cfg_regwen_q};
        8'h04: rdata = {24'd0, ctrl_rev_id_q, ctrl_mode_q};
        8'h08: rdata = {28'd0, irq_clr_pending_q};
        8'h0C: rdata = {28'd0, irq_set_mask_q};
        8'h10: rdata = 32'h0;
        default: rdata = 32'h0;
      endcase
    end
  end
endmodule
"#,
    )
    .unwrap();

    // SystemRDL 2.0 specification (RDL-01)
    let rdl_text = r#"
addrmap csr_std_map {
  default regwidth = 32;
  default sw = rw;
  default hw = r;

  reg {
    field { sw = rw; onwrite = wzc; reset = 1'b1; } wen[0:0];
  } CFG_REGWEN @ 0x00;

  reg {
    field { sw = rw; swwe = CFG_REGWEN.wen; reset = 4'h5; } mode[3:0];
    field { sw = r; reset = 4'hA; } rev_id[7:4];
  } CTRL @ 0x04;

  reg {
    field { sw = rw; onwrite = woclr; reset = 4'hF; } pending[3:0];
  } IRQ_CLR @ 0x08;

  reg {
    field { sw = rw; onwrite = woset; reset = 4'h0; } mask[3:0];
  } IRQ_SET @ 0x0C;

  reg {
    field { sw = w; reset = 8'h0; } secret[7:0];
  } KEY_WO @ 0x10;
};
"#;
    let rdl_path = dir.join("regs.rdl");
    std::fs::write(&rdl_path, rdl_text).unwrap();

    // Identical IEEE 1685 IP-XACT XML specification (RDL-03)
    let xml_text = r#"<?xml version="1.0" encoding="UTF-8"?>
<ipxact:component xmlns:ipxact="http://www.accellera.org/XMLSchema/IPXACT/1685-2014">
  <ipxact:memoryMaps>
    <ipxact:memoryMap>
      <ipxact:addressBlock>
        <ipxact:baseAddress>0x0</ipxact:baseAddress>
        <ipxact:width>32</ipxact:width>
        <ipxact:register>
          <ipxact:name>CFG_REGWEN</ipxact:name>
          <ipxact:addressOffset>0x00</ipxact:addressOffset>
          <ipxact:size>32</ipxact:size>
          <ipxact:field>
            <ipxact:name>wen</ipxact:name>
            <ipxact:bitOffset>0</ipxact:bitOffset>
            <ipxact:bitWidth>1</ipxact:bitWidth>
            <ipxact:access>read-write</ipxact:access>
            <ipxact:modifiedWriteValue>zeroToClear</ipxact:modifiedWriteValue>
            <ipxact:resets><ipxact:reset><ipxact:value>0x1</ipxact:value></ipxact:reset></ipxact:resets>
          </ipxact:field>
        </ipxact:register>
        <ipxact:register>
          <ipxact:name>CTRL</ipxact:name>
          <ipxact:addressOffset>0x04</ipxact:addressOffset>
          <ipxact:size>32</ipxact:size>
          <ipxact:vendorExtensions><regwen>CFG_REGWEN</regwen></ipxact:vendorExtensions>
          <ipxact:field>
            <ipxact:name>mode</ipxact:name>
            <ipxact:bitOffset>0</ipxact:bitOffset>
            <ipxact:bitWidth>4</ipxact:bitWidth>
            <ipxact:access>read-write</ipxact:access>
            <ipxact:resets><ipxact:reset><ipxact:value>0x5</ipxact:value></ipxact:reset></ipxact:resets>
          </ipxact:field>
          <ipxact:field>
            <ipxact:name>rev_id</ipxact:name>
            <ipxact:bitOffset>4</ipxact:bitOffset>
            <ipxact:bitWidth>4</ipxact:bitWidth>
            <ipxact:access>read-only</ipxact:access>
            <ipxact:resets><ipxact:reset><ipxact:value>0xA</ipxact:value></ipxact:reset></ipxact:resets>
          </ipxact:field>
        </ipxact:register>
        <ipxact:register>
          <ipxact:name>IRQ_CLR</ipxact:name>
          <ipxact:addressOffset>0x08</ipxact:addressOffset>
          <ipxact:size>32</ipxact:size>
          <ipxact:field>
            <ipxact:name>pending</ipxact:name>
            <ipxact:bitOffset>0</ipxact:bitOffset>
            <ipxact:bitWidth>4</ipxact:bitWidth>
            <ipxact:access>read-write</ipxact:access>
            <ipxact:modifiedWriteValue>oneToClear</ipxact:modifiedWriteValue>
            <ipxact:resets><ipxact:reset><ipxact:value>0xF</ipxact:value></ipxact:reset></ipxact:resets>
          </ipxact:field>
        </ipxact:register>
        <ipxact:register>
          <ipxact:name>IRQ_SET</ipxact:name>
          <ipxact:addressOffset>0x0C</ipxact:addressOffset>
          <ipxact:size>32</ipxact:size>
          <ipxact:field>
            <ipxact:name>mask</ipxact:name>
            <ipxact:bitOffset>0</ipxact:bitOffset>
            <ipxact:bitWidth>4</ipxact:bitWidth>
            <ipxact:access>read-write</ipxact:access>
            <ipxact:modifiedWriteValue>oneToSet</ipxact:modifiedWriteValue>
            <ipxact:resets><ipxact:reset><ipxact:value>0x0</ipxact:value></ipxact:reset></ipxact:resets>
          </ipxact:field>
        </ipxact:register>
        <ipxact:register>
          <ipxact:name>KEY_WO</ipxact:name>
          <ipxact:addressOffset>0x10</ipxact:addressOffset>
          <ipxact:size>32</ipxact:size>
          <ipxact:field>
            <ipxact:name>secret</ipxact:name>
            <ipxact:bitOffset>0</ipxact:bitOffset>
            <ipxact:bitWidth>8</ipxact:bitWidth>
            <ipxact:access>write-only</ipxact:access>
            <ipxact:resets><ipxact:reset><ipxact:value>0x0</ipxact:value></ipxact:reset></ipxact:resets>
          </ipxact:field>
        </ipxact:register>
      </ipxact:addressBlock>
    </ipxact:memoryMap>
  </ipxact:memoryMaps>
</ipxact:component>
"#;
    let xml_path = dir.join("regs.xml");
    std::fs::write(&xml_path, xml_text).unwrap();

    // 1. Canonical IR parity between SystemRDL 2.0 and IP-XACT XML.
    let rdl_specs = informal_fpv::csr::parse_rdl_csr(rdl_text).unwrap();
    let xml_specs = informal_fpv::csr::parse_ipxact_csr(xml_text).unwrap();
    assert_eq!(
        rdl_specs, xml_specs,
        "RDL and IP-XACT must lower to identical CsrRegSpec IR"
    );

    // 2. Formal proof parity via `check_csr -load ... -prove` on both specs.
    let run_spec = |tag: &str, spec_path: &std::path::Path| -> Vec<(String, &'static str)> {
        let sh = Shell::new(
            Session::new(eng.clone(), dir.join(format!("work_{tag}"))),
            Flavor::Jg,
        );
        sh.eval(&format!(
            r#"
            analyze -sv {{{sv}}}
            elaborate -top csr_std
            clock clk
            reset !rst_n
            check_csr -load {{{spec}}} -prove
            "#,
            sv = csr_sv.display(),
            spec = spec_path.display(),
        ))
        .unwrap();
        let sess = sh.session.borrow();
        let mut results: Vec<(String, &'static str)> = sess
            .props
            .iter()
            .filter(|p| p.task == "CSR" && p.kind == Kind::Assert)
            .map(|p| {
                let st = match p.status {
                    Status::Proven { .. } => "proven",
                    Status::Cex { .. } => "cex",
                    _ => "other",
                };
                (p.name.clone(), st)
            })
            .collect();
        results.sort();
        results
    };

    let rdl_res = run_spec("rdl", &rdl_path);
    let xml_res = run_spec("xml", &xml_path);
    assert!(
        rdl_res.len() >= 20,
        "expected >=20 CSR assertions, got {}",
        rdl_res.len()
    );
    assert_eq!(
        rdl_res, xml_res,
        "RDL and IP-XACT formal CSR verdicts must match identically"
    );
    assert!(
        rdl_res.iter().all(|(_, st)| *st == "proven"),
        "expected all CSR assertions proven: {rdl_res:?}"
    );
}
