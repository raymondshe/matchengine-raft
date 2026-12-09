# Shared Components and Duplication Review

Status: analysis, 2026-12-05. Scope: the five Rust systems in this repository
(`match_engine`, `ledger`, `order_system`, `market_data_system`,
`k8s_control_plane`) plus the TypeScript `trading_terminal`. This document records
what is already shared, where the copies have drifted, and which extractions are
worth doing. It proposes no behavior change and no wire/snapshot change.

## Summary

- The repository is five independent Cargo workspaces with five lockfiles. There
  is no root workspace, so a repository-root `cargo test` runs nothing.
- Three crates depend on `matchengine-raft` by path (`ledger`, `order_system`,
  `market_data_system`), which pulls the full engine dependency graph into each
  build. `ledger` compiles `actix-web` and `env_logger` only because the engine
  uses them; `market_data_system` compiles `openraft`, `openraft-legacy`,
  `tonic` and `prost` only because the engine uses them.
- Reuse is already strong at the lowest layer: the generic `LogStore<C>`,
  `StorageConfig`, `default_raft_config`, the `Fixed`/`SymbolConfig` domain
  types, the market-data wire format and the generated engine gRPC client are
  all shared today.
- The largest duplication is above that layer: the Kubernetes `Lease` client
  (94% normalized line similarity), the Raft gRPC transport, the console
  schema/guard/assets, snapshot atomic-write/framing, the leader-aware clients
  and the action-header guard.
- Recommended order: a `matchengine-types` crate first (removes the control
  plane copies and decouples the market-data service), then a service kit
  (`Lease`, health/ready, shutdown, action guard), then a root virtual
  workspace. Extract the Raft transport last, after the #41b–#41e ledger work
  settles the wire.

## 1. The five systems

| System | Role | HTTP | Consensus | Path deps | `src` LOC |
| --- | --- | --- | --- | --- | ---: |
| `match_engine` | Raft-replicated matching engine | actix-web | OpenRaft (server) | — | 33,718 |
| `ledger` | Raft-replicated asset ledger, outbox, ingest, dispatch | axum | OpenRaft (server) | engine | 14,289 |
| `order_system` | Demo order BFF and Binance-style REST subset | actix-web | OpenRaft (client only) | engine, ledger | 8,228 |
| `market_data_system` | Aeron/NATS/JSONL feed consumer, WebSocket fan-out, TDengine bars | actix-web | none | engine | 17,165 |
| `k8s_control_plane` | CRD manager, operator, renderer, GUI | axum | none | — | 34,070 |
| `trading_terminal` | React/TS terminal | nginx | none | — | TS |

`trading_terminal` is a pure frontend and a client of the other services; it
shares only HTTP/WebSocket conventions, not Rust code.

## 2. Shared external frameworks

These are the common abstractions the systems are built on. Versions are
currently identical across all five lockfiles, but each lockfile is updated
independently.

| Framework | Used by | Pin |
| --- | --- | --- |
| OpenRaft | engine, ledger; generated client in order_system | `=0.10.2` plus `openraft-rt`, `openraft-rt-tokio`, `openraft-legacy` `=0.10.2` |
| tonic / prost | engine, ledger, order_system (engine client) | 0.14.9 |
| tokio | all Rust crates | 1.54.1 |
| serde / postcard | all Rust crates | 1.0.229 / 1.2.0 |
| clap | all binaries | 4.6.10 |
| actix-web | engine, order_system, market_data_system | 4.20.0 |
| axum | ledger, k8s_control_plane | 0.8.9 |
| reqwest | ledger, market_data_system, k8s_control_plane | 0.13.5 |
| tracing / tracing-subscriber | ledger, market_data_system, k8s_control_plane | 0.1.44 / 0.3.23 |
| env_logger | engine, order_system | 0.11.x |
| kube / k8s-openapi | k8s_control_plane; `Lease` coordination in ledger and market_data | 5.0.0 / 0.29.0 |
| TDengine (`taos` + REST) | market_data_system history only | — |

The two HTTP stacks and two logging stacks are the clearest framework split.
They are not a correctness problem, but they duplicate middleware, error
mapping, shutdown and probe code.

## 3. Reuse that already works

These are the load-bearing shared abstractions and should stay shared:

- **Storage.** `match_engine/src/store/log_store.rs` is generic over
  `RaftTypeConfig`; `ledger/src/lib.rs` defines
  `LedgerLogStore = matchengine_raft::store::LogStore<LedgerTypeConfig>`. The
  segmented WAL, recovery, fsync policy and chunked append are one
  implementation.
- **Configuration.** `StorageConfig` and `default_raft_config()` are reused by
  the ledger; the ledger keeps only its own apply/snapshot layer.
- **Domain language.** `Fixed`, `OrderSide`, `VolumeUnit`, `FeeAsset`,
  `SymbolConfig`, `MatchEvent` and `MatchEventKind` are imported directly by
  the ledger, the order system and the market-data service. Import counts:
  `ledger` 42 `order_book` + 18 `match_result`, `order_system` 37 `order_book` +
  9 `match_result`, `market_data_system` 50 `market_data` + 20 `order_book`.
- **Market-data wire.** `market_data_system` calls
  `matchengine_raft::market_data::wire::encode` and uses the engine's
  `DepthLevel`; the 1,494-line wire module and its golden tests are the de
  facto shared format.
- **Engine gRPC surface.** The ledger and order system use the engine's
  generated `MatchEngineApiClient`/`EventServiceClient`, `decode_event_page`,
  `raft_addr_from_http` and `MatchEngineClient` rather than re-declaring the
  protobuf messages.
- **`Fixed` exactness.** The 18-scale integer type and its postcard/JSON
  encoding are the common numeric contract; the market-data history path
  formats it as canonical `DECIMAL(38,18)` text without `f64`.

## 4. Duplication inventory

Sizes are physical lines. Similarity is a normalized-line ratio (whitespace
stripped) and is only a guide; the risk column is the real argument.

| # | Component | Copies | Size | Evidence | Risk |
| --- | --- | --- | --- | --- | --- |
| 1 | Kubernetes `Lease` client | `ledger/src/lease.rs`, `market_data_system/src/history/lease.rs` | 878 + 830 | 0.94 normalized similarity, 762/828 lines matched; same acquire/renew/expiry/clock split | Two copies of failover timing; a renewal or clock fix must be applied twice |
| 2 | Raft gRPC transport | `ledger/src/network/grpc.rs` + `ledger/proto/ledger_raft.proto`; engine `network/grpc/client.rs` + `server.rs` + `proto/raft.proto` | 816 + proto vs 758 + 603 + proto | Same envelope, channel profiles, stream-append, snapshot staging and admin RPC, with a forked proto package (`matchengine.ledger.raft.v1` vs `matchengine.raft.v1`) | Keepalive, cancel, chunking and snapshot fixes land in one side only; the ledger transport is a near-fork |
| 3 | Console API and assets | `ledger/src/console.rs`, `match_engine/src/network/console.rs` | 1,547 + 1,109 | Node/cluster/replication schemas, action guard, transfer-leader/snapshot/purge-log; `app.css` 0.93, `index.html` 0.37, `app.js` 0.11 | Operator-facing fields drift; two UIs and two test suites |
| 4 | Action header guard | engine console, ledger console, `order_system/src/api.rs` | 3 copies | `action_headers_ok` duplicated at `console.rs:1014`, `ledger/console.rs:1476`, `order_system/api.rs:334` | A CSRF/origin fix can miss one service |
| 5 | Snapshot framing and atomic write | `ledger/src/store/state_machine.rs`, `match_engine/src/store/state_machine.rs` | 648 vs 1,417 | Magic, version, postcard meta/content, temp → fsync → rename → dir fsync, staging validation; engine v11, ledger v6 with v4/v5 readers | Durability or staging fixes are applied per crate; format helpers diverge |
| 6 | Domain enums in the control plane | `k8s_control_plane/src/model.rs` (2,170) | `AssetClass`, `FeeAssetPolicy`, `StpMode`, `AssetId` copied from `match_engine/src/order_book/fixed.rs`; string decimal checks in `validate.rs` | CRD admission can accept a value the engine later rejects (or the reverse) |
| 7 | Leader-aware clients | `match_engine/src/client.rs` (919, HTTP), `ledger/src/client.rs` (731, gRPC), `order_system/src/engine_grpc.rs` (618, gRPC) | Retry/backoff, leader cache, `ForwardToLeader`/`not leader` handling in three places | Three retry and timeout policies; one fix does not cover the others |
| 8 | Service lifecycle | 13 `fn now_ms` definitions (including test modules), five shutdown paths | Ledger binaries only wait on `ctrl_c`, with no SIGTERM drain; engine handles both | Container SIGTERM stops the ledger without a graceful drain; clock helpers drift |
| 9 | Fee/freeze estimates | `order_system/src/freeze.rs` (1,211) mirrors `docs/spot/FEE_DEDUCTION.md`; ledger settlement consumes the fee fields | Same fee-asset policy and notional math implemented twice | The desk estimate can diverge from the settled postings |
| 10 | Test harness | engine `tests/cluster/common.rs`; ledger tests use per-test directories/ports directly | Temp dirs, port offsets and `wait_secs` scaling are engine-only | Ledger tests are harder to run in parallel and flake under CI load |
| 11 | HTTP/logging stacks | actix + `env_logger` vs axum + `tracing` | Two middleware, error and probe styles | Inconsistent JSON errors, log fields and shutdown behavior |
| 12 | Lockfiles | five `Cargo.lock` files | Versions currently aligned | Five independent update paths; no repository-wide test/build command |

## 5. Build-weight evidence

`cargo tree -e normal` line counts:

| Build | Dependency lines | Notable engine-only baggage |
| --- | ---: | --- |
| `match_engine` | 706 | — |
| `ledger` | 745 | `actix-web`, `env_logger` enter only through `matchengine-raft` |
| `market_data_system` | — | `openraft`, `openraft-legacy`, `tonic`, `prost` enter only through `matchengine-raft` |
| `order_system` | — | `openraft` enters through both the engine and the ledger |

The cost is compile time, dependency/audit surface and accidental coupling, not
runtime behavior. A type-only crate would let the market-data service and the
control plane depend on the domain language without the engine's servers,
consensus and storage code.

## 6. Proposed shared crates

| Crate | Contents | Consumers | Effort | Risk | Payoff |
| --- | --- | --- | --- | --- | --- |
| `matchengine-types` | `Fixed`, `AssetId`, `AssetClass`, `FeeAssetPolicy`, `StpMode`, `SymbolConfig`, `OrderSide`, `VolumeUnit`, `FeeAsset`, fee bounds | all five | S | Low | Deletes the control-plane copies; lets market data depend on types only; prerequisite for the rest |
| `matchengine-marketdata-wire` | Wire structs, `encode`/`decode`, golden tests, `DepthLevel` | engine, market_data_system | S/M | Low | Market-data service stops linking the engine for the wire format |
| `matchengine-service` | `Lease` client, health/ready/metrics helpers, `now_ms`, SIGTERM+Ctrl-C shutdown, action-header guard | ledger, market_data_system, order_system, engine | M | Low–Medium | Removes the 94% lease copy, three guards and the ledger SIGTERM gap |
| `matchengine-client` | Leader-aware engine client (HTTP and gRPC), shared redirect/backoff, ledger client | ledger, order_system, market_data_system | M | Medium | One retry/leader policy; fewer typed error mappings |
| `matchengine-raftkit` | `LogStore<C>`, `StorageConfig`, `default_raft_config`, snapshot framing/atomic write/staging, gRPC transport + proto + channel profiles, admin RPC | engine, ledger | L | Medium–High (wire-coupled) | ~2.2k lines consolidated; one transport implementation |
| `matchengine-testkit` | Temp dirs, port offsets, `wait_secs`, node spawn, HTTP helpers | engine, ledger, order_system, market_data_system tests | S | Low | Parallel-safe tests; one timeout-scale contract |

## 7. Workspace strategy

- **Recommended: a root virtual workspace.** Add a repository-root `Cargo.toml`
  with `[workspace] members = [...]` and keep the five crates and processes
  independent. One `Cargo.lock`, one `cargo test --workspace`, one dependency
  version per crate, while per-crate CI jobs and release images stay as they
  are. This is a standalone commit with no code change.
- **Alternative: status quo plus path dependencies.** The shared crates work,
  but the repository keeps six lockfiles (the fuzz crate is separate) and no
  root command. Acceptable if the five-project layout is a hard requirement.
- **Not recommended: merging the services into one crate or one binary.** The
  deployment model is one process per role (engine per symbol, ledger voters,
  stateless BFF, market-data fan-out, operator), with independent release
  cadences and failure domains. Sharing libraries must not collapse that.

## 8. Sequencing

1. **Types and market-data wire.** No behavior change. Move the types, keep
   re-exports in `matchengine_raft::order_book` so existing imports keep
   compiling, then delete the control-plane copies.
2. **Service kit.** Move `Lease` first (highest similarity, lowest risk), then
   the action guard, `now_ms` and the shutdown helper. Add SIGTERM drain to the
   ledger binaries.
3. **Test kit.** Adopt it in the ledger tests, then the engine tests.
4. **Client kit.** Unify leader discovery and retry after the types crate
   exists.
5. **Raft kit last.** Do this after the #41b–#41e ledger performance work and
   any wire change, because the transport, snapshot staging and proto envelope
   are release-coupled. Keep the existing proto package names during the
   extraction so no voter needs a coordinated upgrade.

## 9. Non-goals

- Do not share the order book or matching logic; only the engine owns it.
- Do not merge the engine's market-data tap with the market-data service; they
  have different responsibilities (deterministic egress vs fan-out/history).
- Do not unify the console JavaScript; the views differ. Share the schema and
  the action guard only.
- Do not share the Kubernetes renderer; it is control-plane domain logic.
- Do not introduce a shared crate that forces the ledger to link the engine's
  HTTP server, console assets or market-data feed.

## 10. Recommendation

Start with `matchengine-types` and `matchengine-service`. They remove the most
duplicated lines at the lowest risk and do not touch the Raft wire. Add the
root virtual workspace in the same phase so the new crates get one lockfile and
one CI entry point. Defer `matchengine-raftkit` until the ledger wire is stable;
a transport refactor during an active wire change is the one extraction that
can cost more than it saves.
