# Delivery futures ledger and workers

`matchengine-delivery-ledger` implements COIN-M-style inverse (coin-margined), cash-settled
quarterly delivery futures. It is a separate OpenRaft group and release train from spot, perpetual
and options:

- **Wire v1 / snapshot v1** (`MRDLVSNAP`, `WIRE_VERSION = 1`, `SNAPSHOT_VERSION = 1`), codec
  `delivery-ledger`.
- **Copy-on-write snapshots:** capture takes an `Arc` reference under the apply lock, while
  canonical encoding and disk I/O run off-lock. An apply that overlaps the in-flight encode pays
  the copy-on-write expansion for the state it touches.
- **No funding.** Collateral, fees, margin, PnL, insurance and settlement are in the contract base
  coin; engine order fee rates are forced to zero and the ledger computes base-coin fees from the
  replicated contract spec.
- **Inverse math** in [`src/math.rs`](./src/math.rs): base-coin notional, tiered initial/maintenance
  margin with tax-bracket maintenance amount, harmonic entry price, signed inverse PnL, base-coin
  fees, liquidation/bankruptcy prices and settlement PnL/fees. All operations are checked and
  rounded up to base precision where collateral is reserved.
- **Contract lifecycle** (`Listed → Trading → CloseOnly → ExpiryHalt → Settling → Settled →
  Delisted`) with close-only reduction gates, expiry-halt order rejection and late-fill ignore
  after settlement.
- **Immutable settlement and paged settlement batches:** `SetContractStatus` drives expiry;
  `SettleDeliveryBatch` records the first valid settlement price/window/evidence, pages positions in
  deterministic user-id order, releases margin, applies inverse PnL and settlement fee, draws the
  insurance pool for deficits, records `shortfall`, never makes a user balance negative, and rejects
  a conflicting second price/epoch. Retries resume idempotently.
- **Perp-derived plumbing:** outbox/leases, conditionals/decisions, risk index, bridge transfer
  state, liquidation auction/ADL/backstop, D21 cross-cell router bindings/postings, per-cell read
  budget, leader-aware gRPC client and HTTP status/metrics listener (`/health`, `/ready`, `/metrics`,
  `/console/`).

## Binaries

| Binary | Role |
|---|---|
| `delivery-ledger` | Raft voter, gRPC `LedgerApi` and HTTP status/metrics/console listener. Loads `contracts.json` from `--bootstrap-contracts`, joins `--members`, applies `--user-range`, and exposes snapshot, WAL fsync and read-budget flags. |
| `delivery-cli` | Admin/read CLI for contracts, accounts, positions, risk, orders, outbox, insurance, bridge transfers, settlement batches and status. |
| `delivery-dispatcher` | Sole engine writer for delivery intents. Claims bounded outbox pages under a replicated lease, reads the claimed orders with one batched `GetOrders` RPC, caches immutable contract→target mappings, coalesces per target into engine batches, forces zero engine fee rates and commits bind/reject/cancel results. |
| `delivery-ingestor` | Streams ordered engine events and applies fills/cancels to the ledger. Supports one target or a multi-target `--ingest target=engine_addr=engine_id=contract` set with per-target cursors. |
| `delivery-bridge` | Collateral bridge between the spot escrow user and delivery base-coin account; `run`, `deposit`, `withdraw`, `status`, `list` and `reconcile`. Spot/delivery legs are idempotent and resumable, and the ledger-side backing gate blocks unbacked risk. |
| `delivery-mark` | Off-ledger index/mark publisher and rolling settlement-window service. V1 publishes `mark = index` with funding/basis fields pinned to zero; `--live` reads Binance spot quotes (for example `BTCUSDT` as the USD proxy) and on fetch failure publishes an unhealthy mark carrying the error (never the configured `mockIndex`) without checkpointing it. Offline mode without `--live` publishes deterministic `mockIndex` marks. Maintains a 1,800-sample/30-minute one-second arithmetic mean and serves `/v1/marks`, `/v1/mark/{contract}` and `/v1/settlement/{contract}`. Routine per-tick checkpoint/publish progress logs at `DEBUG`; startup/shutdown, recovery and unhealthy/failure transitions remain `INFO`/`WARN`. |
| `delivery-expiry` | Multi-contract lifecycle driver: `CloseOnly` at cutoff, `ExpiryHalt`, working-order cancel/force-expire, settlement via `delivery-mark` (or optional static lab/DR fallback) and paged `SettleDeliveryBatch`, then `Delisted` after retention. Fails closed when no healthy settlement source exists. |
| `delivery-liquidator` | Mark-price liquidation proposer: reads live marks and bounded risk-index pages, submits inverse partial-first reduce-only auction decisions, and stops at `ExpiryHalt`/later phases. The ledger validates health/mark epoch and owns bankruptcy, ADL/backstop and insurance records. |
| `delivery-worker-supervisor` | Runs the per-cell stateless worker children from a rendered `workers.json`, restarts failed children with bounded backoff, rolls child changes in batches, and exposes `/health`, `/ready` and `/processes`. |

A rendered worker list is a JSON object of the form:

```json
{"workers":[{"name":"btc-dispatcher","binary":"/usr/local/bin/delivery-dispatcher",
  "args":["--ledger-addr","delivery-btc:7500","--engine","1=engine:21001=1"]}]}
```

## Commands

```bash
cargo test --manifest-path delivery_ledger/Cargo.toml --locked
cargo clippy --manifest-path delivery_ledger/Cargo.toml --all-targets -- -D warnings
cargo run --manifest-path delivery_ledger/Cargo.toml --bin delivery-ledger -- \
  --id 1 --api-addr 127.0.0.1:7500 --raft-addr 127.0.0.1:7501 --init
cargo run --manifest-path delivery_ledger/Cargo.toml --bin delivery-cli -- \
  --delivery-addr 127.0.0.1:7500 contract --contract 1
cargo run --manifest-path delivery_ledger/Cargo.toml --bin delivery-mark -- \
  --ledger-addr 127.0.0.1:7500 --contract 1 --symbol BTCUSD --listen 127.0.0.1:7505
cargo run --manifest-path delivery_ledger/Cargo.toml --bin delivery-worker-supervisor -- \
  --config delivery-workers.json --supervisor-addr 127.0.0.1:9090
```

The gRPC API uses zero-copy `Bytes` protobuf envelopes and a bounded pooled postcard buffer path
through `matchengine-ledger-kit` (wire v1/snapshot v1 unchanged; additive `WaitOrders` waits on
the applied-sequence watch for per-order completion predicates, and `GetOrders` batches up
to 4096 order ids in one state lock over existing postcard view types, with
bounded-concurrency single-read fallback on older voters); `RAFT_CORE_WORKERS` optionally
runs OpenRaft on a dedicated runtime (unset/`0` keeps the shared runtime). The #41c measurements
are in [`docs/PERFORMANCE.md`](../docs/PERFORMANCE.md#ledger-zero-copy-codec-buffer-pool-and-dedicated-runtime-41c-2026-12-22).

Bootstrap ConfigMap JSON uses camelCase fields (`contract`, `target`, `symbolId`, `base`, `quote`,
`multiplier`, `expiryTs`, `lastTradeTs`, `settlementTs`, `minSettlementSamples`, `marginTiers`,
`status`, `contractType`, `displayAlias`, `mockIndex`, …); see [`src/bootstrap.rs`](./src/bootstrap.rs).
The full platform wiring is in [`docs/delivery/DELIVERY_FUTURES_DESIGN.md`](../docs/delivery/DELIVERY_FUTURES_DESIGN.md)
and the [delivery docs index](../docs/delivery/README.md).

## Implemented read keys

`contract:<id>`, `position:<user>:<contract>`, `positions:<user>`, `account:<user>:<asset>`,
`hold:<id>`, `mark:<contract>`, `contract_risk:<contract>`, `risk:<user>:<contract>[:mark]`,
`liquidations:<contract>:<mark>:<limit>`, `settlement:<contract>`,
`settlement_records:<contract>:<limit>`, `orders:<user>:<limit>`, `outbox`, `insurance:<pool>`,
`bridge_stats`, `target:<target>`, `cluster`, `stats`, `state_hash`.
