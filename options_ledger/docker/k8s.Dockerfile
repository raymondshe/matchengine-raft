# Native Linux image for the Raft-replicated options ledger.
#
# Build from the repository root so the path dependencies on match_engine and
# the spot ledger are available:
#   docker build --platform linux/arm64 \
#     -f options_ledger/docker/k8s.Dockerfile \
#     -t matchengine-options-ledger:arm64 .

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
COPY options_ledger ./options_ledger

RUN cargo build --release --locked \
    --manifest-path options_ledger/Cargo.toml \
    --bin options-ledger --bin options-dispatcher --bin options-ingestor --bin options-bridge --bin options-cli --bin options-pricer --bin options-expiry --bin options-risk --bin options-worker-supervisor

RUN cargo build --release --locked \
    --manifest-path match_engine/Cargo.toml \
    --bin raft-backup

FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        curl \
        libssl3 \
        procps \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 option \
    && useradd --uid 10001 --gid 10001 --no-create-home \
        --shell /usr/sbin/nologin option

COPY --from=builder /src/options_ledger/target/release/options-ledger /usr/local/bin/options-ledger
COPY --from=builder /src/options_ledger/target/release/options-dispatcher /usr/local/bin/options-dispatcher
COPY --from=builder /src/options_ledger/target/release/options-ingestor /usr/local/bin/options-ingestor
COPY --from=builder /src/options_ledger/target/release/options-bridge /usr/local/bin/options-bridge
COPY --from=builder /src/options_ledger/target/release/options-cli /usr/local/bin/options-cli
COPY --from=builder /src/options_ledger/target/release/options-pricer /usr/local/bin/options-pricer
COPY --from=builder /src/options_ledger/target/release/options-expiry /usr/local/bin/options-expiry
COPY --from=builder /src/options_ledger/target/release/options-risk /usr/local/bin/options-risk
COPY --from=builder /src/options_ledger/target/release/options-worker-supervisor /usr/local/bin/options-worker-supervisor
COPY --from=builder /src/match_engine/target/release/raft-backup /usr/local/bin/raft-backup

ENV HOME=/tmp
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/options-ledger"]
