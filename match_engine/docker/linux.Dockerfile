# Linux image used by the OrbStack four-container Raft lab.
#
# Build from the repository root so the shared/ path dependency is available:
#   docker build -f match_engine/docker/linux.Dockerfile .
#
# The builder compiles the engine for the container architecture; the runtime
# image keeps only the binary plus the tools needed for health checks and
# iptables-based partition tests.

# syntax=docker/dockerfile:1

FROM rust:1.100.1-bookworm@sha256:ee8a3230f0354f37138a93947f3e75893448215e160623e125340aa2da114b1d AS toolchain

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        build-essential \
        pkg-config \
        libssl-dev \
        ca-certificates \
        clang \
        python3 \
        python3-pip \
        libclang-dev \
        uuid-dev \
        libbsd-dev \
    && rm -rf /var/lib/apt/lists/* \
    && python3 -m pip install --break-system-packages --no-cache-dir cmake==3.31.6

RUN rustup component add rustfmt

WORKDIR /src

FROM toolchain AS builder

COPY match_engine ./match_engine
COPY shared ./shared

RUN cargo build --manifest-path match_engine/Cargo.toml --release --bin matchengine-raft

FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        curl \
        iproute2 \
        iptables \
        libssl3 \
        libatomic1 \
        procps \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /src/match_engine/target/release/matchengine-raft /usr/local/bin/matchengine-raft

ENTRYPOINT ["/usr/local/bin/matchengine-raft"]
