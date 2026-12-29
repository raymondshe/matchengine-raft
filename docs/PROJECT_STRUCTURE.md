# Project Structure

The repository is a set of nine sibling projects plus the lightweight `shared/`
library workspace. Eight service crates each have their own `Cargo.toml`, lockfile and README;
`shared/` is a two-crate Cargo workspace (`matchengine-service` and
`matchengine-ledger-kit`) with its own `Cargo.lock`; `trading_terminal/` is a standalone React/TS
frontend with its own Vite build and no Rust dependency. Repository-wide docs, scripts and
Dockerfiles stay at the root.

```text
.
├── shared/                       # lightweight shared Rust library workspace (own Cargo.toml/lock)
│   ├── service/                  # matchengine-service: Kubernetes Lease, lifecycle/now_ms/SIGTERM, action guard
│   └── ledger-kit/               # matchengine-ledger-kit: wire framing, Raft gRPC transport, submit coalescer, bridge state machine, Raft protos
├── match_engine/                 # Raft-replicated matching engine
│   ├── Cargo.toml
│   ├── src/                      # engine, order book, storage, network, market data
│   ├── proto/raft.proto          # gRPC Raft service
│   ├── examples/                 # dump and replay tools
│   ├── benches/                  # book, apply, storage and e2e benchmarks
│   ├── tests/cluster/            # cluster, recovery, snapshot and failure tests
│   ├── tests/replay/             # checked-in order-type replay matrix
│   ├── fuzz/                     # cargo-fuzz crate (outside the main package)
│   ├── docker/                   # engine image definitions
│   └── web/console/              # embedded operational console assets
├── k8s_control_plane/            # CRD manager, operator, renderer and GUI
│   ├── Cargo.toml
│   ├── src/
│   ├── static/
│   ├── deploy/                   # CRDs, RBAC and operator manifests
│   └── examples/                 # example shard catalogs
├── market_data_system/           # Aeron/NATS/JSONL consumer, WebSocket service and TDengine bars
│   ├── Cargo.toml
│   ├── src/history/              # TDengine REST client, bar builder, query and writer task
│   ├── src/discovery.rs          # runtime registrations: validation, file/NATS transports, reconcile loop
│   ├── src/discovery_k8s.rs      # MarketDataRegistration CRs read through the Kubernetes API (etcd)
│   ├── src/bin/market-data-register.rs # supervisor register -> ready -> enable-target gate
│   ├── src/config.rs             # --history, --tdengine-* and --discovery-* flags
│   ├── tests/discovery.rs        # live add/ready/stream/retire and quarantine coverage
│   ├── tests/history.rs          # end-to-end test gated on TDENGINE_URL
│   ├── docker/k8s-history.Dockerfile
│   ├── tests/
│   ├── benches/
│   └── web/
├── ledger/                       # spot ledger: accounts/holds, intent/outbox, dispatcher and ingestor
│   ├── Cargo.toml
│   ├── src/
│   ├── proto/                    # ledger gRPC service
│   └── docker/
├── perp_ledger/                  # perpetual ledger: collateral, positions, margin/risk, funding, ADL
│   ├── Cargo.toml
│   ├── src/
│   ├── proto/                    # perp ledger gRPC service
│   ├── benches/
│   └── docker/
├── delivery_ledger/              # inverse delivery-futures ledger + workers (wire v1/snapshot v1)
│   ├── Cargo.toml
│   ├── src/
│   │   └── bin/                  # delivery ledger/cli/dispatcher/ingestor/bridge/mark/expiry/liquidator/supervisor
│   ├── proto/
│   └── README.md
├── options_ledger/               # options ledger + off-ledger pricer/risk service
│   ├── Cargo.toml
│   ├── src/
│   ├── src/pricing.rs             # Black-Scholes, IV solver and Greeks
│   ├── src/risk.rs                # stress checkpoint, chain/surface models and source guards
│   ├── src/expiry.rs              # expiry phases, source quorum, halt/cancel and settlement
│   ├── src/risk_close.rs          # health sweep and the forced-close waterfall
│   ├── src/bin/options-pricer.rs  # marks/checkpoint, NATS view and HTTP chain
│   ├── src/bin/options-expiry.rs  # expiry/cash-settlement worker
│   ├── src/bin/options-risk.rs    # margin-call/risk-close worker
│   ├── proto/                    # options ledger gRPC service
│   └── docker/
├── order_system/                 # standalone order desk BFF (spot/perp/options/delivery)
│   ├── Cargo.toml
│   ├── src/
│   │   ├── delivery_flow.rs      # inverse delivery holds/margin/mark gate/contract status
│   │   ├── delivery_api.rs       # native /delivery/v1 reads
│   │   ├── options_flow.rs       # options ledger/pricer client, premium/IM intents
│   │   ├── options_api.rs        # native /options/v1 reads/mutations
│   │   └── eapi.rs               # signed Binance-compatible /eapi/v1 REST
│   └── web/
├── trading_terminal/             # React/TS spot + perp + delivery + options terminal (own Vite build)
│   ├── src/
│   │   ├── components/            # shared desk + DeliveryInfoBar contract strip
│   │   ├── components/options/   # chain page, ticket, payoff, bottom tabs
│   │   ├── lib/options.ts        # native /options/v1 BFF client
│   │   └── hooks/useOption*.ts   # chain/account/orders/portfolio/mark polls
│   ├── nginx/                    # same-origin /md, /api/v1, /delivery/v1 and /options/v1 proxies
│   └── Dockerfile
├── docs/                         # common design, API, runbook and performance notes
│   ├── spot/                     # spot-specific fee, ledger and pipeline docs
│   ├── perp/                     # perpetual design, MVP, scale, mark and liquidation docs
│   ├── delivery/                 # delivery-futures design, survey, reuse map and status
│   └── options/                  # options ledger pointer, survey, API/architecture design and diagrams
├── scripts/                      # cluster, lab and demo orchestration
├── .github/workflows/            # CI, fuzz and benchmark workflows
├── README.md
├── README_CN.md
├── COMPLIANCE.md                 # compliance policy (EN/ZH)
├── USAGE_POLICY.md               # permitted and prohibited uses (EN/ZH)
├── ETHICS.md                     # engineering ethics policy (EN/ZH)
├── DISCLAIMER                    # financial/legal disclaimer (EN/ZH)
├── SECURITY.md                   # vulnerability disclosure and safeguards (EN/ZH)
├── NOTICE                        # fork and third-party notices
├── AGENTS.md
├── TODO.md
└── LICENSE
```

## Engine layout (`match_engine/`)

```text
src/
├── main.rs                  # Server entry point (flags, env, storage config)
├── client.rs                # Leader-aware client with retries and timeouts
├── lib.rs                   # Node composition, servers and shutdown
├── app.rs                   # Application state
├── order_book/              # Matching engine, fixed-point values and conformance tests
├── market_data/             # Tap, shadow book, wire format and Aeron egress
├── match_result/            # Event ids, sinks and replicated event-log integration
├── network/                 # HTTP API, management, console and gRPC Raft transport
└── store/                   # Segmented WAL, state machine, snapshots and config
```

Engine commands run from `match_engine/` (or with `--manifest-path match_engine/Cargo.toml` from
the repository root). The standalone projects have the same convention with their own manifests.

## Shared components

The services share the generic engine `LogStore<C>`, `StorageConfig`, the domain types and the
market-data wire format, plus two lightweight path-dependency crates in `shared/`:
`matchengine-service` (Kubernetes `Lease`, lifecycle/SIGTERM shutdown, `now_ms`, action-header
guard) and `matchengine-ledger-kit` (versioned wire framing, generic Raft gRPC transport with the
unchanged per-product proto packages, submit coalescer, redirect/bootstrap helpers and the
collateral-bridge worker state machine). Each ledger keeps its own command/response schema, wire
version, snapshot version and release train. `docs/SHARED_COMPONENTS.md` records the current
layout, what was extracted and the remaining product-specific or deferred pieces (console schema,
snapshot framing, leader-aware clients, types/market-data-wire/testkit crates, root workspace).
