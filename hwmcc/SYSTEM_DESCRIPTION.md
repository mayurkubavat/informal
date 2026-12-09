# InFormal — HWMCC System Description

**Tool:** InFormal (`informal-hwmcc`)
**Author:** Mayur Kubavat
**Repository:** https://github.com/mayurkubavat/informal
**Companion Paper:** https://arxiv.org/abs/2612.05161 (`arXiv:2612.05161`)
**License:** Apache-2.0
**Target Tracks:**
1. Bit-Level Safety (AIGER 1.9, mandatory Certifaiger UNSAT circuits and `aigsim` SAT traces)
2. Word-Level Safety Without Arrays (Btor2, mandatory `BtorSim` SAT witnesses)

---

## 1. Architecture Overview

`informal-hwmcc` is a self-contained, single-binary Rust hardware model checker built on InFormal's native verification stack and linked statically against CaDiCaL (`c607304`). On Ubuntu 24.04 (`x86_64`), the stripped binary (`3.4 MB`) depends only on system `libc`, `libm`, `libgcc_s`, and `libstdc++`, with no external solver subprocesses, Tcl runtime, or dynamic math libraries.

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

## 5. Empirical Evaluation (HWMCC'24 + HWMCC'25, 649 Models)

Evaluated on an idle 16-core Linux host (`outside_cpu <= 10%`) under uniform `300 s` wall-clock and `14 GB` hard cgroup memory limits (no swap) across all `319` HWMCC'24 and `330` held-out HWMCC'25 bit-level safety benchmarks (pinned snapshot `94955bb`, `3,666` total timed runs, `0` wrong verdicts, `0` cross-configuration conflicts):

| Configuration | HWMCC'24 (319) | HWMCC'24 PAR-2 | HWMCC'25 (330) | HWMCC'25 PAR-2 | Combined (649) | Combined PAR-2 |
|---|---:|---:|---:|---:|---:|---:|
| **InFormal (`core6`, 6 core engines)** | **203** (148S / 55U) | 75,101 s | **224** (144S / 80U) | **69,285 s** | **427 (65.8%)** | **144,386 s** |
| **InFormal (default 14-engine portfolio)** | **202** (151S / 51U) | **75,038 s** | **219** (141S / 78U) | 72,293 s | **421 (64.9%)** | 147,331 s |
| InFormal (no clock folding, `INFORMAL_FOLD=0`) | 189 (138S / 51U) | 81,451 s | 219 (140S / 79U) | 72,570 s | 408 (62.9%) | 154,021 s |
| `rIC3` (`4d63899`, `--config bl_hwmcc`) | 174 (158S / 16U) | 90,825 s | 205 (157S / 48U) | 77,882 s | 379 (58.4%) | 168,706 s |
| `ABC` (`77875a3b6`, `pdr`) | 140 (119S / 21U) | 110,000 s | 174 (127S / 47U) | 96,448 s | 314 (48.4%) | 206,448 s |

- **Ablations & margins:** Default InFormal outperforms `rIC3` (`bl_hwmcc`) by `+42` models (`+41/-13` on HWMCC'24, `+38/-24` on HWMCC'25) and `ABC` (`pdr`) by `+107` models. Automatic period-2 clock folding accounts for `+13` net solves (`+14/-1` on HWMCC'24, primarily `cv32e40x` and `veer_axi`) and `-6,690 s` PAR-2. Restricting to the 6 core engines (`core6`) solves `+6` additional models (`427/649`, `-2,945 s` PAR-2) due to lower memory/CPU contention under the 14 GB cap, while the remaining 8 engines still contribute `12` unique solves (`VBS = 439`).
- **External certification:** Across the `94955bb` campaign, **`394 / 394` emitted certificates** passed external checking (`Certifaiger + aigsplit + aigtocnf + Kissat` for SAFE; `aigsim` for UNSAFE) with **`0` invalid** and **`0` timeouts** (`170` 1-step invariants, `55` 2-step parity-latch invariants, `39` plain $k$-induction, `11` stutter-collapsed $k=1$ simple-path circuits at `2.88x` latch ratio checked in `0.98–2.56 s`, `2` 2-step $k$-induction, and `117` traces). Median external check time is `0.144 s` (HWMCC'24) and `0.085 s` (HWMCC'25); median paired in-tool verification overhead (`inhouse` vs `inhouse-nocert`) is `117.0 ms` (HWMCC'24) and `12.0 ms` (HWMCC'25).
- **`require_cert` closure & official HWMCC harness verification:** Testing the packaged Ubuntu 24.04 `x86_64` `informal-hwmcc` binary (`require_cert = true`) on all `4` models where pre-guard `94955bb` had used uncertifiable $k \ge 2$ simple-path $k$-induction (`psyco_io_1`, `token_ring.03.cil-2`, `Problem03_label05`, `Problem03_label32`) proved all **`4 / 4` `unsat`** (`0.16 s`, `76.3 s`, `68.6 s`, `44.8 s`) with **`Certifaiger + Kissat` (`9/9 UNSAT` each)**. The same `x86_64` binary passed `12/12` checks in `hwmcc/Dockerfile --target verify` and `4/4` official HWMCC'25 test-setup models (`bin-suffix-5`, `phases_2-1` in both `.aig` and `.btor2`) plus `15/15` random `aigfuzz` models (`0` failures).

---

## 6. Pinned Dependencies

- **Rust toolchain:** stable (Cargo `--locked`)
- **CaDiCaL:** commit `c607304` (MIT, statically linked as `libcadical.a`)
- **Verification tools (testing only):** `aiger` (`039ec1a`), `certifaiger` (`b540f0c`), `kissat` (`8af8e56`), `btor2tools` (`e6941e3`)
