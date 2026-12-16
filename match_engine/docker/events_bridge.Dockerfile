# Reference durable match-event archive sidecar.
#
# Build from the repository root:
#   docker build --platform linux/arm64 \
#     -f match_engine/docker/events_bridge.Dockerfile \
#     -t matchengine-events-bridge:arm64-v2 .
#
# Run one process per engine target. The deployment manifest is
# k8s_control_plane/deploy/event-archives.yaml.

# syntax=docker/dockerfile:1

FROM rust:1.93-bookworm@sha256:7c4ae649a84014c467d79319bbf17ce2632ae8b8be123ac2fb2ea5be46823f31 AS builder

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

WORKDIR /src
COPY match_engine ./match_engine
COPY shared ./shared

RUN cargo build --release --manifest-path match_engine/Cargo.toml --bin events_bridge

FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        curl \
        libssl3 \
        libatomic1 \
        libbsd0 \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 archive \
    && useradd --uid 10001 --gid 10001 --no-create-home \
        --shell /usr/sbin/nologin archive

COPY --from=builder /src/match_engine/target/release/events_bridge /usr/local/bin/events_bridge

ENV HOME=/tmp
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/events_bridge"]
