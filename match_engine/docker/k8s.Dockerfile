# Non-root engine image for the OrbStack Kubernetes test tier.
#
# Build from the repository root so the shared/ path dependency is available:
#   docker build --platform linux/arm64 -f match_engine/docker/k8s.Dockerfile .
#
# The runtime user matches the StatefulSet security context in
# docs/KUBERNETES_CONTROL_PLANE.md (UID/GID 10001). The engine writes only to
# /data (PVC) and /tmp (emptyDir); the root filesystem stays read-only.

# syntax=docker/dockerfile:1

FROM rust:1.100.1-bookworm@sha256:ee8a3230f0354f37138a93947f3e75893448215e160623e125340aa2da114b1d AS builder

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
COPY match_engine ./match_engine
COPY shared ./shared

# Optional features, e.g. `market-data-aeron` for a shard that publishes the
# market-data feed. The default image stays lean.
ARG CARGO_FEATURES="async-wal"
RUN cargo build --manifest-path match_engine/Cargo.toml --release \
    ${CARGO_FEATURES:+--features "$CARGO_FEATURES"} \
    --bin matchengine-raft --bin match_supervisor --bin raft-backup

FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        curl \
        libssl3 \
        libbsd0 \
        libatomic1 \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 matchengine \
    && useradd --uid 10001 --gid 10001 --no-create-home \
        --shell /usr/sbin/nologin matchengine

COPY --from=builder /src/match_engine/target/release/matchengine-raft /usr/local/bin/matchengine-raft
COPY --from=builder /src/match_engine/target/release/match_supervisor /usr/local/bin/match_supervisor
COPY --from=builder /src/match_engine/target/release/raft-backup /usr/local/bin/raft-backup

ENV HOME=/tmp
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/matchengine-raft"]
