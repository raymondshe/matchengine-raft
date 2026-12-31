# AGENTS.md

Agent operating guide. Detailed contracts live in crate READMEs and `docs/`; keep this file short.

## Rules
- **All functions should be covered by unit test.** Please make the test coverage by function point 100%
- **Do not commit unless the user explicitly asks.** Leave changes in the working tree and summarize them.
- **Please use operator public API to roll out new images onto OrbStack lab and deploy new feature to it. If it can't, we'd rather implement those features.**
- **Before any commit, run the local CI matrix for touched crates and fix failures** (full matrix
  `.github/workflows/ci.yml`). Include `--locked` where CI uses it, Rust 1.95.0 checks (`rustup run
  1.95.0 cargo check --all-targets --locked` for `shared/`, `match_engine/`, `k8s_control_plane/`,
  `delivery_ledger/`),
  `python3 scripts/check-docs.py`, `python3 scripts/check-pins.py` and `git diff --check`. CI sets
  `MATCHENGINE_TEST_TIMEOUT_SCALE=2` for engine tests.
- **Respect rollout contracts.** No mixed-version rolling upgrades for the engine or perp/options
  ledgers; upgrade all voters together or stop the group. Appended variants: roll workers off,
  upgrade every voter, then start workers.

  | Component | Wire | Snapshot | Compatibility / rollout |
  | --- | --- | --- | --- |
  | Engine | market-data **v7** | **v11** | v11 rejects older files; wipe pre-change dev `--data-dir`. Raft/gRPC payloads are version-coupled. |
  | Spot ledger | **v10** | **v14** | See `ledger/README.md` for the append-only roll. |
  | Perp ledger | **v8** | **v9** | `MRPPSNAP`; unreadable by older voters. |
  | Options ledger | **v3** | **v5** | `MROPTSNP`; separate schema/release train. |
  | Delivery ledger | **v1** | **v1** | `MRDLVSNAP`; separate schema/release train; upgrade all voters and workers together or stop the group. |

- **Track lockfiles** (never gitignore `Cargo.lock`). `scripts/check-pins.py` requires 40-hex Action
  SHAs, digest-pinned Dockerfile bases and top-level `contents: read`.
- **Sync doc facts:** `scripts/check-docs.py` derives CRD totals, versions and order routes from
  code/manifests and checks READMEs, `AGENTS.md`, control-plane docs, badges and
  `docs/API_REFERENCE.md`; keep EN/CN counts/badges aligned. Product docs live in
  `docs/{spot,perp,options}/`, platform docs in `docs/`; relative links. Trust code and crate
  READMEs over design/history prose.

## Commands

All Rust crates are edition 2024; keep them Rust 1.95-compatible. Run in a crate directory or with
`--manifest-path <crate>/Cargo.toml`. Engine paths (`src/`, `tests/`, `benches/`, `fuzz/`, `proto/`)
are relative to `match_engine/`; scripts are in `scripts/`. OrbStack tools live in
`/Applications/OrbStack.app/Contents/MacOS/xbin/`.

Standard per crate: `cargo fmt [--all] -- --check`, `cargo clippy --all-targets -- -D warnings`,
`cargo test` (add `--locked` where noted). Additions:

- `shared/`: use `--manifest-path shared/Cargo.toml`; clippy `--workspace --all-targets --locked`; test `--workspace --locked`.
- `match_engine/`: `cargo test --test cluster` focuses tests; bench gates `cargo bench --locked --bench apply_path|book_replay|replay_mix -- --check`; async-wal/profiling/fuzz jobs per CI.
- `ledger/`: optional benches `wire`, `apply_batch`, `accounts`/`grpc_accounts` (`--features bench-support`); `perp_ledger/`: SLO bench `positions` with `PERP_SLO_CHECK=1` (see CI).
- `options_ledger/`, `delivery_ledger/`, `order_system/`, `market_data_system/`: test `--locked` (order drain test; market_data `aeron,aeron-precompiled` feature test when touching Aeron).
- `k8s_control_plane/`: test `--locked`; render the four kustomize targets CI checks for manifest changes.
- `trading_terminal/`: `npm run check`, `npm test`, `npm run build`.

Local run: from `match_engine/`, `cargo run --bin matchengine-raft -- --id 1 --http-addr 127.0.0.1:21001` (gRPC `port + 1000`; single-node init `POST /init -d '[]'`). `RAFT_WAL_FSYNC_MS`: unset = no fsync and binary `min_voters = 4`; `0` = every append; `N` = periodic; `--async-wal` needs `--features async-wal` and `RAFT_WAL_FSYNC_MS=0` (demos set `0`). Scripts/walkthroughs: `scripts/test-cluster.sh`, `scripts/orbstack-cluster.sh`, `scripts/demo-*.sh`, `docs/RUNBOOK.md`, `docs/ORBSTACK_LAB.md`.

Docs site: `python3 scripts/generate-rust-docs.py` builds rustdoc for every crate and renders the trader-facing REST, public WebSocket, private WebSocket and Binance-compatibility pages plus the source route catalogue into `../docs/{rust,api}` (GitHub Pages). Use `--skip-rustdoc`, `--skip-api` or `--skip-build` while editing docs.

## Invariants and gotchas

- **Engine:** one symbol per process/cluster; wrong symbols rejected at edge and in `apply`. `apply` never reads a clock (intake stamps `Order.timestamp`; event time `(log_index, ordinal)`); prices/fees use 18-scale `Fixed` (`exact_*` accessors; engine holds no balances). `execute_order` is the full lifecycle, `place_order` returns fills; makers keep identity; `Order::new` has `id: 0`; stops are off-book; rejected orders consume a sequence and emit `rejected`; `resting_volume` is authoritative. Market-data tap runs off the matching path (bounded `try_send`; GAP on overflow). Peer transport is gRPC on `port + 1000`; the HTTP/gRPC edge is plaintext/unauthenticated by design. See `docs/MATCHING.md`, `docs/ORDER_TYPES_V11.md`, `docs/STORAGE.md`, `docs/MATCH_RESULTS.md`, `docs/API.md`.
- **Ledgers/products:** separate OpenRaft group/schema/release train per ledger; intents/outbox/leases/settlement stay ledger-side. Spot ships the #38a PostgreSQL migrations and async projector with transactional batches/checkpoint (`ledger/README.md`, `docs/spot/LEDGER_RAFT_IMPLEMENTATION.md` §6); journal rebuild, lag metrics, reconciliation and DB failover (#38b–#38e/#39c) and a clearing-policy service remain open. Perp mark is off-ledger and a full close releases the entire margin claim (`perp_ledger/README.md`). Options is options-native, one contract per engine target in V1, copy-on-write state, off-ledger pricer/risk workers (`options_ledger/README.md`). Delivery futures are inverse, base-coin-margined and no-funding; `delivery_ledger/` ships the ledger and off-ledger dispatcher/ingestor/bridge/mark/expiry/liquidator/supervisor workers, with `DeliveryLedgerService` cells in the control plane (`delivery_ledger/README.md`, `docs/delivery/README.md`). Order BFF is stateless, ledger-only by default (`--order-entry inline` migration fallback), fails closed on missing shared NATS listen keys in multi-replica mode, shares rate/socket caps, drains `/ready` 503 while `/health` 200, closes private sockets `1012` and uses PDB `maxUnavailable: 1` (`order_system/README.md`, `docs/ORDER_SYSTEM_HPA_PLAN.md`).
- **Control plane:** the Lease-elected operator reconciles the **seventeen control-plane CRDs** (plus auxiliary `MarketDataRegistration` and operator-written `LiveContract`), renders workloads/PDB/NetworkPolicy/ConfigMap/Ingress and rolls one pod at a time with readiness/quorum/release/capacity gates (`k8s_control_plane/README.md`, `docs/KUBERNETES_CONTROL_PLANE.md`, `docs/CONTRACT_BILLBOARD.md`, `docs/ETCD_STORAGE.md`).
- **Market data/terminal/shared:** `market_data_system/` is the separate Aeron/NATS/JSONL WebSocket and TDengine history service (`rusteron =0.2.13` pin; `docs/MARKET_DATA_*.md`). `trading_terminal/` is a pure React/TS SPA with one `/md/ws` and one private socket. Keep product wire/snapshot schemas local, not in `shared/` (`docs/SHARED_COMPONENTS.md`).
- **Tests:** unique temp data dirs (never `/tmp/matchengine-raft`); ports in `match_engine/tests/cluster/common.rs` (keep ranges disjoint; `MATCHENGINE_TEST_PORT_OFFSET=N` for parallel runs); kill leftovers with `./scripts/test.sh kill`. External tests are gated by features/env/`#[ignore]` (`NATS_URL`, `TDENGINE_URL`, `aeron`, `async-wal`, `profiling`). Preserve snapshot-test policy assumptions (`LogsSinceLast(10)`, `max_in_snapshot_log_to_keep = 0`), the exact `LinearizableReadError` assertion and post-`/init` leader polling. Replay cases (`tests/replay/run-all.sh`) are manual; fuzz builds nightly; see `docs/TESTING.md`.

## Documentation

Start from `README.md` / `README_CN.md`, crate READMEs and `docs/PROJECT_STRUCTURE.md`. `docs/TESTING.md` and `docs/RUNBOOK.md` cover tests/operations; `docs/PERFORMANCE.md` owns benchmarks; `docs/API_REFERENCE.md` owns product HTTP/WS (`docs/API.md` the engine API). `TODO.md` is the live priority queue; `docs/HISTORY.md` records completed work. Point-in-time design/review/audit docs (`docs/AERON_SOLUTION.md`, `docs/THIRD_PARTY_INVESTIGATION.md`, `docs/*_REVIEW.md`) are historical, not current contracts.
