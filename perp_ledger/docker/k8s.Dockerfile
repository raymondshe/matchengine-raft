# Native Linux image for the Raft-replicated perpetual ledger.
#
# Build from the repository root so the path dependencies on match_engine and
# the spot ledger are available:
#   docker build --platform linux/arm64 \
#     -f perp_ledger/docker/k8s.Dockerfile \
#     -t matchengine-perp-ledger:arm64 .

# syntax=docker/dockerfile:1

FROM rust:1.93-bookworm AS builder

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        build-essential \
        pkg-config \
        libssl-dev \
        ca-certificates \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src
COPY match_engine ./match_engine
COPY ledger ./ledger
COPY perp_ledger ./perp_ledger

RUN cargo build --release --locked \
    --manifest-path perp_ledger/Cargo.toml \
    --bin perp-ledger --bin perp-dispatcher --bin perp-ingestor --bin perp-bridge --bin perp-cli

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        curl \
        libssl3 \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 perp \
    && useradd --uid 10001 --gid 10001 --no-create-home \
        --shell /usr/sbin/nologin perp

COPY --from=builder /src/perp_ledger/target/release/perp-ledger /usr/local/bin/perp-ledger
COPY --from=builder /src/perp_ledger/target/release/perp-dispatcher /usr/local/bin/perp-dispatcher
COPY --from=builder /src/perp_ledger/target/release/perp-ingestor /usr/local/bin/perp-ingestor
COPY --from=builder /src/perp_ledger/target/release/perp-bridge /usr/local/bin/perp-bridge
COPY --from=builder /src/perp_ledger/target/release/perp-cli /usr/local/bin/perp-cli

ENV HOME=/tmp
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/perp-ledger"]
