# InFormal Documentation

Welcome to the InFormal documentation set. The documentation is organized into **four books** plus a **runnable lab curriculum**, with the Command Reference Manual generated directly from source code (`informal docgen`) so documentation stays in sync with the tool.

---

## Choose Your Path

- **New to InFormal or FPV?** Start with [Getting Started](guide/getting-started.md) and run the [Hands-On Labs](labs/README.md) (`01-quickstart` → `02-fpv-fundamentals`).
- **Migrating existing JasperGold / VC Formal flows?** Jump to [Vendor Tcl Migration](integration/vendor-migration.md) and the [JG ↔ VCF Command Crosswalk](reference/jg-vcf-crosswalk.md).
- **Scaling proofs or running Formal Apps?** Read [Convergence & Engines](guide/convergence-and-engines.md) and [Formal Apps](guide/formal-apps.md).
- **Wiring CI or AI coding agents?** See [CI & Batch Flows](integration/ci-and-batch.md) and [AI & MCP Integration](integration/ai-and-mcp.md).

---

## Book 1 — User Guide

Methodology, workflows, and debugging for learners through expert formal verification architects.

| Guide | Topics |
| --- | --- |
| [Getting Started](guide/getting-started.md) | Prerequisites, building InFormal & optional solvers (CaDiCaL, Bitwuzla, rIC3, ABC), first proof, launching `InFormal.app` |
| [FPV Methodology](guide/fpv-methodology.md) | Clocks, reset modeling, RTL vs. Tcl SVA properties, tasks, witness covers, vacuity, `check_assumptions`, 2QBF dead-end checks, `assume -from_assert` |
| [Debugging Counterexamples](guide/debugging-cex.md) | `why_cex` causal slicing, streamed FST/VCD waveforms (`visualize`), RTL cone schematics, source overlays, `SVA-FPV` lint & quick-fixes |
| [Convergence & Engines](guide/convergence-and-engines.md) | Multi-paradigm portfolio (`bmc`, `kind`, `ic3`/`ic3-inn`/`gla`, `imc`, `car`, `bdd`, `klive`/`rlive`, `swarm`, `wbmc`/`wkind`/`ic3sa`), `LemmaHub`, staged-wave selector, `get_fv_complexity`, `blackbox_assistant`, `stopat`, `abstract -counter`, proof cache |
| [Formal Apps](guide/formal-apps.md) | `check_cov` (COI/UNR), `check_conn`, `check_xprop`, `check_spv`, `check_sec` (SEC/LEC), `check_csr` (HJSON/CSV/RAL), `check_protocol` (APB/AXI4-Lite/TL-UL), `check_lp` (IEEE 1801 UPF + Liberty low power) |
| [Certificates & Signoff](guide/certificates-and-signoff.md) | Independent proof/CEX checking (Certifaiger, `aigsim`, `btorsim`) and machine-verifiable verification plans (`fvp.spec.json` + `spec_audit`) |
| [Desktop Workbench UI](guide/workbench-ui.md) | Tauri 2 + React workbench layouts (`Triage`, `CEX Debug`, `Split`, `Signoff`), cross-probing, Command Palette, Proposals tab, Ask mode |

---

## Book 2 — Tool Integration & Administration

Integrating InFormal into RTL build systems, regressions, vendor scripts, and AI agent workflows.

| Guide | Topics |
| --- | --- |
| [Vendor Tcl Migration](integration/vendor-migration.md) | Running JasperGold & VC Formal scripts unchanged, `informal shell --check [--json]`, filelists (`-f`, `+define+`, `+incdir+`), ignored vs. rejected options |
| [CI & Batch Flows](integration/ci-and-batch.md) | Exit codes, CSV/JSON reports, proof cache reuse across CI jobs, `--mem-gb` / cgroup limits, `--isolate`, Makefile & GitHub Actions recipes |
| [Engine & LLM Configuration](integration/engines-config.md) | `config/engines.toml`, `config/llm.toml`, `INFORMAL_*` environment variables, macOS vs. Linux rIC3 notes |
| [AI & MCP Integration](integration/ai-and-mcp.md) | `informal mcp`, Antigravity plugin, Claude Code & Cursor configs, live `informal mcp --connect`, MCP App side-pane, MCP Prompts, CEGIS workflow |

---

## Book 3 — Command Reference Manual

Auto-generated directly from `informal-cli`, `informal-fpv`, and `informal-mcp` via `informal docgen` (verified by `informal docgen --check` in `scripts/check.sh`).

| Reference | Scope |
| --- | --- |
| [CLI Reference Manual](reference/cli.md) | All `informal` subcommands, flags, defaults, exit codes, and environment variables |
| [Tcl Command Reference](reference/tcl-commands.md) | All 92 `informal shell` commands (`common`, `jg`, `vcf`) — identical to interactive `help <cmd>` |
| [JG ↔ VCF Command Crosswalk](reference/jg-vcf-crosswalk.md) | Side-by-side mapping across JasperGold, VC Formal, and flavor-independent commands |
| [SVA & Lowering Support](reference/sva-support.md) | Supported IEEE 1800-2023 SVA operators, liveness, local variables, and explicit lowering rules |
| [MCP Tools & Prompts Reference](reference/mcp-tools.md) | All 52 MCP tools (40 core + 12 `gui_*`), 5 live-hydrated prompts, and `informal.error/1` schema |
| [Formal Plan Spec Schema](reference/spec-schema.md) | `fvp.spec.json` (`informal.spec/1`) contract and `spec_audit` verdicts |
| [Rust Workspace & API Docs](reference/rust-api.md) | 41-crate workspace taxonomy (`crates/` + `engines/`) and `cargo doc` build commands |
| [Machine-Readable Index](reference/index.json) | Unified JSON catalog of CLI, Tcl, MCP tools, and prompts (also summarized in [llms.txt](../llms.txt)) |

---

## Book 4 — Hands-On Labs (`examples/`)

Self-contained, gate-tested RTL + Tcl + spec designs documented in [Hands-On Labs](labs/README.md) (source under `examples/`):

1. **[01 — Quickstart Counter](labs/01-quickstart.md)** — Counter proof, CEX, cover, unreachable cover (both JasperGold & VC Formal scripts)
2. **[02 — FPV Fundamentals (FIFO)](labs/02-fpv-fundamentals.md)** — Synchronous FIFO: SVA temporal checks, witness covers, vacuity, `check_assumptions -dead_end`, `why_cex`, tasks
3. **[03 — Convergence & Abstractions](labs/03-convergence.md)** — Wide watchdog & multiplier: `get_fv_complexity`, `blackbox_assistant`, `stopat`, `abstract -counter`, `assume -from_assert`, proof cache
4. **[04 — Formal Apps Suite](labs/04-formal-apps.md)** — Seven dedicated mini-labs (`cov`, `conn`, `xprop`, `spv`, `sec`, `csr`, `protocol`)
5. **[05 — CI, Certificates & Signoff](labs/05-integration-and-signoff.md)** — `fvp.spec.json`, `Makefile` CI gating, `shell --check`, independent `--certificate` verification

---

## Deep Dives, Engine RFCs & Internals

Existing design specifications, next-generation engine RFCs, research notes, and developer references kept at stable paths:

- **Engine Suite & Next-Gen RFCs:** [Engine RFCs & Roadmap](rfcs/README.md) · [RFC-000 `svmeta/v1` & Layout](rfcs/RFC-000-svmeta-and-engine-layout.md) · [RFC-001 `Orbit-IC3`](rfcs/RFC-001-orbit-ic3.md) · [RFC-002 `Split-IC3`](rfcs/RFC-002-split-ic3.md) · [RFC-003 `DiffRepair`](rfcs/RFC-003-diff-repair.md) · [RFC-004 `PhaseFold`](rfcs/RFC-004-phase-fold.md) · [RFC-005 `IC3-Sim`](rfcs/RFC-005-ic3-sim.md) · [RFC-006 `Pulse`](rfcs/RFC-006-pulse.md) · [RFC-007 `Cone-IC3` & `TaintSlice`](rfcs/RFC-007-cone-ic3-and-taint-slice.md) · [RFC-008 `HotCut` & `PolySEC`](rfcs/RFC-008-hotcut-and-polysec.md) · [Engines Catalog](https://github.com/mayurkubavat/informal/blob/main/engines/README.md) · [Benchmarking Protocol](https://github.com/mayurkubavat/informal/blob/main/engines/BENCHMARKING.md)
- **Core subsystem deep dives:** [FPV Shell](fpv-shell.md) · [AI Interface](ai-interface.md) · [Engines](engines.md) · [Vacuity](vacuity.md) · [Certificates](certificates.md) · [Third-Party Tools](third-party.md)
- **Desktop UI internals:** [Tauri IPC Contract](ui/ipc-contract.md) · [Ask Mode](ui/ask-mode.md) · [Stop & Progress Contract](ui/stop-progress.md) · [Trace Format](ui/trace-format.md) · [UI Testing](ui/testing.md)
- **Architecture & research logs:** [Design Decisions](decisions.md) · [IC3 Research](ic3-research.md) · [Vendor Script Tally](vendor-script-tally.md) · [Literature Notes](literature-2026-11.md) · [Research Prompt Decisions](research-prompt-decisions.md) · [Contributing](https://github.com/mayurkubavat/informal/blob/main/CONTRIBUTING.md)
