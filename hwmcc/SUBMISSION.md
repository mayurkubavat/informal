# HWMCC Final Submission Playbook

## 1. Competition Status & Contacts

- **Portal:** https://hwmcc.github.io/ (HWMCC'26 page not yet published; HWMCC is affiliated with FMCAD in October, with benchmark submissions typically due mid-August and solver registration/first submission due ~September 1 AoE).
- **Organizers (submission & registration email recipients):**
  - Armin Biere — `biere@cs.uni-freiburg.de` (University of Freiburg)
  - Nils Froleyks — `nils.froleyks@jku.at` (JKU Linz)
  - Mathias Preiner — `preiner@cs.stanford.edu` (Stanford University)
- **Target tracks:**
  - **Track 1 (Word-Level Safety without Arrays):** `<tool> <benchmark.btor2> <cert.sat>`
  - **Track 3 (Bit-Level Safety):** `<tool> <benchmark.aig> <cert.sat> <cert.unsat>`

---

## 2. Building the `linux/amd64` Submission Artifact

From the repository root (works on x86_64 Linux or Apple Silicon with Colima/Docker `binfmt`):

```bash
# 1. Verify inside Ubuntu 24.04 x86_64 against pinned Certifaiger + Kissat + aigsim + BtorSim
docker build --platform linux/amd64 -f hwmcc/Dockerfile --target verify -t informal-hwmcc:verify-amd64 .

# 2. Build clean Ubuntu 24.04 x86_64 competition image
docker build --platform linux/amd64 -f hwmcc/Dockerfile --target submission -t informal-hwmcc:2026-amd64 .

# 3. Extract the standalone x86_64 binary and package submission tarball
mkdir -p target/hwmcc-submission
cid=$(docker create --platform linux/amd64 informal-hwmcc:2026-amd64)
docker cp "$cid:/usr/local/bin/informal-hwmcc" target/hwmcc-submission/informal-hwmcc
docker rm "$cid"
cp hwmcc/SYSTEM_DESCRIPTION.md hwmcc/README.md target/hwmcc-submission/
tar -czf target/hwmcc-submission/informal-hwmcc-linux-x86_64.tar.gz \
    -C target/hwmcc-submission informal-hwmcc SYSTEM_DESCRIPTION.md README.md
```

---

## 3. Verifying Inside the Official HWMCC Organizer Harness

The HWMCC organizers publish an Ubuntu 24.04 + `benchexec` test container (`hwmcc25-test-setup.tar.gz` for HWMCC'25; check the HWMCC'26 page for any updated archive when published):

```bash
# Run on official bit-level and word-level benchmarks (bin-suffix-5, phases_2-1)
# inside the organizers' Ubuntu 24.04 test harness:
./run-bit-level.sh  bin-suffix-5.aig   /home/hwmcc/submission/informal-hwmcc
./run-bit-level.sh  phases_2-1.aig     /home/hwmcc/submission/informal-hwmcc
./run-word-level.sh bin-suffix-5.btor2 /home/hwmcc/submission/informal-hwmcc
./run-word-level.sh phases_2-1.btor2   /home/hwmcc/submission/informal-hwmcc

# Fuzz-test against Certifaiger (requires cgroups v2 / --privileged for runexec):
./certify-bit-level/certifuzzer /home/hwmcc/submission/informal-hwmcc
```

---

## 4. Pre-Submission Checklist

- [x] `informal-hwmcc` binary is `ELF 64-bit LSB pie executable, x86-64`, stripped (`3.4 MB`), linked only to Ubuntu 24.04 base libraries (`libc`, `libm`, `libgcc_s`, `libstdc++`).
- [x] Passes `hwmcc/Dockerfile --platform linux/amd64 --target verify` (`12/12` checks including `.aig`, `.aag`, `stutter_k1`, `aigsim`, and `btorsim -c`).
- [x] Passes the official HWMCC'25 organizer `run-bit-level.sh` and `run-word-level.sh` harness on all included test benchmarks (`bin-suffix-5`, `phases_2-1` in `.aig` and `.btor2`) plus `15/15` random `aigfuzz` models (`0` failures).
- [x] Runs cleanly from any arbitrary working directory (including read-only `/` with writable output path) and leaves zero temporary files behind.
- [x] Full 649-model HWMCC'24 + HWMCC'25 campaign completed (`421/649` default, `427/649` `core6`, `0` wrong runs, `0` conflicts; `394/394` emitted certs valid on `94955bb`, plus `4/4` `k >= 2` simple-path models closed with `Certifaiger` `9/9 UNSAT` by `informal-hwmcc` under `require_cert = true`).
- [x] Registration & submission email sent to HWMCC organizers (`biere@cs.uni-freiburg.de`, `nils.froleyks@jku.at`, `preiner@cs.stanford.edu`) on `2026-12-09` (Gmail message `1a25c52cc9c6d6e0`) with `informal-hwmcc-linux-x86_64.tar.gz` (`sha256: 0906d4c5bee357a95f6d869a187e07a7f8159af559408045b4690abb4acbc4f7`), `SYSTEM_DESCRIPTION.md`, and `arXiv:2612.05161` attached/linked.

---

## 5. Registration Email Template (for HWMCC'26 Call for Solvers)

> **To:** `biere@cs.uni-freiburg.de`, `nils.froleyks@jku.at`, `preiner@cs.stanford.edu`
> **Subject:** HWMCC'26 Solver Registration and Submission: InFormal
>
> Dear HWMCC'26 Organizers,
>
> I would like to register and submit **InFormal** (`informal-hwmcc`) for HWMCC'26.
>
> - **Solver name:** InFormal (`informal-hwmcc`)
> - **Author:** Mayur Kubavat
> - **Tracks:**
>   1. Bit-Level Safety (AIGER 1.9, certified via Certifaiger / `aigsim`)
>   2. Word-Level Safety without Arrays (Btor2, witnesses via `BtorSim`)
> - **Invocation:**
>   - Bit-level: `informal-hwmcc <benchmark> <cert.sat> <cert.unsat>`
>   - Word-level: `informal-hwmcc <benchmark> <cert.sat>`
> - **Source / License:** https://github.com/mayurkubavat/informal (Apache-2.0)
> - **Companion Preprint:** https://arxiv.org/abs/2612.05161
> - **Evaluation Summary:** Evaluated across all 649 HWMCC'24 + HWMCC'25 bit-level safety benchmarks (300 s, 14 GB): 421/649 solved (427/649 core-6), 0 wrong verdicts, 394/394 emitted certificates externally valid (`Certifaiger + Kissat` / `aigsim`), plus 4/4 `k >= 2` simple-path models closed under `require_cert = true` and verified in the official Ubuntu 24.04 HWMCC'25 test setup.
> - **Attachment / Download:** `informal-hwmcc-linux-x86_64.tar.gz` (`SYSTEM_DESCRIPTION.md` and `README.md` included)
>
> Best regards,
> Mayur Kubavat
