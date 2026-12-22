# Shared Components and Duplication Review

Status: analysis first written 2026-12-05; refreshed 2026-12-16 after the §2.6
cross-crate Rust extraction (audit report: `CODEBASE_CONSOLIDATION_AUDIT.md`).
Scope: the eight top-level projects in this repository (`match_engine`,
`ledger`, `perp_ledger`, `options_ledger`, `order_system`,
`market_data_system`, `k8s_control_plane` plus the TypeScript
`trading_terminal`) and the shared Rust library workspace under `shared/`.

## Current shared layout (2026-12-16)

Two lightweight library crates live in the `shared/` Cargo workspace. Both are
path dependencies only; each service remains independently deployable with its
own `Cargo.toml`, lockfile, binary and release train.

| Crate | Location | Contents | Consumers |
| --- | --- | --- | --- |
| `matchengine-service` | `shared/service/` | Kubernetes `Lease` client + per-symbol manager, `now_ms`, SIGINT/SIGTERM `shutdown_signal`/`shutdown_signal_io`, action-header/Origin guard, bounded retry backoff and rate-limited failure warning helpers (`Backoff`/`FailureLog`) | `ledger`, `market_data_system`, `perp_ledger`, `options_ledger`, `match_engine`, `order_system` |
| `matchengine-ledger-kit` | `shared/ledger-kit/` | Versioned postcard wire framing plus sharded bounded `BufferPool`/zero-copy `Bytes` encoding helpers, generic Raft gRPC transport + channel profiles + stream-append/snapshot staging, the four unchanged Raft proto packages, shared gRPC client endpoint profile (timeouts, HTTP/2/TCP keepalive), no-op network, optional dedicated Raft runtime (`RAFT_CORE_WORKERS`), submit coalescer/group commit, redirect helpers, generic bridge worker state machine, snapshot-timer bootstrap helper | `ledger`, `perp_ledger`, `options_ledger`, `delivery_ledger` (and transitively `order_system`) |

Deliberate boundaries:

- `matchengine-service` has no engine, ledger, protobuf, Actix or Axum
  dependency; it only uses `reqwest`, `serde`, `tokio` and `tracing`.
- `matchengine-ledger-kit` does not depend on the matching engine, the ledger
  state machines or product command/response types. Products implement small
  hooks (`SubmitCommand`/`SubmitResponse`, `BridgeProductClient`); the spot
  ledger implements `SpotBridgeClient` once for both risk ledgers.
- Each ledger keeps its own wire version, command/response schema, snapshot
  version, protobuf API package and release train. The shared Raft transport
  compiles the existing package names (`matchengine.ledger.raft.v1`,
  `matchengine.perp.raft.v1`, `matchengine.options.raft.v1`), so gRPC service
  paths are unchanged.
- Docker images are built from the repository root and copy `shared/` next to
  the service directories. `shared/Cargo.lock` is tracked alongside the eight
  service/fuzz lockfiles.

Resolved duplication in this slice:

| Component | Before | After |
| --- | --- | --- |
| Kubernetes `Lease` client | `ledger/src/lease.rs` + `market_data_system/src/history/lease.rs` (~878 + 978 lines, 87% similar) | One implementation in `matchengine-service::lease`; ledger keeps only `LeasedLedger`, history re-exports the module |
| Raft gRPC transport | `ledger` / `perp_ledger` / `options_ledger` `network/grpc.rs` (~816-831 lines each, 98-100% similar) + three copies of `ledger_raft.proto` | Generic `matchengine-ledger-kit::raft_grpc` plus one shared proto source per package name; product modules are thin aliases/wrappers |
| gRPC client transport policy | Spot/perp/options/engine clients each built a bare tonic `Endpoint` with request/connect timeouts only | Shared `matchengine-ledger-kit::grpc_client::GrpcClientProfile` adds HTTP/2 keepalive (5 s interval / 3 s timeout while idle), TCP keepalive and `TCP_NODELAY` to every ledger/engine/BFF/worker channel; product clients still own typed errors and leader discovery |
| Worker retry/log throttling | Per-worker ad-hoc backoff and warning loops (connection-refused floods during rolls) | Shared `matchengine-service::retry::{Backoff, FailureLog}`: bounded exponential reconnect delays plus first-warning/interval/suppressed/recovery reporting across spot/perp/options dispatchers, ingestors, routers, risk/mark/funding/liquidator workers, bridge worker, options pricer/expiry and the BFF options private feed |
| Raft no-op network | 3 copies of `network/mod.rs` (86 lines) | Generic `matchengine-ledger-kit::network` |
| Wire framing | 3 copies of the postcard framing helpers (~112-120 lines) | Generic `WireCodec<const VERSION: u8>` in `matchengine-ledger-kit::wire`; versions and product types stay local. Direct-to-`Vec` postcard flavor, pooled `Bytes` payloads (`from_owner` recycles buffers) and prost `bytes = "bytes"` fields keep the wire shape unchanged while tonic/prost decodes zero-copy |
| Submit coalescer/group commit | 3 copies of `submit.rs` (~487-488 lines) | Generic `matchengine-ledger-kit::submit` with product `SubmitCommand`/`SubmitResponse` hooks |
| Bridge worker state machine | `perp_ledger/src/bridge.rs` + `options_ledger/src/bridge.rs` (520 lines each) | Generic `matchengine-ledger-kit::bridge`; product files bind their types/client and keep snapshot/JSON types unchanged |
| Action header guard | Engine console, ledger console, order system (3 copies) | `matchengine-service::action_guard` (strict and optional-host variants preserve each caller's behavior) |
| Process lifecycle | Multiple `now_ms`/SIGTERM handlers; ledger binaries only waited on Ctrl-C | `matchengine-service::lifecycle`; ledger, perp, options, market-data and engine binaries share SIGINT/SIGTERM drain |
| Snapshot timer / redirect helpers | Duplicated timer helpers in perp/options binaries; `forward_status` / `api_addr_from_raft` in all three ledgers | `matchengine-ledger-kit::bootstrap` and `matchengine-ledger-kit::api` |
| Dedicated Raft runtime | Engine-only `Raft::build`/dedicated Tokio runtime; ledger binaries always shared the process runtime | `matchengine-ledger-kit::runtime::build_raft` gives all four ledger binaries the same opt-in dedicated runtime via `RAFT_CORE_WORKERS` (unset/`0` keeps shared) |

Product-specific modules intentionally left local: `dispatch.rs`, `client.rs`,
`api.rs`, `status.rs`, snapshot serialization, `state.rs`, per-product read
models and test harnesses. They mix product commands, keys, metrics and
assertions enough that another abstraction layer would be leaky; the audit
records them as later medium-risk slices. The console CSS/schema merge, shared
snapshot atomic-write helpers, `matchengine-types` (control-plane enum copies),
`matchengine-marketdata-wire` (decoupling market data from the engine graph),
`matchengine-client` (HTTP/gRPC retry unification), `matchengine-testkit` and
the root workspace/lockfile consolidation remain follow-ups.

## Original review (2026-12-05) — retained for context

The first review found five independent Cargo workspaces in scope, with three
crates depending on `matchengine-raft` by path (`ledger`, `order_system`,
`market_data_system`), which pulled the full engine dependency graph into each
build. Reuse was already strong at the lowest layer (`LogStore<C>`,
`StorageConfig`, `default_raft_config`, the `Fixed`/`SymbolConfig` domain
types, the market-data wire format and the generated engine gRPC client), while
the Kubernetes `Lease` client, the ledger Raft gRPC transport, the console
schema/guard/assets, snapshot atomic-write/framing, the leader-aware clients
and the action-header guard were copied.

The current tree has eight top-level projects plus `shared/`; the three ledger
crates (spot, perpetual, options) are the main sources of ledger duplication,
and the items marked resolved above have been extracted.

## 1. The systems

| System | Role | HTTP | Consensus | Path deps |
| --- | --- | --- | --- | --- |
| `match_engine` | Raft-replicated matching engine | actix-web | OpenRaft (server) | `shared/service` |
| `ledger` | Raft-replicated asset ledger, outbox, ingest, dispatch | axum | OpenRaft (server) | engine, `shared/service`, `shared/ledger-kit` |
| `perp_ledger` | Raft-replicated perpetual ledger | axum | OpenRaft (server) | engine, ledger, `shared/service`, `shared/ledger-kit` |
| `options_ledger` | Raft-replicated options ledger + pricer/risk | axum | OpenRaft (server) | engine, ledger, `shared/service`, `shared/ledger-kit` |
| `order_system` | Demo order BFF and Binance-style REST subset | actix-web | OpenRaft (client only) | engine, ledger, perp/options ledgers, `shared/service` |
| `market_data_system` | Aeron/NATS/JSONL feed consumer, WebSocket fan-out, TDengine bars | actix-web | none | engine, `shared/service` |
| `k8s_control_plane` | CRD manager, operator, renderer, GUI | axum | none | — |
| `trading_terminal` | React/TS terminal | nginx | none | — |

`trading_terminal` is a pure frontend and a client of the other services; it
shares only HTTP/WebSocket conventions, not Rust code.

## 2. Shared external frameworks

The service lockfiles remain independent (10 tracked lockfiles including
`shared/Cargo.lock`), but the main pins stay aligned:

| Framework | Used by | Pin |
| --- | --- | --- |
| OpenRaft | engine, four ledgers, `shared/ledger-kit`; generated client in order_system | `=0.10.2` plus `openraft-rt`, `openraft-rt-tokio` `=0.10.2` |
| tonic / prost | engine, ledgers, order_system, `shared/ledger-kit` | 0.14.11 / 0.14.6 |
| tokio | all Rust crates | 1.55.0 |
| serde / postcard | all Rust crates | 1.0.230 / 1.2.0 |
| clap | all binaries | 4.6.10 |
| actix-web | engine, order_system, market_data_system | 4.24.2 |
| axum | ledgers, k8s_control_plane | 0.8.9 |
| reqwest | ledger, four ledgers' shared service, market_data_system, k8s_control_plane | 0.13.5 |
| tracing / tracing-subscriber | ledgers, shared crates, market_data_system, k8s_control_plane | 0.1.45 / 0.3.24 |
| env_logger | engine, order_system | 0.11.13 |
| kube / k8s-openapi | k8s_control_plane; `Lease` coordination uses the shared lightweight HTTP client | 5.3.0 / 0.29.0 |
| TDengine (`taos` + REST) | market_data_system history only | — |

## 3. Reuse that already works

- **Storage.** `match_engine/src/store/log_store.rs` is generic over
  `RaftTypeConfig`; `ledger/perp_ledger/options_ledger` all define their
  `*LogStore = matchengine_raft::store::LogStore<*TypeConfig>`.
- **Configuration.** `StorageConfig` and `default_raft_config()` are reused by
  the ledgers; each keeps only its apply/snapshot layer.
- **Domain language.** `Fixed`, `OrderSide`, `VolumeUnit`, `FeeAsset`,
  `SymbolConfig`, `MatchEvent` and `MatchEventKind` are imported directly by the
  ledger clients, the order system and the market-data service.
- **Market-data wire.** `market_data_system` calls
  `matchengine_raft::market_data::wire::encode` and uses the engine's
  `DepthLevel`; the wire module and its golden tests are the de facto shared
  format.
- **Engine gRPC surface.** The ledgers and order system use the engine's
  generated `MatchEngineApiClient`/`EventServiceClient`, `decode_event_page`,
  `raft_addr_from_http` and `MatchEngineClient`.
- **Ledger plumbing and service helpers.** See the current shared layout above:
  `matchengine-service` and `matchengine-ledger-kit`.
- **`Fixed` exactness.** The 18-scale integer type and its postcard/JSON
  encoding are the common numeric contract; the market-data history path
  formats it as canonical `DECIMAL(38,18)` text without `f64`.

## 4. Remaining duplication inventory

Sizes below are from the 2026-12-16 consolidation audit unless noted. Resolved
rows are kept for history with their replacement location.

| # | Component | Copies | Status / notes | Risk |
| --- | --- | --- | --- | --- |
| 1 | Kubernetes `Lease` client | `ledger`, `market_data_system` | **Resolved:** `matchengine-service::lease` | — |
| 2 | Raft gRPC transport | three ledgers | **Resolved:** `matchengine-ledger-kit::raft_grpc`; engine transport remains separate (wire-coupled) | Engine transport still only in `match_engine` |
| 3 | Console API and assets | engine, ledger | Still separate views/schemas; base CSS is 93% similar; `console-lite` already shared by perp/options | Operator-facing fields drift; medium UI refactor |
| 4 | Action header guard | engine console, ledger console, order_system | **Resolved:** `matchengine-service::action_guard` | — |
| 5 | Snapshot framing and atomic write | engine, ledgers | Still per-crate (different versions/readers) | Durability/staging fixes applied per crate; high coupling |
| 6 | Domain enums in the control plane | `k8s_control_plane/src/model.rs` | Still copied from engine (`AssetClass`, `FeeAssetPolicy`, `StpMode`, `AssetId`) | CRD admission can diverge from engine; needs `matchengine-types` |
| 7 | Leader-aware clients | engine HTTP, spot/perp/options gRPC, order-system engine gRPC | Transport policy is now shared in `matchengine-ledger-kit::grpc_client` (keepalive/timeouts) and worker backoff/log throttling in `matchengine-service::retry`; typed leader/redirect loops remain product-local because error mappings and write semantics differ | Needs a trait-based client kit after types/wire settle |
| 8 | Service lifecycle / `now_ms` | several local helpers remain in workers/test modules | **Partially resolved:** shared lifecycle used by ledgers, market-data main and engine main; worker modules still have local `now_ms` helpers | Low; can migrate opportunistically |
| 9 | Fee/freeze estimates | `order_system/src/freeze.rs` vs ledger settlement | Still separate pure calculation (demo estimate) | Needs shared fee/types slice |
| 10 | Test harness | engine `tests/cluster/common.rs`; ledgers use per-test dirs/ports | Still separate | Testkit proposal (`matchengine-testkit`) remains |
| 11 | HTTP/logging stacks | actix + env_logger vs axum + tracing | Unchanged framework split | Not a correctness problem; not part of this slice |
| 12 | Lockfiles | one per service + `shared/Cargo.lock` | Nine tracked lockfiles; root virtual workspace still a follow-up | Mechanical consolidation proposed in audit Phase 1 |

Small worker/CLI glue still local to each ledger: `dispatch.rs`, `client.rs`,
`api.rs`, `status.rs`, the clap argument structs in `perp-bridge.rs`/`options-bridge.rs`,
and `build.rs` (product API proto only). The shared bridge worker plus its
`bridge_cli` run/reconcile/begin/status/list execution helpers, ledger Raft
transport, submit coalescer, `forward_status`/address helper, Raft snapshot
timer and shutdown paths are extracted; the remaining binary files are thin
product-specific glue over those shared components.

## 5. Build-weight evidence

`cargo tree -e normal` was measured before this extraction. Adding `shared/`
does not change the heavy-dependency profile: `matchengine-service` is
`reqwest`/`serde`/`tokio`/`tracing` only, and `matchengine-ledger-kit` adds only
the Raft/protobuf stack already present in the ledger crates. The engine still
pulls `actix-web`/`env_logger` into crates that depend on it by path, and
market data still depends on the full engine for its domain/wire types;
decoupling those remains the `matchengine-types` and
`matchengine-marketdata-wire` follow-ups.

## 6. Proposed shared crates

| Crate | Contents | Status |
| --- | --- | --- |
| `matchengine-service` | `Lease`, `now_ms`, shutdown, action guard | **Implemented** in `shared/service/` |
| `matchengine-ledger-kit` | ledger wire framing, Raft transport/network, submit coalescer, bridge state machine, redirect/bootstrap helpers, Raft protos | **Implemented** in `shared/ledger-kit/` |
| `matchengine-types` | `Fixed`, `AssetId`, `AssetClass`, `FeeAssetPolicy`, `StpMode`, `SymbolConfig`, ... | Follow-up; removes control-plane copies and enables lightweight market-data dependency |
| `matchengine-marketdata-wire` | Market-data wire structs, `encode`/`decode`, golden tests, `DepthLevel` | Follow-up |
| `matchengine-client` | Leader-aware engine/ledger gRPC clients, shared redirect/backoff policy | Follow-up; the low-level endpoint/keepalive profile now lives in `matchengine-ledger-kit::grpc_client` and retry/log helpers in `matchengine-service::retry`; product error mappings and leader loops stay typed/local |
| `matchengine-raftkit` | Engine+ledger shared Raft transport/snapshot staging/atomic write | Engine transport remains out of scope until wire freeze |
| `matchengine-testkit` | Temp dirs, port offsets, `wait_secs`, node spawn helpers | Follow-up |

## 7. Workspace strategy

Each service still has its own `Cargo.toml` and lockfile, while `shared/` is a
small two-member Cargo workspace with its own `Cargo.lock`. A repository-root
virtual workspace with one lockfile for the service crates remains a separate
mechanical slice (audit §3 item 2) and is not required for the shared crates to
work. Merging services into one crate or binary remains explicitly
not recommended.

## 8. Sequencing

1. **Types and market-data wire.** Decouple the control plane and market-data
   service from the full engine graph.
2. **Service kit.** Done for `Lease`, lifecycle/shutdown, `now_ms` core helpers
   and the action guard; remaining console CSS/schema and snapshot helpers are
   later slices.
3. **Ledger kit.** Done for exact/near-exact copies (`wire`, `network`,
   `raft_grpc`, `submit`, `bridge`, redirect/bootstrap helpers). Generic
   `dispatch`/`client`/`api`/`status` layers remain product-specific until
   their trait boundaries are justified.
4. **Test kit.** Adopt in ledger tests and dedupe perp/options status/bridge/HA
   scenarios without dropping coverage.
5. **Client kit / root workspace.** After the types and wire boundaries settle.
   The engine's separate Raft transport stays deferred until its wire is
   frozen.

## 9. Non-goals

- Do not share the order book or matching logic; only the engine owns it.
- Do not merge the engine's market-data tap with the market-data service; they
  have different responsibilities (deterministic egress vs fan-out/history).
- Do not unify the console JavaScript; the views differ. Share the schema and
  the action guard only.
- Do not share the Kubernetes renderer; it is control-plane domain logic.
- Do not introduce a shared crate that forces the ledger to link the engine's
  HTTP server, console assets or market-data feed; `matchengine-service` and
  `matchengine-ledger-kit` deliberately avoid those dependencies.
- Do not collapse per-product wire/snapshot versions, proto package names or
  voter rollout contracts into one schema.
