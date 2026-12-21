# RFC-000: `engines/` Workspace Layout, `informal-bmc` Decomposition, & `svmeta/v1` RTL Metadata Contract

- **Status:** Implemented (`engines/`, `informal-cert`, `informal-kind`, `svmeta/v1`, `sv-netlist::svmeta`, `engines/harness/`)
- **Target Release:** `v0.3.0` (Foundation)
- **Crates:** `svlang` (`sv-netlist`), `informal-ir`, `informal-cert`, `informal-bmc`, `informal-kind`, `informal-ic3`, `informal-gla`, `informal-engine`

---

## 1. Motivation

InFormal already implements ~31,000 LOC of native Rust formal engines, but two structural issues currently block clean external reuse, per-engine optimization, and paper-grade benchmarking:

1. **Flat workspace + `informal-bmc` monolith (pre-`v0.3.0`):** Previously all 30 crates lived flat under `crates/`, mixing formal engines with Tcl, MCP, UPF, and Formal Apps. Meanwhile the monolithic `informal-bmc` crate (12,144 LOC) held BMC, $k$-induction (`kind.rs`), core IC3 (`ic3.rs`, 2,650 LOC), `scorr.rs`, and TCB certification (`certify.rs`, `certificate.rs`), while `informal-ic3` held GLA-CEGAR and IC3-INN. As of `v0.3.0`, the workspace is organized into **41 crates** (`17` under `crates/` and `24` under `engines/{core,bit,word,meta}/`).
2. **RTL semantic erasure at lowering time:** Lowering SystemVerilog to raw `.btor2` or `.aig` strips generate-block symmetries, control-vs-datapath types, monotone reset/init phases, X-source/secret taint roots, and canonical hierarchical signal paths. Commercial bit-level solvers discard this structure; keeping it in a standardized, optional sidecar lets both InFormal's new engines and external researchers exploit RTL semantics without altering the TCB.

---

## 2. `engines/` Workspace Layout & Option-2 Naming

Move reusable solver crates into top-level `engines/{core,bit,word,meta}/<short>/` workspace members while keeping the EDA front end, session, Formal Apps, Tcl, MCP, and CLI in `crates/`.

- **Crate names:** Flat `informal-<short>` (zero rename churn for existing `informal-{ir,aig,sat,bmc,ic3,imc,car,bdd,liveness,swarm,bitwuzla,engine,engines-ext}`). Split-out crates use the same convention: `informal-cert`, `informal-kind`, `informal-gla`.
- **Paper & CLI IDs:** Bare short slugs (`bmc`, `kind`, `ic3`, `ic3-mt`, `gla`, `imc`, `fcar`, `bcar`, `bdd`, `klive`, `rlive`, `swarm`, `wbmc`, `wkind`, `ic3sa`, plus the new engines `pulse`, `taint`, `cone`, `repair`, `orbit`, `ic3-sim`, `phase`, `split`, `hotcut`, `polysec`). All existing `informal-*` CLI/Tcl IDs remain accepted as aliases.
- **Per-engine directory contract:** Each engine crate ships `Cargo.toml` (depending only on `engines/core/*`), `README.md`, `DESIGN.md`, `BENCHMARKS.md`, `src/` (`<= 850` LOC/file), `tests/`, and `examples/`.

### Decomposition of the Legacy `informal-bmc` Monolith (12,144 LOC)

| Extracted Crate | Target Path | Contents Moved From Legacy `informal-bmc` |
| :--- | :--- | :--- |
| `informal-cert` | `engines/core/cert` | `certify/`, `certificate/`, `verify.rs`, `invariant.rs`, `store.rs` (split into `<= 850` LOC modules) |
| `informal-bmc` | `engines/bit/bmc` | `bmc.rs`, `unroll.rs`, `cnf.rs`, `prep.rs`, `deadend.rs`, `scorr.rs` (or `scorr` into `informal-aig`) |
| `informal-kind` | `engines/bit/kind` | `kind.rs`, `mine.rs`, IC3-assisted $k$-induction (`kind-inv`) |
| `informal-ic3` | `engines/bit/ic3` | Core `ic3.rs`, `ic3_engine.rs`, `hub.rs`, GLA-CEGAR (`gla.rs`), and `ic3_inn.rs` |

---

## 3. Open RTL Metadata Sidecar (`svmeta/v1`)

`svlang` (`crates/sv-netlist/`) exposes read-only metadata extractors consumed by `crates/informal-svlang/` and serialized into `model.svmeta.json` (parsed by `engines/core/ir` `informal-ir::svmeta`).

```json
{
  "schema": "svmeta/v1",
  "top": "rob_top",
  "model_sha256": "...",
  "signals": [
    { "path": "rob_top.u_fifo.wr_ptr_q", "btor_sid": 42, "aig_latches": [12, 13, 14, 15], "width": 4, "role": "pointer" }
  ],
  "symmetries": [
    { "kind": "array_slots", "scope": "rob_top.entries_q", "count": 32, "generators": [[0, 1], [0, 1, 2, "..."]] }
  ],
  "partitions": {
    "control_sids": [10, 11, 18],
    "datapath_sids": [42, 43, 50],
    "relational_preds": [
      { "kind": "eq", "lhs_sid": 42, "rhs_sid": 43, "aig_lit": 812 }
    ]
  },
  "phases": [
    { "path": "rob_top.init_done_q", "btor_sid": 7, "kind": "monotone_0_to_1", "max_bound_hint": 32 }
  ],
  "taint_roots": {
    "x_sources": [101, 102],
    "secret_sids": [205],
    "reachable_latch_mask": "..."
  }
}
```

### Soundness Contract for `svmeta/v1`
- **`svmeta/v1` is strictly untrusted advice** for all safety/liveness engines (`Orbit-IC3`, `Split-IC3`, `DiffRepair`, `IC3-Sim`, `HotCut`): any candidate invariant, orbit clause, or predicate derived from `svmeta/v1` is checked against the un-preprocessed transition relation by `informal-cert` and exported to Certifaiger.
- For sound structural transformations (`PhaseFold`, `TaintSlice`), any `svmeta/v1` claim (e.g., monotonicity of `init_done_q`, exactness of automorphism $\sigma$, or static taint cone closure) is **formally verified** on the netlist/AIG before the transformation is applied; if a check fails, the engine falls back to the unmodified model cleanly.

---

## 4. Verification Plan

1. Zero regression in `scripts/check.sh` (`GATE: PASS`) after relocating crates to `engines/` and decomposing `informal-bmc`.
2. Every newly split `.rs` file passes `scripts/hygiene.sh` (`<= 850` LOC; legacy exemptions for `ic3.rs`, `certify.rs`, `certificate.rs` removed once split).
3. `informal lower design.sv --emit-svmeta out/` round-trip tests in `informal-ir` and `informal-svlang` validate schema parsing and model hash binding.
4. `scripts/inhouse_sample.sh` confirms parity with `v0.2.1` on HWMCC sample benchmarks and `0` Certifaiger rejections.
