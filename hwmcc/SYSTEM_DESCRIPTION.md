# InFormal — HWMCC System Description

**Tool:** InFormal (`informal-hwmcc`)
**Author:** Mayur Kubavat
**Repository:** https://github.com/mayurkubavat/informal
**License:** Apache-2.0
**Target Tracks:**
1. Bit-Level Safety (AIGER 1.9, mandatory Certifaiger UNSAT circuits and `aigsim` SAT traces)
2. Word-Level Safety Without Arrays (Btor2, mandatory `BtorSim` SAT witnesses)

---

## 1. Architecture Overview

`informal-hwmcc` is a self-contained, single-binary Rust hardware model checker built on InFormal's native verification stack and linked statically against CaDiCaL (`c607304`). On Ubuntu 24.04 (`x86_64`), the stripped binary (`~3.1 MB`) depends only on system `libc`, `libm`, `libgcc_s`, and `libstdc++`, with no external solver subprocesses, Tcl runtime, or dynamic math libraries.

Both AIGER 1.0/1.9 (including AIGER 1.9 reset functions) and bit-vector Btor2 inputs are lowered into a shared bit-level AIG (`informal-aig`). Every engine runs inside a memory-budgeted, staged-wave multi-core portfolio (`informal-engine`) governed by a **certified-only winner guard (`require_cert = true`)**.

---

## 2. Preprocessing and Representation

Before invoking proof engines, `informal-bmc::prep` applies a sound, certificate-lifting pipeline that records exact latch and equivalence maps back to the original loaded AIG:

- **Cone-of-Influence (COI) reduction & structural hashing** with constant latch propagation.
- **Sequential signal equivalence (`scorr`)**: proves latch equivalences inductively and records every merge as equality clauses lifted back into the final invariant.
- **Automatic two-phase clock folding (`fold_clock`)**: detects periodic clock latches and folds two half-steps into one transition step while preserving exact 2-step certification semantics back on the unfolded model.

---

## 3. Native Engine Portfolio

A structural feature extractor (`informal-ir::Features` / AIGER header analysis) and Ridge-based portfolio scheduler dispatch a complementary wave-staged portfolio sized to the available CPU/cgroup budget:

- **IC3 / PDR family:** single-threaded IC3 (`informal-ic3`, `informal-ic3-cadical`), multi-threaded IC3 (`informal-ic3-mt`), internal-signal IC3 (`informal-ic3-inn`), and gate-level abstraction (`informal-gla`), coordinated via an in-memory certified lemma hub (`LemmaHub`).
- **$k$-Induction & Hybrid:** plain and Houdini-strengthened $k$-induction (`informal-kind`) and IC3-assisted $k$-induction (`informal-kind-ic3`). Under `require_cert`, simple-path distinctness constraints are retained at `k = 1` (which compiles to an exact linear-size Certifaiger witness) and disabled for `k >= 2` so the engine never claims an uncertifiable proof.
- **Interpolation & CAR:** Craig-interpolation model checking (`informal-imc`) and forward/backward Complementary Approximate Reachability (`informal-car`, `informal-bcar`).
- **BDD & Bug-Hunting:** exact BDD reachability on compact state spaces (`informal-bdd`), bounded model checking (`informal-bmc`, `informal-bmc-10`, `informal-bmc-65`), and randomized swarm simulation/bounded search (`informal-swarm`).

---

## 4. Certification and Witness Emission

Every definitive verdict is verified internally on the **original, un-preprocessed loaded model** before entering the portfolio decision:

- **Bit-Level UNSAT (`Certifaiger`):**
  - 1-step inductive invariants -> standard witness circuit.
  - Clock-folded 2-step invariants -> parity-latch 2-step witness circuit.
  - Plain $k$-induction (standard and clock-folded) -> $k$-step witness circuit.
  - Stutter-collapsed `k = 1` simple-path $k$-induction (standard and clock-folded) -> linear-size stutter witness circuit (`stutter_kind_circuit`, `stutter_two_step_kind_circuit`) using a single step-history latch pair.
  - Output format automatically selects binary AIGER (`.aig`) or ASCII AIGER (`.aag`) based on the `<certificate.unsat>` extension.
- **Bit-Level SAT (`aigsim`):** every counterexample trace is replayed on the loaded AIG (verifying initial states, all constraints at every step, and firing bad output `b<idx>`) before writing the AIGER witness.
- **Word-Level BV SAT (`BtorSim`):** bit-level traces are replayed on the bit-blasted AIG and lifted natively via `informal_aig::btor::bit_layout` into `BtorSim` (`btorsim -c`) format, emitting MSB-first bit-vector values for uninitialized states (`#0`), inputs (`@k`), and states without `next` transitions (`#k` for `k >= 1`).
- **Certified-Only Guard:** under `require_cert = true`, a definitive verdict without a valid externally checkable certificate never cancels sibling engines; `stdout` emits `sat` or `unsat` only after the certificate file is written cleanly to disk (otherwise `unknown`).

---

## 5. Pinned Dependencies

- **Rust toolchain:** stable (Cargo `--locked`)
- **CaDiCaL:** commit `c607304` (MIT, statically linked as `libcadical.a`)
- **Verification tools (testing only):** `aiger` (`039ec1a`), `certifaiger` (`b540f0c`), `kissat` (`8af8e56`), `btor2tools` (`e6941e3`)
