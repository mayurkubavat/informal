#!/usr/bin/env bash
# End-to-end HWMCC submission rehearsal:
# Runs `informal-hwmcc` from /tmp on bit-level AIGER and word-level Btor2
# benchmarks, enforces the exact single-line stdout contract, checks dynamic
# library hygiene, and validates every emitted witness against Certifaiger
# (+ aigsplit + aigtocnf + kissat --unsat), aigsim, and btorsim -c.
#
# Usage:
#   bash hwmcc/test_submission.sh [PATH_TO_INFORMAL_HWMCC] [MODELS_DIR]

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
BIN="${1:-${REPO_ROOT}/target/release/informal-hwmcc}"
MODELS_DIR="${2:-${REPO_ROOT}/tests/models}"

if [ ! -x "$BIN" ]; then
    echo "error: binary not found or not executable: $BIN" >&2
    exit 1
fi
BIN="$(cd "$(dirname "$BIN")" && pwd)/$(basename "$BIN")"
MODELS_DIR="$(cd "$MODELS_DIR" && pwd)"

# Locate external HWMCC verifiers: PATH first (Docker), then INFORMAL_TOOLS_DIR / repo tools/.
TOOLS_BASE="${INFORMAL_TOOLS_DIR:-${REPO_ROOT}/tools}"
find_tool() {
    local name="$1" rel="$2"
    if command -v "$name" >/dev/null 2>&1; then
        command -v "$name"
        return 0
    fi
    if [ -x "${TOOLS_BASE}/${rel}" ]; then
        echo "${TOOLS_BASE}/${rel}"
        return 0
    fi
    echo "error: required verifier '$name' not found in PATH or ${TOOLS_BASE}/${rel}" >&2
    exit 1
}

CERTIFAIGER="$(find_tool certifaiger certifaiger/bin/certifaiger)"
AIGSPLIT="$(find_tool aigsplit aiger/aigsplit)"
AIGTOCNF="$(find_tool aigtocnf aiger/aigtocnf)"
KISSAT="$(find_tool kissat kissat/build/kissat)"
AIGSIM="$(find_tool aigsim aiger/aigsim)"
BTORSIM="$(find_tool btorsim btor2tools/build/bin/btorsim)"

echo "==> Binary: $BIN"
"$BIN" --version

# Verify no libtcl dependency sneaked in.
if command -v ldd >/dev/null 2>&1; then
    if ldd "$BIN" | grep -qi 'libtcl'; then
        echo "FAIL: binary links libtcl!" >&2
        ldd "$BIN" >&2
        exit 1
    fi
elif command -v otool >/dev/null 2>&1; then
    if otool -L "$BIN" | grep -qi 'libtcl'; then
        echo "FAIL: binary links libtcl!" >&2
        otool -L "$BIN" >&2
        exit 1
    fi
fi

WORK="$(mktemp -d "${TMPDIR:-/tmp}/informal-hwmcc-rehearsal.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

verify_certifaiger() {
    local model="$1" wit="$2"
    local cdir="${WORK}/cert_check"
    rm -rf "$cdir"
    mkdir -p "$cdir"
    "$CERTIFAIGER" "$model" "$wit" "${cdir}/check.aig" >/dev/null
    (cd "$cdir" && "$AIGSPLIT" -n check.aig split_ >/dev/null)
    local count=0
    for part in "${cdir}"/*.aig; do
        [ -f "$part" ] || continue
        [ "$(basename "$part")" = "check.aig" ] && continue
        count=$((count + 1))
        "$AIGTOCNF" "$part" "${part}.cnf" >/dev/null
        set +e
        "$KISSAT" -q --unsat "${part}.cnf" >/dev/null
        rc=$?
        set -e
        if [ "$rc" -ne 20 ]; then
            echo "FAIL: kissat returned $rc (expected 20 UNSAT) on $part for $model" >&2
            exit 1
        fi
    done
    if [ "$count" -eq 0 ]; then
        echo "FAIL: certifaiger produced 0 check outputs for $model" >&2
        exit 1
    fi
}

verify_aigsim() {
    local model="$1" wit="$2"
    local header cols bad_count extra=()
    header="$(head -n 1 "$model")"
    read -ra cols <<<"$header"
    bad_count="${cols[6]:-0}"
    if [ "${#cols[@]}" -lt 7 ] || [ "$bad_count" = "0" ]; then
        extra=(-m)
    fi
    local sim_out
    sim_out="$("$AIGSIM" "${extra[@]}" -w -2 "$model" "$wit" 2>&1)"
    if ! grep -qE 'Trace is a witness for: \{ b[0-9]+' <<<"$sim_out"; then
        echo "FAIL: aigsim rejected witness for $model: $sim_out" >&2
        exit 1
    fi
}

passed=0

run_aig_safe() {
    local label="$1" model="$2"
    shift 2
    local sat_out="${WORK}/${label}.sat"
    local unsat_out="${WORK}/${label}.unsat.aig"
    local out
    out="$(cd /tmp && "$BIN" "$model" "$sat_out" "$unsat_out" --timeout 30 "$@")"
    if [ "$out" != "unsat" ]; then
        echo "FAIL: ${label}: expected stdout 'unsat', got '${out}'" >&2
        exit 1
    fi
    if [ -e "$sat_out" ] || [ ! -s "$unsat_out" ]; then
        echo "FAIL: ${label}: wrong witness files written" >&2
        exit 1
    fi
    verify_certifaiger "$model" "$unsat_out"
    echo "  PASS [aiger-unsat] ${label} (certifaiger+kissat verified)"
    passed=$((passed + 1))
}

run_aig_unsafe() {
    local label="$1" model="$2"
    local sat_out="${WORK}/${label}.sat"
    local unsat_out="${WORK}/${label}.unsat.aig"
    local out
    out="$(cd /tmp && "$BIN" "$model" "$sat_out" "$unsat_out" --timeout 30)"
    if [ "$out" != "sat" ]; then
        echo "FAIL: ${label}: expected stdout 'sat', got '${out}'" >&2
        exit 1
    fi
    if [ ! -s "$sat_out" ] || [ -e "$unsat_out" ]; then
        echo "FAIL: ${label}: wrong witness files written" >&2
        exit 1
    fi
    verify_aigsim "$model" "$sat_out"
    echo "  PASS [aiger-sat]   ${label} (aigsim verified)"
    passed=$((passed + 1))
}

run_btor_unsafe() {
    local label="$1" model="$2"
    local sat_out="${WORK}/${label}.btor2.wit"
    local out
    out="$(cd /tmp && "$BIN" "$model" "$sat_out" --timeout 30)"
    if [ "$out" != "sat" ]; then
        echo "FAIL: ${label}: expected stdout 'sat', got '${out}'" >&2
        exit 1
    fi
    if [ ! -s "$sat_out" ]; then
        echo "FAIL: ${label}: missing Btor2 witness" >&2
        exit 1
    fi
    "$BTORSIM" -c "$model" "$sat_out" >/dev/null
    echo "  PASS [btor2-sat]   ${label} (btorsim -c verified)"
    passed=$((passed + 1))
}

run_btor_safe() {
    local label="$1" model="$2"
    local sat_out="${WORK}/${label}.btor2.wit"
    local out
    out="$(cd /tmp && "$BIN" "$model" "$sat_out" --timeout 30)"
    if [ "$out" != "unsat" ]; then
        echo "FAIL: ${label}: expected stdout 'unsat', got '${out}'" >&2
        exit 1
    fi
    if [ -e "$sat_out" ]; then
        echo "FAIL: ${label}: sat witness must not be created on unsat" >&2
        exit 1
    fi
    echo "  PASS [btor2-unsat] ${label}"
    passed=$((passed + 1))
}

echo "==> Running HWMCC bit-level SAFE suite (from /tmp)"
run_aig_safe stuck_latch "${MODELS_DIR}/stuck_latch_safe.aag"
run_aig_safe clocked_2step "${MODELS_DIR}/clocked_safe.aag"
run_aig_safe delay_kind "${MODELS_DIR}/delay_safe.aag"
run_aig_safe split_safe "${MODELS_DIR}/split_safe.aag"

# Verify `.aag` output path produces ASCII AIGER per HWMCC CLI spec.
aag_out="${WORK}/stuck_latch.unsat.aag"
aag_res="$(cd /tmp && "$BIN" "${MODELS_DIR}/stuck_latch_safe.aag" "${WORK}/aag.sat" "$aag_out" --timeout 30)"
if [ "$aag_res" != "unsat" ] || ! head -n 1 "$aag_out" | grep -q '^aag '; then
    echo "FAIL: stuck_latch_aag: expected unsat + ASCII 'aag ' header" >&2
    exit 1
fi
verify_certifaiger "${MODELS_DIR}/stuck_latch_safe.aag" "$aag_out"
echo "  PASS [aiger-unsat] stuck_latch_aag (ASCII .aag + certifaiger+kissat verified)"
passed=$((passed + 1))

cat > "${WORK}/stutter_k1.aag" <<'EOF'
aag 4 1 1 0 2 1
2
4 6
8
6 4 3
8 4 2
EOF
run_aig_safe stutter_k1 "${WORK}/stutter_k1.aag" --only informal-kind

echo "==> Running HWMCC bit-level UNSAFE suite (from /tmp)"
run_aig_unsafe counter2 "${MODELS_DIR}/counter2_unsafe.aag"
run_aig_unsafe toggle "${MODELS_DIR}/toggle_unsafe.aag"
run_aig_unsafe split_unsafe "${MODELS_DIR}/split_unsafe.aag"

echo "==> Running HWMCC word-level BV suite (from /tmp)"
run_btor_unsafe counter_btor2 "${MODELS_DIR}/counter.btor2"

cat > "${WORK}/free_nonext.btor2" <<'EOF'
1 sort bitvec 1
2 sort bitvec 4
3 zero 1
4 one 1
5 input 2 din
6 state 2 x
7 state 2 free_reg
8 const 2 1010
9 const 2 0101
10 add 2 6 5
11 next 2 6 10
12 eq 1 6 8
13 eq 1 7 9
14 and 1 12 13
15 state 1 seen
16 init 1 15 3
17 next 1 15 4
18 and 1 15 14
19 bad 18
EOF
run_btor_unsafe free_nonext "${WORK}/free_nonext.btor2"

cat > "${WORK}/safe.btor2" <<'EOF'
1 sort bitvec 1
2 zero 1
3 state 1 x
4 init 1 3 2
5 next 1 3 3
6 bad 3
EOF
run_btor_safe safe_btor2 "${WORK}/safe.btor2"

# Check no stray atomic-write temporary files remained in WORK.
leftover="$(find "$WORK" -name '*.informal-hwmcc-*.tmp' | wc -l | tr -d ' ')"
if [ "$leftover" -ne 0 ]; then
    echo "FAIL: found $leftover stray temporary files" >&2
    exit 1
fi

echo "==> HWMCC SUBMISSION REHEARSAL PASS (${passed}/${passed} checks verified)"
