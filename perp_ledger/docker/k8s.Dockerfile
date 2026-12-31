# Native Linux image for the Raft-replicated perpetual ledger.
#
# Build from the repository root so the path dependencies on match_engine and
# the spot ledger are available:
#   docker build --platform linux/arm64 \
#     -f perp_ledger/docker/k8s.Dockerfile \
#     -t matchengine-perp-ledger:arm64 .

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
COPY perp_ledger ./perp_ledger

RUN cargo build --release --locked \
    --manifest-path perp_ledger/Cargo.toml \
    --bin perp-ledger --bin perp-dispatcher --bin perp-ingestor --bin perp-bridge --bin perp-cli --bin perp-mark --bin perp-funding --bin perp-liquidator --bin perp-projector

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
    && groupadd --gid 10001 perp \
    && useradd --uid 10001 --gid 10001 --no-create-home \
        --shell /usr/sbin/nologin perp

COPY --from=builder /src/perp_ledger/target/release/perp-ledger /usr/local/bin/perp-ledger
COPY --from=builder /src/perp_ledger/target/release/perp-dispatcher /usr/local/bin/perp-dispatcher
COPY --from=builder /src/perp_ledger/target/release/perp-ingestor /usr/local/bin/perp-ingestor
COPY --from=builder /src/perp_ledger/target/release/perp-bridge /usr/local/bin/perp-bridge
COPY --from=builder /src/perp_ledger/target/release/perp-cli /usr/local/bin/perp-cli
COPY --from=builder /src/perp_ledger/target/release/perp-mark /usr/local/bin/perp-mark
COPY --from=builder /src/perp_ledger/target/release/perp-funding /usr/local/bin/perp-funding
COPY --from=builder /src/perp_ledger/target/release/perp-liquidator /usr/local/bin/perp-liquidator
COPY --from=builder /src/perp_ledger/target/release/perp-projector /usr/local/bin/perp-projector
COPY --from=builder /src/match_engine/target/release/raft-backup /usr/local/bin/raft-backup

ENV HOME=/tmp
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/perp-ledger"]
