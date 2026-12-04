# Ubuntu 24.04 HWMCC competition container for InFormal (`informal-hwmcc`).
#
# Targets:
#   submission (default): Minimal Ubuntu 24.04 runtime with `/usr/local/bin/informal-hwmcc`
#                         linked only against static CaDiCaL + system libc/libstdc++.
#                         Zero Tcl, GMP, MPFR, Python, or SV frontend dependencies.
#   verify:               Builds pinned Certifaiger, AIGER tools, Kissat, and Btor2Tools
#                         and runs `hwmcc/test_submission.sh` against the submission binary.
#
# Build from repository root:
#   docker build -f hwmcc/Dockerfile --target submission -t informal-hwmcc:2026 .
#   docker build -f hwmcc/Dockerfile --target verify     -t informal-hwmcc:verify .

ARG RUST_VERSION=stable
ARG CADICAL_COMMIT=c607304
ARG AIGER_COMMIT=039ec1a
ARG CERTIFAIGER_COMMIT=b540f0c
ARG KISSAT_COMMIT=8af8e56
ARG BTOR2TOOLS_COMMIT=e6941e3

# ---------------------------------------------------------------------------
# Stage 1: Build pinned CaDiCaL (static) and lean `informal-hwmcc` binary
# ---------------------------------------------------------------------------
FROM ubuntu:24.04 AS builder
ARG RUST_VERSION
ARG CADICAL_COMMIT
ENV DEBIAN_FRONTEND=noninteractive

RUN apt-get update && apt-get install -y --no-install-recommends \
        build-essential \
        ca-certificates \
        curl \
        git \
        pkg-config \
    && rm -rf /var/lib/apt/lists/*

RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
    | sh -s -- -y --default-toolchain "${RUST_VERSION}" --profile minimal
ENV PATH="/root/.cargo/bin:${PATH}"

RUN git clone -q https://github.com/arminbiere/cadical /opt/cadical \
    && git -C /opt/cadical -c advice.detachedHead=false checkout -q "${CADICAL_COMMIT}" \
    && cd /opt/cadical \
    && ./configure -fPIC \
    && make -j"$(nproc)" \
    && test -f /opt/cadical/build/libcadical.a

WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

# Setting INFORMAL_CADICAL_DIR pins static libcadical.a and skips Bitwuzla/GMP/MPFR.
ENV INFORMAL_CADICAL_DIR=/opt/cadical
RUN cargo build --release --locked -p informal-hwmcc \
    && strip target/release/informal-hwmcc \
    && ldd target/release/informal-hwmcc \
    && ! ldd target/release/informal-hwmcc | grep -qiE 'libtcl|libgmp|libmpfr'

# ---------------------------------------------------------------------------
# Stage 2: Clean HWMCC competition submission image (default target)
# ---------------------------------------------------------------------------
FROM ubuntu:24.04 AS submission
ENV DEBIAN_FRONTEND=noninteractive

COPY --from=builder /src/target/release/informal-hwmcc /usr/local/bin/informal-hwmcc

RUN chmod 755 /usr/local/bin/informal-hwmcc \
    && /usr/local/bin/informal-hwmcc --version \
    && ! ldd /usr/local/bin/informal-hwmcc | grep -q 'not found'

WORKDIR /tmp
ENTRYPOINT ["/usr/local/bin/informal-hwmcc"]

# ---------------------------------------------------------------------------
# Stage 3: Build pinned external HWMCC verifiers (Certifaiger, aiger, Kissat, BtorSim)
# ---------------------------------------------------------------------------
FROM ubuntu:24.04 AS verifiers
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
    && rm -rf /var/lib/apt/lists/*

RUN mkdir -p /opt/verifiers \
    && git clone -q https://github.com/arminbiere/aiger /opt/src/aiger \
    && git -C /opt/src/aiger -c advice.detachedHead=false checkout -q "${AIGER_COMMIT}" \
    && (cd /opt/src/aiger && ./configure.sh && make -j"$(nproc)" aigsim aigsplit aigtocnf) \
    && cp /opt/src/aiger/aigsim /opt/src/aiger/aigsplit /opt/src/aiger/aigtocnf /opt/verifiers/ \
    && git clone -q https://github.com/Froleyks/certifaiger /opt/src/certifaiger \
    && git -C /opt/src/certifaiger -c advice.detachedHead=false checkout -q "${CERTIFAIGER_COMMIT}" \
    && (cd /opt/src/certifaiger && mkdir -p bin \
        && cc -O2 -DNDEBUG -c /opt/src/aiger/aiger.c -o bin/aiger.o \
        && c++ -std=c++23 -O2 -DNDEBUG -DVERSION='"10.4.1"' \
               -DGITID="\"$(git -C /opt/src/certifaiger rev-parse --short HEAD)\"" \
               -iquote /opt/src/aiger \
               src/certifaiger.cpp bin/aiger.o -o /opt/verifiers/certifaiger) \
    && git clone -q https://github.com/arminbiere/kissat /opt/src/kissat \
    && git -C /opt/src/kissat -c advice.detachedHead=false checkout -q "${KISSAT_COMMIT}" \
    && (cd /opt/src/kissat && ./configure && make -j"$(nproc)") \
    && cp /opt/src/kissat/build/kissat /opt/verifiers/ \
    && git clone -q https://github.com/Boolector/btor2tools /opt/src/btor2tools \
    && git -C /opt/src/btor2tools -c advice.detachedHead=false checkout -q "${BTOR2TOOLS_COMMIT}" \
    && (cd /opt/src/btor2tools && ./configure.sh --static && cd build && make -j"$(nproc)") \
    && cp /opt/src/btor2tools/build/bin/btorsim /opt/verifiers/

# ---------------------------------------------------------------------------
# Stage 4: End-to-end verification of `submission` against pinned HWMCC checkers
# ---------------------------------------------------------------------------
FROM submission AS verify
COPY --from=verifiers /opt/verifiers/* /usr/local/bin/
COPY tests/models /opt/hwmcc/models
COPY hwmcc/test_submission.sh /opt/hwmcc/test_submission.sh

RUN bash /opt/hwmcc/test_submission.sh /usr/local/bin/informal-hwmcc /opt/hwmcc/models
