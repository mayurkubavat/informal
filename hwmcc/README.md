# InFormal HWMCC Competition Submission Kit

Self-contained competition build (`informal-hwmcc`) and Ubuntu 24.04 Docker packaging for the Hardware Model Checking Competition (HWMCC) bit-level safety and word-level bit-vector safety tracks.

## Competition CLI Contract

- **Bit-level safety track (AIGER 1.0 / 1.9):**
  ```bash
  informal-hwmcc <benchmark.aig> <cert.sat> <cert.unsat>
  ```
  Prints exactly one line to `stdout`:
  - `unsat` — writes a Certifaiger witness circuit (`WITNESS b0` symbol mapping) to `<cert.unsat>` in binary `.aig` or ASCII `.aag` format matching the output path extension
  - `sat` — writes an `aigsim`-checkable AIGER witness trace to `<cert.sat>`
  - `unknown` — emitted on timeout, memout, conflict, or if no externally certifiable proof/witness is obtained

- **Word-level bit-vector safety track (Btor2):**
  ```bash
  informal-hwmcc <benchmark.btor2> <cert.sat>
  ```
  Prints `unsat`, `sat` (writing a native `BtorSim` `btorsim -c` witness to `<cert.sat>`), or `unknown`.

All solver diagnostics go strictly to `stderr`; `-` or empty string omits a witness path. The binary runs from any working directory (including read-only `/` under `benchexec`/`runexec`) without external config files and creates zero temporary files.

See [SYSTEM_DESCRIPTION.md](SYSTEM_DESCRIPTION.md) for the solver description and [SUBMISSION.md](SUBMISSION.md) for the HWMCC registration playbook and official organizer test harness commands.

## Certified-Only Safety Guarantees

`informal-hwmcc` runs InFormal's native portfolio with `ScheduleConfig::require_cert = true`:

1. **No uncertifiable winners:** On AIGER models, any `SAFE` result without an externally checkable Certifaiger witness (for example `k >= 2` simple-path $k$-induction) does not claim victory or cancel sibling engines.
2. **Stutter-collapsed `k = 1` simple-path proofs:** Standard and clock-folded `k = 1` simple-path proofs compile to linear-size Certifaiger circuits (`stutter_kind_circuit`, `stutter_two_step_kind_circuit`), while `k >= 2` simple-path differ constraints are suppressed under `require_cert`.
3. **Strict witness gating:** `sat` / `unsat` is printed to `stdout` only after the witness has been replayed/constructed and atomically committed to disk.
4. **Word-level SAT safety:** On Btor2 models, `UNSAFE` requires a bit-level replayed `Certificate::Trace`, lifted natively to `BtorSim` witness format (including free initial states, multi-bit values, and states without `next` lines emitted as `#k`).

## Building Locally

Bit-level / bit-blasted lean binary (static `libcadical.a` only — no `libtcl`, `libgmp`, `libmpfr`, or SV frontend):

```bash
INFORMAL_CADICAL_DIR=tools/cadical cargo build --release --locked -p informal-hwmcc
```

With word-level SMT engines (`informal-bitwuzla`: `wbmc`, `wkind`, `ic3sa`; requires `tools/bitwuzla/install`, `libgmp`, `libmpfr`):

```bash
cargo build --release --locked -p informal-hwmcc --features word-level
```

Run the end-to-end rehearsal against `certifaiger`, `aigsplit`, `aigtocnf`, `kissat`, `aigsim`, and `btorsim`:

```bash
bash hwmcc/test_submission.sh target/release/informal-hwmcc
```

## Ubuntu 24.04 Docker Submission Image

Build the clean competition image (from repository root):

```bash
docker build -f hwmcc/Dockerfile --target submission -t informal-hwmcc:2026 .
```

Build and run the self-verifying image (compiles pinned `aiger 039ec1a`, `certifaiger b540f0c`, `kissat 8af8e56`, `btor2tools e6941e3` and runs `hwmcc/test_submission.sh` inside Ubuntu 24.04):

```bash
docker build -f hwmcc/Dockerfile --target verify -t informal-hwmcc:verify .
```

Run against a benchmark on the host:

```bash
docker run --rm -v "$PWD:/work" informal-hwmcc:2026 /work/bench.aig /work/cert.sat /work/cert.unsat.aig
```
