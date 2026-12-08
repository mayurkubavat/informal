use informal_svlang::{compile, compile_cached, design_from_compiled, Request};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static SEQ: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn temp_dir(tag: &str) -> TempDir {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "informal-svlang-macro-{tag}-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    TempDir(dir)
}

#[test]
fn macro_expanded_assertions_and_rtl_nodes_expose_call_site_and_span() {
    let dir = temp_dir("attr");
    let hdr = dir.0.join("macros.svh");
    let dut = dir.0.join("dut.sv");

    std::fs::write(
        &hdr,
        "\
`define MY_REG(CLK, RST_N, Q, D) \\
  always_ff @(posedge CLK) if (!RST_N) Q <= 4'd0; else Q <= D

`define ASSERT_PROP(LBL, CLK, RST_N, COND) \\
  LBL: assert property (@(posedge CLK) disable iff (!RST_N) COND)

`define ASSERT_UNLABELLED(CLK, RST_N, COND) \\
  assert property (@(posedge CLK) disable iff (!RST_N) COND)

`define ASSERT_IMM(LBL, COND) \\
  LBL: assert #0 (COND)
",
    )
    .unwrap();

    std::fs::write(
        &dut,
        "\
`include \"macros.svh\"
module dut (
    input  logic       clk,
    input  logic       rst_n,
    input  logic [3:0] d,
    output logic [3:0] q
);
  `MY_REG(clk, rst_n, q, d);
  `ASSERT_PROP(a_bound, clk, rst_n, q < 4'd10);
  `ASSERT_UNLABELLED(clk, rst_n, q != 4'd14);
  always_comb begin
    `ASSERT_IMM(a_nz, q != 4'd15);
  end
endmodule
",
    )
    .unwrap();

    let req = Request {
        files: vec![dut.clone()],
        incdirs: vec![dir.0.clone()],
        top: Some("dut".into()),
        ..Default::default()
    };
    let compiled = compile_cached(None, &req).unwrap();
    assert!(compiled.check_ok, "{:?}", compiled.diagnostics);

    let design = design_from_compiled(&compiled, &req);
    assert!(design.ok, "{:?}", design.diagnostics);

    let a_bound = design
        .properties
        .iter()
        .find(|p| p.name == "dut.a_bound")
        .expect("missing dut.a_bound");
    assert_eq!(
        a_bound.text.as_deref(),
        Some("`ASSERT_PROP(a_bound, clk, rst_n, q < 4'd10)")
    );
    let mc = a_bound
        .macro_call
        .as_ref()
        .expect("a_bound should carry macro_call");
    assert_eq!(mc.macro_name, "ASSERT_PROP");
    assert_eq!(mc.line, 9);
    assert_eq!(mc.column, 3);
    assert_eq!(mc.span.start_line, 9);
    assert_eq!(mc.span.start_column, 3);
    assert!(mc.span.end_offset > mc.span.start_offset);
    assert_eq!(
        mc.args.iter().map(|a| a.text.as_str()).collect::<Vec<_>>(),
        ["a_bound", "clk", "rst_n", "q < 4'd10"]
    );
    assert!(
        std::fs::canonicalize(&mc.file).unwrap() == std::fs::canonicalize(&dut).unwrap(),
        "expected call-site file {}, got {}",
        dut.display(),
        mc.file
    );
    let def_file = a_bound.file.as_deref().unwrap();
    assert!(
        std::fs::canonicalize(def_file).unwrap() == std::fs::canonicalize(&dut).unwrap(),
        "expected written argument file {}, got {def_file}",
        dut.display()
    );
    assert!(a_bound.span.is_some());

    // Macro starting with `assert property` in `macros.svh` has its written
    // definition location in `macros.svh` and its call-site in `dut.sv`.
    let a_unlabelled = design
        .properties
        .iter()
        .find(|p| {
            p.macro_call
                .as_ref()
                .is_some_and(|m| m.macro_name == "ASSERT_UNLABELLED")
        })
        .expect("missing ASSERT_UNLABELLED property");
    let ul_def_file = a_unlabelled.file.as_deref().unwrap();
    assert!(
        std::fs::canonicalize(ul_def_file).unwrap() == std::fs::canonicalize(&hdr).unwrap(),
        "expected definition file {}, got {ul_def_file}",
        hdr.display()
    );
    let ul_mc = a_unlabelled.macro_call.as_ref().unwrap();
    assert_eq!(ul_mc.line, 10);
    assert!(std::fs::canonicalize(&ul_mc.file).unwrap() == std::fs::canonicalize(&dut).unwrap());

    let a_nz = design
        .properties
        .iter()
        .find(|p| p.name == "dut.a_nz")
        .expect("missing dut.a_nz");
    let imm_mc = a_nz
        .macro_call
        .as_ref()
        .expect("a_nz should carry macro_call");
    assert_eq!(imm_mc.macro_name, "ASSERT_IMM");
    assert_eq!(imm_mc.line, 12);
    assert_eq!(
        imm_mc
            .args
            .iter()
            .map(|a| a.text.as_str())
            .collect::<Vec<_>>(),
        ["a_nz", "q != 4'd15"]
    );

    // Signal `q` was driven inside `MY_REG(...)`.
    let q_macro = compiled
        .macro_call_for_signal("dut.q")
        .expect("q should resolve MY_REG macro call site");
    assert_eq!(q_macro.macro_name, "MY_REG");
    assert_eq!(q_macro.line, 8);
    assert_eq!(
        q_macro
            .args
            .iter()
            .map(|a| a.text.as_str())
            .collect::<Vec<_>>(),
        ["clk", "rst_n", "q", "d"]
    );

    // Signal declaration `SourceSpan` from CST.
    let q_span = compiled
        .node_span_for_signal("dut.q")
        .expect("q declaration span");
    assert_eq!(q_span.start_line, 6);

    // File window macro scan.
    let calls = compiled.macro_calls_in_file(&dut.to_string_lossy(), 8, 13);
    let names: Vec<&str> = calls.iter().map(|c| c.macro_name.as_str()).collect();
    assert_eq!(
        names,
        ["MY_REG", "ASSERT_PROP", "ASSERT_UNLABELLED", "ASSERT_IMM"]
    );
}

#[test]
fn macro_expanded_semantic_diagnostic_carries_call_site_and_span() {
    let dir = temp_dir("diag");
    let dut = dir.0.join("bad.sv");
    std::fs::write(
        &dut,
        "\
`define BAD_ASSERT(CLK, SIG) \\
  assert property (@(posedge CLK) SIG == 1'b1)

module bad(input logic clk);
  `BAD_ASSERT(clk, missing_sig);
endmodule
",
    )
    .unwrap();

    let design = compile(&Request {
        files: vec![dut],
        top: Some("bad".into()),
        ..Default::default()
    });
    assert!(!design.ok);
    let err = design
        .errors()
        .find(|d| d.macro_call.is_some())
        .expect("expected diagnostic with macro_call");
    let mc = err.macro_call.as_ref().unwrap();
    assert_eq!(mc.macro_name, "BAD_ASSERT");
    assert_eq!(mc.line, 5);
    assert_eq!(
        mc.args.iter().map(|a| a.text.as_str()).collect::<Vec<_>>(),
        ["clk", "missing_sig"]
    );
    assert_eq!(err.span.as_ref(), Some(&mc.span));
}
