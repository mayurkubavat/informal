//! Built-in Formal App starter templates materialized into the active workdir.
//!
//! Invoked when `shell_source` receives a `template:<name>` URI from the
//! welcome pane or app launcher.

use crate::state::tcl_quote;
use std::path::Path;

/// Demo AXI4-Lite master RTL used by the `template:axi4lite` starter.
const AXI4LITE_SV: &str = "module axi_lite_demo (\n\
  input  logic        clk,\n\
  input  logic        rst_n,\n\
  output logic        awvalid,\n\
  input  logic        awready,\n\
  output logic [31:0] awaddr,\n\
  output logic        wvalid,\n\
  input  logic        wready,\n\
  output logic [31:0] wdata,\n\
  output logic [3:0]  wstrb,\n\
  input  logic        bvalid,\n\
  output logic        bready,\n\
  input  logic [1:0]  bresp,\n\
  output logic        arvalid,\n\
  input  logic        arready,\n\
  output logic [31:0] araddr,\n\
  input  logic        rvalid,\n\
  output logic        rready,\n\
  input  logic [31:0] rdata,\n\
  input  logic [1:0]  rresp\n\
);\n\
  assign bready = 1'b1;\n\
  assign rready = 1'b1;\n\
  always_ff @(posedge clk or negedge rst_n) begin\n\
    if (!rst_n) begin\n\
      awvalid <= 1'b0;\n\
      awaddr  <= 32'h0;\n\
      wvalid  <= 1'b0;\n\
      wdata   <= 32'h0;\n\
      wstrb   <= 4'hf;\n\
      arvalid <= 1'b0;\n\
      araddr  <= 32'h0;\n\
    end else begin\n\
      if (!awvalid) begin\n\
        awvalid <= 1'b1;\n\
        awaddr  <= awaddr + 32'h4;\n\
      end else if (awready) begin\n\
        awvalid <= 1'b0;\n\
      end\n\
      if (!wvalid) begin\n\
        wvalid <= 1'b1;\n\
        wdata  <= wdata + 32'h1;\n\
        wstrb  <= 4'hf;\n\
      end else if (wready) begin\n\
        wvalid <= 1'b0;\n\
      end\n\
      if (!arvalid) begin\n\
        arvalid <= 1'b1;\n\
        araddr  <= araddr + 32'h4;\n\
      end else if (arready) begin\n\
        arvalid <= 1'b0;\n\
      end\n\
    end\n\
  end\n\
endmodule\n";

/// Demo CSR block RTL used by the `template:csr` starter.
const CSR_SV: &str = "module csr_demo (\n\
  input  logic        clk,\n\
  input  logic        rst_n,\n\
  input  logic        wr_en,\n\
  input  logic [7:0]  addr,\n\
  input  logic [31:0] wr_data,\n\
  output logic [31:0] ctrl_q,\n\
  output logic [31:0] status_q\n\
);\n\
  assign status_q = 32'h0000_00a5;\n\
  always_ff @(posedge clk or negedge rst_n)\n\
    if (!rst_n) ctrl_q <= 32'h0;\n\
    else if (wr_en && addr == 8'h00) ctrl_q <= wr_data;\n\
endmodule\n";

/// Register map CSV companion for `template:csr`.
const CSR_CSV: &str = "name,offset,access,reset,field_signal,bus_write,bus_addr,bus_wdata\n\
ctrl,0x00,RW,0x0,ctrl_q,wr_en,addr,wr_data\n\
status,0x04,RO,0xa5,status_q,wr_en,addr,wr_data\n";

/// Materialize template files under `<workdir>/templates` and return the Tcl
/// setup script to evaluate on the shell worker.
pub(crate) fn prepare_template_script(workdir: &Path, tpl: &str) -> Result<String, String> {
    match tpl {
        "axi4lite" => {
            let dir = workdir.join("templates");
            std::fs::create_dir_all(&dir)
                .map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
            let sv = dir.join("axi_lite_demo.sv");
            std::fs::write(&sv, AXI4LITE_SV)
                .map_err(|e| format!("failed to write {}: {e}", sv.display()))?;
            let sv_q = tcl_quote(&sv.to_string_lossy());
            Ok(format!(
                "clear -all; analyze -sv12 {sv_q}; elaborate -top axi_lite_demo; clock clk; reset -expression {{!rst_n}}; check_protocol -create -protocol axi4lite -role master; task -set Protocol"
            ))
        }
        "csr" => {
            let dir = workdir.join("templates");
            std::fs::create_dir_all(&dir)
                .map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
            let sv = dir.join("csr_demo.sv");
            let csv = dir.join("csr_demo.csv");
            std::fs::write(&sv, CSR_SV)
                .map_err(|e| format!("failed to write {}: {e}", sv.display()))?;
            std::fs::write(&csv, CSR_CSV)
                .map_err(|e| format!("failed to write {}: {e}", csv.display()))?;
            let sv_q = tcl_quote(&sv.to_string_lossy());
            let csv_q = tcl_quote(&csv.to_string_lossy());
            Ok(format!(
                "clear -all; analyze -sv12 {sv_q}; elaborate -top csr_demo; clock clk; reset -expression {{!rst_n}}; check_csr -load {csv_q}; task -set CSR"
            ))
        }
        _ => Ok(format!("source {}", tcl_quote(tpl))),
    }
}
