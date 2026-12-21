# Rust Workspace & API Documentation (`v0.3.0`)

InFormal's Rust codebase is organized as a **41-crate main workspace** (`17` EDA/application crates under `crates/` and `24` standalone formal-engine crates under `engines/{core,bit,word,meta}/`), plus the standalone Tauri desktop application crate in `ui/src-tauri/`.

## Workspace Layout (41 Crates)

### Application & EDA Front-End Crates (`crates/`, 17 crates)

| Crate | Path | Responsibility |
| --- | --- | --- |
| `informal-svlang` | `crates/informal-svlang` | IEEE 1800-2023 SystemVerilog & SVA front end, elaboration, lowering to Btor2 + `svmeta/v1`, `formal_lint` |
| `informal-upf` | `crates/informal-upf` | IEEE 1801 UPF power-intent parser, resolution, and symbolic PST SAT builder |
| `informal-liberty` | `crates/informal-liberty` | Streaming Liberty `.lib` cell, PG-pin, isolation/retention, and level-shifter parser |
| `informal-session` | `crates/informal-session` | Core FPV session state, tasks, property lifecycle, miters, LP/SEC/SPV/X-Prop/COV orchestration, proof cache |
| `informal-fpv` | `crates/informal-fpv` | Asynchronous shell worker (`Worker`), progress tracking (`ProveSink`), and Tcl shell integration |
| `informal-tcl` | `crates/informal-tcl` | Embedded Tcl 8.6 C API wrapper (`Interp`, command registration, `info frame` location capture) |
| `informal-compat` | `crates/informal-compat` | JasperGold (`jg`), VC Formal (`vcf`), and `common` Tcl command compatibility layer (92 commands) |
| `informal-trace` | `crates/informal-trace` | Witness replay, VCD/FST serialization, and binary `IFTR` v1 waveform encoding |
| `informal-debug` | `crates/informal-debug` | Dynamic backward causal CEX slicing (`why_cex`), RTL COI schematics, signal navigation |
| `informal-app-conn` | `crates/informal-app-conn` | Connectivity Formal App (`check_conn`) |
| `informal-app-csr` | `crates/informal-app-csr` | CSR / Register Formal App (`check_csr`) for HJSON, CSV, and UVM RAL |
| `informal-app-protocol` | `crates/informal-app-protocol` | Bus Protocol VIP Formal App (`check_protocol`: APB4, AXI4-Lite, TileLink-UL) |
| `informal-mcp` | `crates/informal-mcp` | JSON-RPC MCP server, 52 tools, 5 prompts, Unix socket live attach, and proposal workflow |
| `informal-llm` | `crates/informal-llm` | OpenAI/Ollama-compatible LLM client and tool-calling loop for Ask mode |
| `informal-cli` | `crates/informal-cli` | Unified `informal` CLI (`shell`, `check`, `lower`, `bench`, `mcp`, `reduce`, `split`, `docgen`) |
| `informal-bench` | `crates/informal-bench` | Parallel benchmark runner, JSONL database writer, and resource accounting |
| `informal-hwmcc` | `crates/informal-hwmcc` | Standalone HWMCC competition solver binary |

### Core Engine Infrastructure (`engines/core/`, 5 crates)

| Crate | Path | Responsibility |
| --- | --- | --- |
| `informal-ir` | `engines/core/ir` | Word-level Btor2/IR representation and `svmeta/v1` RTL metadata parser |
| `informal-aig` | `engines/core/aig` | Bit-level AIG representation, Btor2/AIGER codecs, `rewrite`/`fraig`/`scorr`/folding passes, delta reducer |
| `informal-sat` | `engines/core/sat` | Unified SAT solver trait, CaDiCaL FFI, native pure-Rust CDCL fallback (`mini`), proof tracing |
| `informal-cert` | `engines/core/cert` | Trusted computing base (TCB) verdict checker and Certifaiger / `aigsim` certificate exporter |
| `informal-engine` | `engines/core/engine` | `Engine` trait, portfolio orchestration, `LemmaHub`, learned Ridge selector, memory guardrails |

### Bit-Level Engines (`engines/bit/`, 10 crates)

| Crate | Path | Responsibility |
| --- | --- | --- |
| `informal-bmc` | `engines/bit/bmc` | Bounded Model Checking (`bmc`, `bmc-10`, `bmc-65`), unrolling, and witness extraction |
| `informal-kind` | `engines/bit/kind` | $k$-induction (`kind`), invariant mining, and IC3-assisted $k$-induction (`kind-inv`) |
| `informal-ic3` | `engines/bit/ic3` | Native IC3/PDR (`ic3`, `ic3-mt`), GLA-CEGAR (`gla`), and IC3-INN (`ic3-inn`) |
| `informal-imc` | `engines/bit/imc` | Craig Interpolation Model Checking (`imc`) with CaDiCaL proof traces |
| `informal-car` | `engines/bit/car` | Forward and Backward Complementary Approximate Reachability (`fcar`, `bcar`) |
| `informal-bdd` | `engines/bit/bdd` | Pure-Rust complemented-edge ROBDD reachability engine (`bdd`) |
| `informal-liveness` | `engines/bit/live` | Liveness model checking (`klive` and SCC-guided `rlive`) |
| `informal-swarm` | `engines/bit/swarm` | Bit-parallel simulation-guided bug hunting (`swarm` / `ic3-sim`) |
| `informal-cone` | `engines/bit/cone` | Cone-guided IC3 (`cone`, RFC-007) |
| `informal-orbit` | `engines/bit/orbit` | Symmetry-aware Orbit-IC3 (`orbit`, RFC-001) |

### Word-Level Engines (`engines/word/`, 3 crates)

| Crate | Path | Responsibility |
| --- | --- | --- |
| `informal-bitwuzla` | `engines/word/wsmt` | Bitwuzla word-level BMC (`wbmc`), word-level $k$-induction (`wkind`), and `IC3SA` |
| `informal-split` | `engines/word/split` | Control/datapath Split-IC3 (`split`, RFC-002) |
| `informal-polysec` | `engines/word/polysec` | Polynomial / word-level sequential equivalence (`polysec`, RFC-008) |

### Meta-Engines & Adapters (`engines/meta/`, 6 crates)

| Crate | Path | Responsibility |
| --- | --- | --- |
| `informal-engines-ext` | `engines/meta/ext` | Subprocess adapter for external solvers configured in `config/engines.toml` (`rIC3`, `ABC`, `Pono`, `BtorMC`) |
| `informal-pulse` | `engines/meta/pulse` | Online progress-telemetry portfolio controller (`pulse`, RFC-006) |
| `informal-taint` | `engines/meta/taint` | Sound taint-cone slicing for X-Prop / SPV (`taint`, RFC-007) |
| `informal-phase` | `engines/meta/phase` | Verified monotone phase folding (`phase`, RFC-004) |
| `informal-repair` | `engines/meta/repair` | Incremental invariant repair across RTL diffs (`repair`, RFC-003) |
| `informal-hotcut` | `engines/meta/hotcut` | Abstraction cut-point recommendation (`hotcut`, RFC-008) |

### Standalone Desktop Shell (`ui/src-tauri/`)

`informal-app` (`ui/src-tauri/`) lives outside the root Cargo workspace so Linux headless builds do not require WebKitGTK/GTK headers. Its IPC surface is documented in [Tauri IPC Contract](../ui/ipc-contract.md).

---

## Building Rustdoc Locally

Build public API documentation for the full 41-crate workspace with warnings denied:

```sh
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --workspace
```

Include private module internals when auditing internal algorithms or crate boundaries:

```sh
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --workspace --document-private-items
```

Build API and internal documentation for the Tauri desktop host crate:

```sh
(cd ui/src-tauri && RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --document-private-items)
```

To run the full documentation, link, Ruff, TypeScript, and Rustdoc check suite in one command:

```sh
python3 -I scripts/check_docs.py --all
```
