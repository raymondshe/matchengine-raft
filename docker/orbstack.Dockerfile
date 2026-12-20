# Multi-target image definition for the OrbStack quickstart stack.
#
# Used by scripts/publish-images.sh, which builds all requested targets in one
# `docker buildx bake --load` solve so the shared rust_builder stage compiles
# once. This variant:
#   * shares one runtime_base apt layer across the seven Debian images;
#   * uses BuildKit cache mounts for cargo registry/git/target and npm;
#   * selectively copies only compile/runtime inputs (tests, docs and READMEs
#     are omitted, while explicit bench targets, build.rs, proto and embedded
#     web/static assets are kept);
#   * copies built binaries to /out so cache-mounted target artifacts can be
#     copied into each runtime target.
# Base images stay digest-pinned (scripts/check-pins.py).
#
# Build one image from the repository root, for example:
#   docker build --platform linux/arm64 \
#     -f docker/orbstack.Dockerfile --target raft \
#     -t matchengine-raft:local .

# syntax=docker/dockerfile:1

# ---------------------------------------------------------------------------
# Rust toolchain + build dependencies (shared by all Rust targets)
# ---------------------------------------------------------------------------
FROM rust:1.100.1-bookworm@sha256:ee8a3230f0354f37138a93947f3e75893448215e160623e125340aa2da114b1d AS rust_toolchain

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        build-essential \
        cmake \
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

# ---------------------------------------------------------------------------
# Rust builder: every Rust binary for the quickstart images
# ---------------------------------------------------------------------------
FROM rust_toolchain AS rust_builder
WORKDIR /src

# Shared crates (path dependencies of the services and ledgers).
COPY shared/Cargo.toml shared/Cargo.lock ./shared/
COPY shared/service ./shared/service
COPY shared/ledger-kit ./shared/ledger-kit

# The manager embeds the backup/restore runbook and recovery guide.
COPY docs/RUNBOOK.md docs/RAFT_BACKUP_RESTORE.md ./docs/

# Core crates and their build/embed inputs. Cargo validates explicit bench
# targets in Cargo.toml at manifest load, so benches/ is copied too.
COPY match_engine/Cargo.toml match_engine/Cargo.lock match_engine/build.rs ./match_engine/
COPY match_engine/proto ./match_engine/proto
COPY match_engine/src ./match_engine/src
COPY match_engine/web ./match_engine/web
COPY match_engine/benches ./match_engine/benches

COPY ledger/Cargo.toml ledger/Cargo.lock ledger/build.rs ./ledger/
COPY ledger/proto ./ledger/proto
COPY ledger/src ./ledger/src
COPY ledger/web ./ledger/web
COPY ledger/benches ./ledger/benches

COPY perp_ledger/Cargo.toml perp_ledger/Cargo.lock perp_ledger/build.rs ./perp_ledger/
COPY perp_ledger/proto ./perp_ledger/proto
COPY perp_ledger/src ./perp_ledger/src
COPY perp_ledger/benches ./perp_ledger/benches

COPY options_ledger/Cargo.toml options_ledger/Cargo.lock options_ledger/build.rs ./options_ledger/
COPY options_ledger/proto ./options_ledger/proto
COPY options_ledger/src ./options_ledger/src
COPY options_ledger/benches ./options_ledger/benches

COPY order_system/Cargo.toml order_system/Cargo.lock ./order_system/
COPY order_system/src ./order_system/src
COPY order_system/web ./order_system/web

COPY market_data_system/Cargo.toml market_data_system/Cargo.lock ./market_data_system/
COPY market_data_system/src ./market_data_system/src
COPY market_data_system/web ./market_data_system/web
COPY market_data_system/benches ./market_data_system/benches

COPY k8s_control_plane/Cargo.toml k8s_control_plane/Cargo.lock ./k8s_control_plane/
COPY k8s_control_plane/src ./k8s_control_plane/src
COPY k8s_control_plane/static ./k8s_control_plane/static

# One shared target directory lets later cargo invocations reuse compiled
# libraries and dependencies instead of building each crate in its own tree.
# Cache mounts survive RUN-layer invalidation; the binaries are copied to /out
# in the same RUN so runtime stages can COPY --from=rust_builder.
ENV CARGO_TARGET_DIR=/src/target
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=locked \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=locked \
    --mount=type=cache,target=/src/target,sharing=locked \
    cargo build --release --locked --manifest-path order_system/Cargo.toml \
    && cargo build --release --locked --manifest-path market_data_system/Cargo.toml \
    && cargo build --release --locked --manifest-path ledger/Cargo.toml \
        --bin ledger --bin ingestor --bin dispatcher --bin ledger-cli --bin ledger-probe \
    && cargo build --release --locked --manifest-path perp_ledger/Cargo.toml \
        --bin perp-ledger --bin perp-dispatcher --bin perp-ingestor --bin perp-bridge \
        --bin perp-cli --bin perp-mark --bin perp-funding --bin perp-liquidator \
    && cargo build --release --locked --manifest-path options_ledger/Cargo.toml \
        --bin options-ledger --bin options-dispatcher --bin options-ingestor \
        --bin options-bridge --bin options-cli --bin options-pricer \
        --bin options-expiry --bin options-risk --bin options-worker-supervisor \
    && cargo build --release --locked --manifest-path match_engine/Cargo.toml \
        --features market-data-nats \
        --bin matchengine-raft --bin match_supervisor --bin raft-backup \
    && cargo build --release --locked --manifest-path k8s_control_plane/Cargo.toml \
        --bin k8s-control-plane --bin match-operator \
    && mkdir -p /out \
    && cp /src/target/release/matchengine-raft-demo \
          /src/target/release/matchengine-marketdata \
          /src/target/release/market-data-register \
          /src/target/release/ledger \
          /src/target/release/ingestor \
          /src/target/release/dispatcher \
          /src/target/release/ledger-cli \
          /src/target/release/ledger-probe \
          /src/target/release/perp-ledger \
          /src/target/release/perp-dispatcher \
          /src/target/release/perp-ingestor \
          /src/target/release/perp-bridge \
          /src/target/release/perp-cli \
          /src/target/release/perp-mark \
          /src/target/release/perp-funding \
          /src/target/release/perp-liquidator \
          /src/target/release/options-ledger \
          /src/target/release/options-dispatcher \
          /src/target/release/options-ingestor \
          /src/target/release/options-bridge \
          /src/target/release/options-cli \
          /src/target/release/options-pricer \
          /src/target/release/options-expiry \
          /src/target/release/options-risk \
          /src/target/release/options-worker-supervisor \
          /src/target/release/matchengine-raft \
          /src/target/release/match_supervisor \
          /src/target/release/raft-backup \
          /src/target/release/k8s-control-plane \
          /src/target/release/match-operator \
          /out/

# ---------------------------------------------------------------------------
# React/Vite terminal builder (independent of Rust)
# ---------------------------------------------------------------------------
FROM node:22-alpine@sha256:2dcba0c1231f6aeb65339ab6c76a46f4c1e5f697de5a48243abdcbf50edbc498 AS terminal_builder
WORKDIR /app
COPY trading_terminal/package.json trading_terminal/package-lock.json ./
RUN --mount=type=cache,target=/root/.npm,sharing=locked \
    npm ci --no-audit --no-fund
COPY trading_terminal/tsconfig.json trading_terminal/vite.config.ts trading_terminal/index.html ./
COPY trading_terminal/src ./src
RUN npm run build

# ---------------------------------------------------------------------------
# Shared Debian runtime base (one apt layer for the seven Debian targets)
# ---------------------------------------------------------------------------
FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e AS runtime_base
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        curl \
        libssl3 \
        libbsd0 \
        libatomic1 \
        procps \
        rclone \
    && rm -rf /var/lib/apt/lists/*

# ---------------------------------------------------------------------------
# Runtime targets
# ---------------------------------------------------------------------------
FROM runtime_base AS k8s_control_plane
RUN groupadd --gid 10001 controlplane \
    && useradd --uid 10001 --gid 10001 --no-create-home \
        --shell /usr/sbin/nologin controlplane
COPY --from=rust_builder /out/k8s-control-plane /usr/local/bin/k8s-control-plane
COPY --from=rust_builder /out/match-operator /usr/local/bin/match-operator
ENV HOME=/tmp
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/k8s-control-plane"]

FROM ghcr.io/nginxinc/nginx-unprivileged:1.27-alpine@sha256:e234d4f7e346c098f7b22245690372382aded5be988611eb2c53ae62231eece7 AS trading_terminal
COPY --from=terminal_builder /app/dist /usr/share/nginx/html
COPY trading_terminal/nginx/default.conf.template /etc/nginx/templates/default.conf.template
USER root
RUN chown -R 10001:10001 /etc/nginx/conf.d /etc/nginx/templates
USER nginx
ENV MD_UPSTREAM=http://global-marketdata.match-eu-1.svc.cluster.local:24804 \
    MD_OPTIONS_UPSTREAM=http://127.0.0.1:9 \
    DESK_UPSTREAM=http://orders.match-eu-1.svc.cluster.local:24300 \
    DNS_UPSTREAM=127.0.0.11
EXPOSE 8080

FROM runtime_base AS raft
RUN groupadd --gid 10001 matchengine \
    && useradd --uid 10001 --gid 10001 --no-create-home \
        --shell /usr/sbin/nologin matchengine
COPY --from=rust_builder /out/matchengine-raft /usr/local/bin/matchengine-raft
COPY --from=rust_builder /out/match_supervisor /usr/local/bin/match_supervisor
COPY --from=rust_builder /out/raft-backup /usr/local/bin/raft-backup
ENV HOME=/tmp
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/matchengine-raft"]

FROM runtime_base AS marketdata
RUN groupadd --gid 10001 marketdata \
    && useradd --uid 10001 --gid 10001 --no-create-home \
        --shell /usr/sbin/nologin marketdata
COPY --from=rust_builder /out/matchengine-marketdata /usr/local/bin/matchengine-marketdata
COPY --from=rust_builder /out/market-data-register /usr/local/bin/market-data-register
ENV HOME=/tmp
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/matchengine-marketdata"]

FROM runtime_base AS order_system
RUN groupadd --gid 10001 orders \
    && useradd --uid 10001 --gid 10001 --no-create-home \
        --shell /usr/sbin/nologin orders
COPY --from=rust_builder /out/matchengine-raft-demo /usr/local/bin/matchengine-order-system
ENV HOME=/tmp
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/matchengine-order-system"]

FROM runtime_base AS ledger
RUN groupadd --gid 10001 ledger \
    && useradd --uid 10001 --gid 10001 --no-create-home \
        --shell /usr/sbin/nologin ledger
COPY --from=rust_builder /out/ledger /usr/local/bin/ledger
COPY --from=rust_builder /out/ingestor /usr/local/bin/ingestor
COPY --from=rust_builder /out/dispatcher /usr/local/bin/dispatcher
COPY --from=rust_builder /out/ledger-cli /usr/local/bin/ledger-cli
COPY --from=rust_builder /out/ledger-probe /usr/local/bin/ledger-probe
COPY --from=rust_builder /out/raft-backup /usr/local/bin/raft-backup
ENV HOME=/tmp
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/ledger"]

FROM runtime_base AS perp_ledger
RUN groupadd --gid 10001 perp \
    && useradd --uid 10001 --gid 10001 --no-create-home \
        --shell /usr/sbin/nologin perp
COPY --from=rust_builder /out/perp-ledger /usr/local/bin/perp-ledger
COPY --from=rust_builder /out/perp-dispatcher /usr/local/bin/perp-dispatcher
COPY --from=rust_builder /out/perp-ingestor /usr/local/bin/perp-ingestor
COPY --from=rust_builder /out/perp-bridge /usr/local/bin/perp-bridge
COPY --from=rust_builder /out/perp-cli /usr/local/bin/perp-cli
COPY --from=rust_builder /out/perp-mark /usr/local/bin/perp-mark
COPY --from=rust_builder /out/perp-funding /usr/local/bin/perp-funding
COPY --from=rust_builder /out/perp-liquidator /usr/local/bin/perp-liquidator
COPY --from=rust_builder /out/raft-backup /usr/local/bin/raft-backup
ENV HOME=/tmp
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/perp-ledger"]

FROM runtime_base AS options_ledger
RUN groupadd --gid 10001 option \
    && useradd --uid 10001 --gid 10001 --no-create-home \
        --shell /usr/sbin/nologin option
COPY --from=rust_builder /out/options-ledger /usr/local/bin/options-ledger
COPY --from=rust_builder /out/options-dispatcher /usr/local/bin/options-dispatcher
COPY --from=rust_builder /out/options-ingestor /usr/local/bin/options-ingestor
COPY --from=rust_builder /out/options-bridge /usr/local/bin/options-bridge
COPY --from=rust_builder /out/options-cli /usr/local/bin/options-cli
COPY --from=rust_builder /out/options-pricer /usr/local/bin/options-pricer
COPY --from=rust_builder /out/options-expiry /usr/local/bin/options-expiry
COPY --from=rust_builder /out/options-risk /usr/local/bin/options-risk
COPY --from=rust_builder /out/options-worker-supervisor /usr/local/bin/options-worker-supervisor
COPY --from=rust_builder /out/raft-backup /usr/local/bin/raft-backup
ENV HOME=/tmp
USER 10001:10001
ENTRYPOINT ["/usr/local/bin/options-ledger"]
