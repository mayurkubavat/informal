# Ubuntu 24.04 HWMCC competition container for InFormal (`informal-hwmcc`).
#
# Targets:
#   submission (default): Minimal Ubuntu 24.04 runtime with `/usr/local/bin/informal-hwmcc`
#                         linked only against static CaDiCaL + system libc/libstdc++.
#                         Zero Tcl, GMP, MPFR, Python, or SV frontend dependencies.
#   verify:               Builds pinned Certifaiger, AIGER tools, Kissat, and Btor2Tools
#                         and runs `hwmcc/test_submission.sh` against the submission binary.
#
# Cross-architecture friendly: `builder` and `verifiers` run natively on `$BUILDPLATFORM`
# and cross-compile when `TARGETARCH != BUILDARCH` (e.g. `--platform linux/amd64` on
# Apple Silicon), avoiding slow/flaky QEMU user-mode compiler emulation.
#
# Build from repository root:
#   docker build --platform linux/amd64 -f hwmcc/Dockerfile --target submission -t informal-hwmcc:2026-amd64 .
#   docker build --platform linux/amd64 -f hwmcc/Dockerfile --target verify     -t informal-hwmcc:verify-amd64 .

ARG RUST_VERSION=stable
ARG CADICAL_COMMIT=c607304
ARG AIGER_COMMIT=039ec1a
ARG CERTIFAIGER_COMMIT=b540f0c
ARG KISSAT_COMMIT=8af8e56
ARG BTOR2TOOLS_COMMIT=e6941e3

# ---------------------------------------------------------------------------
# Stage 1: Build pinned CaDiCaL (static) and lean `informal-hwmcc` binary
# ---------------------------------------------------------------------------
FROM --platform=$BUILDPLATFORM ubuntu:24.04 AS builder
ARG BUILDARCH
ARG TARGETARCH
ARG RUST_VERSION
ARG CADICAL_COMMIT
ENV DEBIAN_FRONTEND=noninteractive

RUN apt-get update && apt-get install -y --no-install-recommends \
        build-essential \
        ca-certificates \
        curl \
        git \
        pkg-config \
    && if [ "${TARGETARCH}" != "${BUILDARCH}" ]; then \
        case "${TARGETARCH}" in \
            amd64) apt-get install -y --no-install-recommends gcc-x86-64-linux-gnu g++-x86-64-linux-gnu ;; \
            arm64) apt-get install -y --no-install-recommends gcc-aarch64-linux-gnu g++-aarch64-linux-gnu ;; \
            *) echo "unsupported TARGETARCH=${TARGETARCH}" >&2; exit 1 ;; \
        esac; \
    fi \
    && rm -rf /var/lib/apt/lists/*

RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
    | sh -s -- -y --default-toolchain "${RUST_VERSION}" --profile minimal
ENV PATH="/root/.cargo/bin:${PATH}"

RUN case "${TARGETARCH}" in \
        amd64) rustup target add x86_64-unknown-linux-gnu ;; \
        arm64) rustup target add aarch64-unknown-linux-gnu ;; \
        *) echo "unsupported TARGETARCH=${TARGETARCH}" >&2; exit 1 ;; \
    esac

RUN git clone -q https://github.com/arminbiere/cadical /opt/cadical \
    && git -C /opt/cadical -c advice.detachedHead=false checkout -q "${CADICAL_COMMIT}" \
    && cd /opt/cadical \
    && if [ "${TARGETARCH}" = "${BUILDARCH}" ]; then \
        TARGET_CC=gcc; TARGET_CXX=g++; \
    elif [ "${TARGETARCH}" = "amd64" ]; then \
        TARGET_CC=x86_64-linux-gnu-gcc; TARGET_CXX=x86_64-linux-gnu-g++; \
    else \
        TARGET_CC=aarch64-linux-gnu-gcc; TARGET_CXX=aarch64-linux-gnu-g++; \
    fi \
    && ./configure -fPIC \
    && make -C build -j"$(nproc)" CC="${TARGET_CC}" CXX="${TARGET_CXX}" libcadical.a \
    && test -f /opt/cadical/build/libcadical.a

WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

# Setting INFORMAL_CADICAL_DIR pins static libcadical.a and skips Bitwuzla/GMP/MPFR.
ENV INFORMAL_CADICAL_DIR=/opt/cadical
RUN set -eux; \
    case "${TARGETARCH}" in \
        amd64) RUST_TARGET=x86_64-unknown-linux-gnu; GNU_PREFIX=x86_64-linux-gnu ;; \
        arm64) RUST_TARGET=aarch64-unknown-linux-gnu; GNU_PREFIX=aarch64-linux-gnu ;; \
        *) echo "unsupported TARGETARCH=${TARGETARCH}" >&2; exit 1 ;; \
    esac; \
    if [ "${TARGETARCH}" != "${BUILDARCH}" ]; then \
        export CC="${GNU_PREFIX}-gcc"; \
        export CXX="${GNU_PREFIX}-g++"; \
        export AR="${GNU_PREFIX}-ar"; \
        export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER="x86_64-linux-gnu-gcc"; \
        export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER="aarch64-linux-gnu-gcc"; \
        export CC_x86_64_unknown_linux_gnu="x86_64-linux-gnu-gcc"; \
        export CXX_x86_64_unknown_linux_gnu="x86_64-linux-gnu-g++"; \
        export AR_x86_64_unknown_linux_gnu="x86_64-linux-gnu-ar"; \
        export CC_aarch64_unknown_linux_gnu="aarch64-linux-gnu-gcc"; \
        export CXX_aarch64_unknown_linux_gnu="aarch64-linux-gnu-g++"; \
        export AR_aarch64_unknown_linux_gnu="aarch64-linux-gnu-ar"; \
        STRIP="${GNU_PREFIX}-strip"; \
    else \
        STRIP="strip"; \
    fi; \
    cargo build --release --locked --target "${RUST_TARGET}" -p informal-hwmcc; \
    "${STRIP}" "target/${RUST_TARGET}/release/informal-hwmcc"; \
    cp "target/${RUST_TARGET}/release/informal-hwmcc" /opt/informal-hwmcc

# ---------------------------------------------------------------------------
# Stage 2: Clean HWMCC competition submission image (default target)
# ---------------------------------------------------------------------------
FROM ubuntu:24.04 AS submission
ENV DEBIAN_FRONTEND=noninteractive

COPY --from=builder /opt/informal-hwmcc /usr/local/bin/informal-hwmcc

RUN chmod 755 /usr/local/bin/informal-hwmcc \
    && /usr/local/bin/informal-hwmcc --version \
    && ldd /usr/local/bin/informal-hwmcc \
    && ! ldd /usr/local/bin/informal-hwmcc | grep -q 'not found' \
    && ! ldd /usr/local/bin/informal-hwmcc | grep -qiE 'libtcl|libgmp|libmpfr'

WORKDIR /tmp
ENTRYPOINT ["/usr/local/bin/informal-hwmcc"]

# ---------------------------------------------------------------------------
# Stage 3: Build pinned external HWMCC verifiers (Certifaiger, aiger, Kissat, BtorSim)
# ---------------------------------------------------------------------------
FROM --platform=$BUILDPLATFORM ubuntu:24.04 AS verifiers
ARG BUILDARCH
ARG TARGETARCH
ARG AIGER_COMMIT
ARG CERTIFAIGER_COMMIT
ARG KISSAT_COMMIT
ARG BTOR2TOOLS_COMMIT
ENV DEBIAN_FRONTEND=noninteractive

RUN apt-get update && apt-get install -y --no-install-recommends \
        build-essential \
        ca-certificates \
        cmake \
        git \
    && if [ "${TARGETARCH}" != "${BUILDARCH}" ]; then \
        case "${TARGETARCH}" in \
            amd64) apt-get install -y --no-install-recommends gcc-x86-64-linux-gnu g++-x86-64-linux-gnu ;; \
            arm64) apt-get install -y --no-install-recommends gcc-aarch64-linux-gnu g++-aarch64-linux-gnu ;; \
            *) echo "unsupported TARGETARCH=${TARGETARCH}" >&2; exit 1 ;; \
        esac; \
    fi \
    && rm -rf /var/lib/apt/lists/*

RUN set -eux; \
    if [ "${TARGETARCH}" = "${BUILDARCH}" ]; then \
        TARGET_CC=gcc; TARGET_CXX=g++; TARGET_AR=ar; \
    elif [ "${TARGETARCH}" = "amd64" ]; then \
        TARGET_CC=x86_64-linux-gnu-gcc; TARGET_CXX=x86_64-linux-gnu-g++; TARGET_AR=x86_64-linux-gnu-ar; \
    else \
        TARGET_CC=aarch64-linux-gnu-gcc; TARGET_CXX=aarch64-linux-gnu-g++; TARGET_AR=aarch64-linux-gnu-ar; \
    fi; \
    mkdir -p /opt/verifiers; \
    git clone -q https://github.com/arminbiere/aiger /opt/src/aiger; \
    git -C /opt/src/aiger -c advice.detachedHead=false checkout -q "${AIGER_COMMIT}"; \
    (cd /opt/src/aiger && CC="${TARGET_CC}" ./configure.sh && make -j"$(nproc)" aigsim aigsplit aigtocnf); \
    cp /opt/src/aiger/aigsim /opt/src/aiger/aigsplit /opt/src/aiger/aigtocnf /opt/verifiers/; \
    git clone -q https://github.com/Froleyks/certifaiger /opt/src/certifaiger; \
    git -C /opt/src/certifaiger -c advice.detachedHead=false checkout -q "${CERTIFAIGER_COMMIT}"; \
    (cd /opt/src/certifaiger && mkdir -p bin \
        && "${TARGET_CC}" -O2 -DNDEBUG -c /opt/src/aiger/aiger.c -o bin/aiger.o \
        && "${TARGET_CXX}" -std=c++23 -O2 -DNDEBUG -DVERSION='"10.4.1"' \
               -DGITID="\"$(git -C /opt/src/certifaiger rev-parse --short HEAD)\"" \
               -iquote /opt/src/aiger \
               src/certifaiger.cpp bin/aiger.o -o /opt/verifiers/certifaiger); \
    git clone -q https://github.com/arminbiere/kissat /opt/src/kissat; \
    git -C /opt/src/kissat -c advice.detachedHead=false checkout -q "${KISSAT_COMMIT}"; \
    (cd /opt/src/kissat && CC="${TARGET_CC}" AR="${TARGET_AR}" ./configure && make -j"$(nproc)"); \
    cp /opt/src/kissat/build/kissat /opt/verifiers/; \
    git clone -q https://github.com/Boolector/btor2tools /opt/src/btor2tools; \
    git -C /opt/src/btor2tools -c advice.detachedHead=false checkout -q "${BTOR2TOOLS_COMMIT}"; \
    (cd /opt/src/btor2tools && CC="${TARGET_CC}" CXX="${TARGET_CXX}" ./configure.sh --static && cd build && make -j"$(nproc)"); \
    cp /opt/src/btor2tools/build/bin/btorsim /opt/verifiers/

# ---------------------------------------------------------------------------
# Stage 4: End-to-end verification of `submission` against pinned HWMCC checkers
# ---------------------------------------------------------------------------
FROM submission AS verify
COPY --from=verifiers /opt/verifiers/* /usr/local/bin/
COPY tests/models /opt/hwmcc/models
COPY hwmcc/test_submission.sh /opt/hwmcc/test_submission.sh

RUN bash /opt/hwmcc/test_submission.sh /usr/local/bin/informal-hwmcc /opt/hwmcc/models
