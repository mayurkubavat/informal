# Engines

InFormal implements **~31,000 LOC of native Rust formal engines** (bit-level, word-level, AIG preprocessing, SAT/interpolation, and cooperative portfolio orchestration) alongside optional external model checkers configured in `config/engines.toml`.

For the user-facing convergence ladder, see [Convergence & Engines](guide/convergence-and-engines.md). For the paper-aligned engine taxonomy, standalone benchmarking protocol, `svmeta/v1` RTL metadata sidecar, and next-generation engine roadmap (`Orbit-IC3`, `Split-IC3`, `DiffRepair`, `PhaseFold`, `IC3-Sim`, `Pulse`, `Cone-IC3`, `TaintSlice`, `HotCut`, `PolySEC`), see [Engine RFCs & Roadmap](rfcs/README.md) and the top-level [engines catalog](https://github.com/mayurkubavat/informal/blob/main/engines/README.md).

## External engines (phase 0)

Phase 0 runs existing model checkers as child processes. Each one is an
`[[engine]]` entry in `config/engines.toml`.

| Engine | Formats | Proves | Finds bugs | Get it |
| --- | --- | --- | --- | --- |
| rIC3 (IC3/PDR, BMC, k-induction portfolio) | AIGER, Btor2 | yes | yes | `git clone --recurse-submodules github.com/gipsyh/rIC3 && cargo build --release` (stable Rust 1.99 works; binary `ric3`) |
| Pono (k-induction, IC3IA, interpolation, liveness) | Btor2 | yes | yes | github.com/stanford-centaur/pono |
| ABC `pdr`, `bmc3` | AIGER (binary) | pdr | yes | github.com/berkeley-abc/abc: `make ABC_USE_NO_READLINE=1 abc` (also ships as `yosys-abc` with Yosys) |
| BtorMC (BMC) | Btor2 | no | yes | github.com/Boolector/boolector |

Only rIC3 and ABC are built and checked (see `docs/third-party.md`); the
Pono and BtorMC entries are unchecked guesses. AVR, CAR and Avy are
candidates to add.

## Checked engine notes

Checked on macOS arm64, 2026-11-02, with rIC3 1.5.2 and ABC from git
(commit `b04e85589` of ABC), against `tests/models`, rIC3's `examples/counter/counter.aig`
and a sample of HWMCC'24 models with published answers.

- **Both tools exit 0** whatever the verdict, so verdicts come from the
  output: rIC3 prints `SAT` / `UNSAT` as its last line; ABC prints
  `Property proved.` or `Output N of miter ... was asserted in frame K.`
- **rIC3 portfolio is Linux-only.** `ric3 check <m> portfolio` forks its
  workers and collects results over `ipc-channel`, which uses Mach ports
  on macOS; those do not survive `fork()`, so the parent never hears back
  and every run hangs to the timeout. On macOS use the single-engine
  entries (`ric3-ic3`, `ric3-bmc`) and comment out the `ric3` portfolio
  entry, which is enabled in `engines.toml` for Linux.
- **Counterexamples**: entries with `cex_witness = true` (rIC3 `--cex`,
  ABC `write_cex`) hand their witness to informal, which turns it into the
  trace; other engines' bugs get a BMC re-run for the trace.
- **rIC3 has no liveness support** for Btor2 `fair`/`justice`: it panics
  (`unsupport fair op`), which reads as unknown.
- **ABC needs a prefix for AIGER 1.9** (HWMCC) files:
  `logic; undc; strash; zero; fold`. Without `fold`, invariant
  constraints are checked as if they were properties, and ABC reports
  false bugs (frame 0 on `counter.aig`, which is really unsafe at depth
  64). Without `undc`, latches with don't-care init are forced to 0,
  which can hide bugs.
- **ABC cannot read ASCII `.aag` files with a bad-state section**
  (`read_aiger` refuses them, which reads as unknown). Its `&r` reader
  does accept them but misreads them, so do not switch to it.
- ABC writes `abc.history` into the working directory (git-ignored).

## Memory caps

`mem_limit_mb` on an `[[engine]]` entry (or `INFORMAL_ENGINE_MEM_MB` for all)
runs the engine in a systemd user scope with `MemoryMax`, so the engine
and every process it forks share one cap and only they die when it is
exceeded (the run reads as unknown). The rIC3 portfolio is capped at
14 GB: its 16 workers reached 18 GB together on HWMCC'24 models on a
26 GB machine, and the kernel then killed unrelated processes.

## Preprocessed models for external engines

An `[[engine]]` entry with `preprocess = true` gets informal's simplified model
instead of the original file: cone of influence, constant latches and
strash, written as binary AIGER into an anonymous in-memory file
(`memfd_create`) that the engine opens as `/proc/self/fd/N`. Nothing is
written to disk. `abc-pdr-pp` is ABC `pdr` this way; on
`2024/hku/x-epic/a10-p06` it drops from 2.3 s to 0.2 s (41,262 latches
become 89), though PDR's luck varies the other way on some models.

## In-house engines (phase 1)

`informal-bmc` and `informal-kind` run in-process on CaDiCaL (crate `informal-sat`,
C API through FFI). They load the model at bit level with `informal-aig`
(AIGER directly, Btor2 bit-blasted), simplify it (cone of influence,
sequential constant latches by ternary simulation, structural hashing),
and unroll it one frame at a time, declaring variables to CaDiCaL ahead
of use. `informal simp <model>` shows a model's size before and after.

| Engine | Proves | Finds bugs | Notes |
| --- | --- | --- | --- |
| `informal-bmc` | no | yes | Shortest counterexample first; every counterexample is replayed before it is reported |
| `informal-bmc-10`, `informal-bmc-65` | no | yes | Stepped BMC: 10 or 65 frames per SAT call (like rIC3 `bmc --step`), for deep bugs |
| `informal-kind` | yes | yes | k-induction with lazy simple-path constraints, BMC base case |
| `informal-ic3` | yes | yes | IC3 / PDR on informal's small CDCL solver (`informal_sat::Mini`): lifting, core + MIC generalization, propagation |
| `informal-ic3-cadical` | yes | yes | The same IC3 on CaDiCaL |
| `informal-ic3-mt` | yes | yes | 4 IC3 workers with different options sharing lemmas (imports re-checked against each worker's frames) |
| `informal-kind-ic3` | yes | yes | IC3 for part of the budget, Houdini on its lemmas, then k-induction strengthened by the proved invariant |
| `informal-wbmc` | no | yes | Word-level BMC on Bitwuzla: Btor2 unrolled into terms, arrays included (skips `.aig` models) |

The in-house portfolio used for HWMCC'24 runs is `informal-kind-ic3`,
`informal-ic3-mt`, `informal-kind`, `informal-bmc`, `informal-bmc-10` and `informal-bmc-65`.
The front end encodes the AIG to CNF with DAG-aware variable elimination
and compact ITE / XOR clauses, and `scorr` merges equivalent latches
before the engines start.

Not supported yet at bit level (they report unknown): arrays and
liveness; `informal-wbmc` covers arrays for bug finding. Bitwuzla is built
under `$INFORMAL_TOOLS_DIR/bitwuzla` with its own patched CaDiCaL, and
informal links that one library for both (crate `informal-sat` decides).

Build CaDiCaL once (`./configure -fPIC && make` in
`$INFORMAL_TOOLS_DIR/cadical`, or point `INFORMAL_CADICAL_DIR` at a checkout)
and rebuild informal; without it these engines are left out of the portfolio.
Tests run them on a small built-in DPLL solver instead.

## Sharing invariants between properties of one design

Off by default. With `INFORMAL_INV_STORE=<dir>` set, every invariant that
passes its certificate is added to `<dir>/<design hash>.inv`, and
`informal-ic3` and `informal-ic3-mt` import what is stored for the design
before they start. The design hash covers the whole model except its bad
outputs, so two properties of one design share a file; the clauses are
over the latch indices of the model as loaded.

Nothing read from the store is trusted. The importer maps the clauses
onto the new property's simplified model, keeps only the ones Houdini
proves inductive there (a tenth of the time left, 30 s at most), and the
final certificate checks the whole invariant on the model as loaded.

`INFORMAL_INV_STORE_READONLY=1` imports without adding (for
measurements).

This is for runs with many properties over one design (the FPV shell, or
a family such as HWMCC'24's cv32e40x-pNNN). Benchmark scores that use a
store are reported separately: a result then depends on which siblings
were solved before.

## Proving a wide property term by term (`informal split`)

A property's bad output is often an OR of many terms, so the property is
a conjunction: HWMCC'24's ILA_Piccolo_JALR has 76 terms, each with a cone
of about 2,500 latches against 6,000 for the whole property. Each term
on the same design is a property of its own, and the terms are siblings
in the sense of the section above: they share the design hash, so the
invariant store carries what one proof found to the others.

    informal split model.aig [--timeout 300] [--jobs 4] [--slice 10]

1. The OR terms are found by opening negated AND nodes from the bad
   output down (`informal_aig::split::terms`, at most `--max-terms`).
2. One model per term is written to the scratch directory (same inputs,
   latches and logic; only the bad output differs).
3. The terms are proved by `informal-ic3`, `--jobs` at a time, with the
   store on (a private one unless `INFORMAL_INV_STORE` is set). They run
   in rounds: `--slice` seconds each in the first round, twice that in
   the next, so the easy terms finish first and feed the hard ones.
4. The verdict is an ordinary run on the model as given. When every term
   is proved, `informal-ic3` proves the original with the store holding
   all their invariants. When a term is reachable, the BMC engines look
   for the counterexample on the original.

Nothing in the driver is trusted: a term's SAFE is certified on the
term's model, and the final SAFE or UNSAFE is certified on the model as
given, like any other. When time runs out the output says how many terms
were proved, and the per-term lines say which ones are still open.
`--write-only` just writes the term models and lists them.

First measurements (2026-11-14, 4 jobs at nice 19 beside other runs,
300 s, `--slice 10`), against predictions written before the runs: all
missed. ILA_Piccolo_JALR: 54 of 76 terms proved, 50 of them in the first
round at about a second each, the other 22 open after 40 s each
(predicted: all 76; `informal-ic3-mt` proves the whole property in 54 s
on some seeds). ILA_Piccolo_ADDI_problem: 1 of 35. ILA_Piccolo_BLTU_problem:
0 of 3. ILA_Flute_AND_problem (2 jobs, `--slice 20`): 0 of 35. So the
terms are not uniformly easier: most are trivial, and the hard ones are
about as hard as the whole property, even with the easy ones' invariants
in the store. What the command gives today is the per-term status, not
new solves.

Limits today: AIGER models (or Btor2 without non-constant resets); the
last tenth of the budget is kept for the original; the final import goes
through Houdini's usual budget (a tenth of the time left, 30 s at most).

Environment switches of the in-house IC3 (experiments; see
`docs/ic3-research.md`): `INFORMAL_IC3_SEED`, `INFORMAL_IC3_DERIVE`,
`INFORMAL_IC3MT_DIVERSE`, `INFORMAL_IC3_HOUDINI`, `INFORMAL_IC3_PROMOTE`,
`INFORMAL_IC3_CTGS`, `INFORMAL_IC3_CTG_DEPTH`, `INFORMAL_IC3_TRACE`,
`INFORMAL_IC3_STATS`, `INFORMAL_SCORR_TL`, `INFORMAL_SCORR_NO_RANDOM`.

## Adding an engine

1. Add an `[[engine]]` entry: `program`, `args` with `{model}`, `formats`.
2. Say how its verdict is read: `exit_codes` (`safe`, `unsafe`) and/or
   regex `patterns` (`safe`, `unsafe`, `depth`). Exit codes are checked
   first, then `unsafe`, then `safe`.
3. Run `informal bench tests/models --each --only <name>` and check every
   verdict against the expected answers in the model comments.

An in-process engine implements `informal_engine::Engine` directly instead.

## Verdict trust

Every SAFE and UNSAFE from an in-house engine is checked on the model as
loaded before it is reported (`engines/core/cert/src/certify/`; D8 in
`docs/decisions.md`): an invariant by three fresh SAT queries, a
k-induction proof by its base and step, a counterexample by simulation.
A verdict that fails is withdrawn to `unknown`. Passing `--certificate <dir>`
exports independent witness circuits and traces validated externally by
Certifaiger + Kissat (`aigsim` for bit-level SAT, `BtorSim` for word-level
Btor2 SAT; see [Certificates](certificates.md)). External engines with
`validate_files = true` (e.g., `ric3`) also have their certificates checked
before their verdicts are trusted. The portfolio reports engines that
contradict each other as `unknown (engine conflict)` rather than picking one.

## Shrinking a disagreement

`informal reduce` shrinks an AIGER model while two engines keep giving
the same conflicting verdicts on it (`--disagree A,B`), or while a shell
command keeps exiting 0 (`--test CMD`, with `{}` standing for the
candidate's path). It never runs informal's own preprocessing, since the
bug may be there: it only turns latches and AND gates into free inputs,
inputs and latches into constants, keeps one bad state and drops
constraints, in halving chunks (`engines/core/aig/src/reduce.rs`).

Example, from the ABC note above: ABC `pdr` without `fold` against
`informal-ic3` on `2019/wolf/2019C/zipversa_composecrc_prf-p12` (safe;
ABC alone says "asserted in frame 0"). 236 tests and 20 s shrank 236
inputs, 315 latches and 2,764 ANDs to 2 inputs, no latches, no gates: a
constant-false bad and one constraint, which is the whole bug (ABC reads
the constraint output as a property).

```sh
informal reduce model.aig --disagree informal-ic3,ric3-ic3 --timeout 10 -o small.aag
informal reduce model.aig --test './still-bad.sh {}' -o small.aag
```

## Engines as child processes (`--isolate`)

`informal --isolate check|bench|shell ...` (or `INFORMAL_ISOLATE=1`) runs
each in-house engine as a child, `informal engine <name> <model>`, which
prints JSON lines: `{"progress":{"bound":7,"note":""}}` while it runs, then
`{"result":{"verdict":"unsafe","depth":3,"witness":"..."}}` (`verdict` is
`safe`, `unsafe` or `unknown` with a `reason`). An engine that runs out of
memory or crashes ends alone, with unknown "memory" or "engine process
died"; the rest carry on. See decision D15 for the limits each child gets.

First measurement (2026-11-14, 12 memory-heavy HWMCC'24 models, the
six-engine in-house portfolio, 100 s, 14 GB budget, one model at a time):

| | in-process | `--isolate` |
| --- | --- | --- |
| Solved | 4 | 4 |
| Only this mode solved | Problem101_label01 (unsafe, 101 s) | rocket_1951 (safe, 49 s) |
| Whole run ended by memory | Problem17 (memout at 38 s) | none |
| Time on the 3 solved by both | 108.7 s | 121.8 s (12% more) |

So isolation is not a capacity gain by itself. It trades the shared model
and CNF template for independence: on Problem101 the children's total
memory reached the budget and `informal-kind`, which finds the bug
in-process, was the one stopped; on rocket_1951 the in-process run lost
`informal-ic3-mt` to shedding and the isolated one did not. It stays
opt-in. Its use today is robustness (a run that cannot be ended by one
engine) and the line protocol for trying an engine written elsewhere.
