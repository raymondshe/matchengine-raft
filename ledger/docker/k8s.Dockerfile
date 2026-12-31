# Native Linux image for the Raft-replicated asset ledger and its workers.
#
# Build from the repository root so the path dependency on match_engine is
# available:
#   docker build --platform linux/arm64 \
#     -f ledger/docker/k8s.Dockerfile \
#     -t matchengine-ledger:arm64 .

# syntax=docker/dockerfile:1

FROM rust:1.100.1-bookworm@sha256:ee8a3230f0354f37138a93947f3e75893448215e160623e125340aa2da114b1d AS builder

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
    --bin ledger --bin ingestor --bin dispatcher --bin ledger-cli --bin ledger-probe \
    --bin projector --bin grid-observer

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
COPY --from=builder /src/ledger/target/release/projector /usr/local/bin/projector
COPY --from=builder /src/ledger/target/release/grid-observer /usr/local/bin/grid-observer
COPY --from=builder /src/match_engine/target/release/raft-backup /usr/local/bin/raft-backup

ENV HOME=/tmp
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/ledger"]
