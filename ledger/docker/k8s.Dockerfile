# Native Linux image for the Raft-replicated asset ledger and its workers.
#
# Build from the repository root so the path dependency on match_engine is
# available:
#   docker build --platform linux/arm64 \
#     -f ledger/docker/k8s.Dockerfile \
#     -t matchengine-ledger:arm64 .

# syntax=docker/dockerfile:1

FROM rust:1.93-bookworm@sha256:7c4ae649a84014c467d79319bbf17ce2632ae8b8be123ac2fb2ea5be46823f31 AS builder

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        build-essential \
        pkg-config \
        libssl-dev \
        ca-certificates \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src
COPY match_engine ./match_engine
COPY shared ./shared
COPY ledger ./ledger

RUN cargo build --release --locked \
    --manifest-path ledger/Cargo.toml \
    --bin ledger --bin ingestor --bin dispatcher --bin ledger-cli --bin ledger-probe

RUN cargo build --release --locked \
    --manifest-path match_engine/Cargo.toml \
    --bin raft-backup

FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        curl \
        libssl3 \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 ledger \
    && useradd --uid 10001 --gid 10001 --no-create-home \
        --shell /usr/sbin/nologin ledger

COPY --from=builder /src/ledger/target/release/ledger /usr/local/bin/ledger
COPY --from=builder /src/ledger/target/release/ingestor /usr/local/bin/ingestor
COPY --from=builder /src/ledger/target/release/dispatcher /usr/local/bin/dispatcher
COPY --from=builder /src/ledger/target/release/ledger-cli /usr/local/bin/ledger-cli
COPY --from=builder /src/ledger/target/release/ledger-probe /usr/local/bin/ledger-probe
COPY --from=builder /src/match_engine/target/release/raft-backup /usr/local/bin/raft-backup

ENV HOME=/tmp
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/ledger"]
