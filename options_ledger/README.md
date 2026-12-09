# ♾️ Options service — ledger

> **Top-level service:** Options · **Shared peers:** [Spot](../README.md#spot-service) ·
> [matching engine](../match_engine/README.md) · [market data](../market_data_system/README.md) ·
> [order entry](../order_system/README.md) · [trading terminal](../trading_terminal/README.md) ·
> [control plane](../k8s_control_plane/README.md)

The options ledger is the product-specific state machine for the options service. It owns option
contracts, USD collateral and holds, signed positions, premium/margin reservation, the engine write
outbox, and deterministic expiry settlement. It is a **separate crate, process, Raft group, wire
version and snapshot version** from the spot ledger: the two services roll independently, and spot
funds enter or leave options only through the idempotent collateral bridge.

V1 is **European, cash-settled**, with the QQQ/USD reference shape (100 shares per contract, USD
premium and settlement). Pricing and risk are **off-ledger**: a pricer publishes a replicated risk
policy and mark checkpoint, and the ledger only consumes those numbers. Longs pay premium in full;
shorts post stress-based initial/maintenance margin with policy leverage caps (5× standard / 8×
market maker proposed); premium is never the margin base. See
[`docs/options/OPTIONS_SYSTEM_DESIGN.md`](../docs/options/OPTIONS_SYSTEM_DESIGN.md) and
[`docs/options/OPTIONS_MARGIN_AND_LEVERAGE.md`](../docs/options/OPTIONS_MARGIN_AND_LEVERAGE.md).

**Status:** the V1 ledger slice is implemented and tested — contracts and declarative bootstrap,
risk policy/checkpoint/mark, collateral and the spot bridge, premium/IM reservation, the replicated
submit/cancel/amend outbox with leases, the dispatcher (sole engine writer) and ordered ingestor,
fills into signed positions with premium/margin accounting, margin quotes and account risk, and
paged deterministic expiry settlement with insurance/shortfall accounting. The remaining product
slices are the off-ledger pricer/risk service, order-entry BFF integration, the chain-first terminal
and the `OptionLedgerService` control-plane CRD; their contracts are in `docs/options/`.

## 🗺️ Service map

| Piece | What it does | Where |
|---|---|---|
| **`options-ledger`** | Raft state machine: contracts, USD collateral/holds, positions, risk checkpoints, intents/outbox, expiry settlement, bridge transfers | this README |
| **`options-dispatcher`** | Sole engine writer. Claims pending submit/cancel/amend records under a replicated lease, groups by target and coalesces one engine `Batch` | this README |
| **`options-ingestor`** | Ordered fill/lifecycle ingestion (`ApplyOptionEvents`); one loop per target in `--ingest` multi-target mode | this README |
| **`options-bridge`** | Spot escrow ↔ option collateral worker: deposit, withdraw, reconcile, stuck-transfer reporting and the `bridge_not_backed` gate | this README |
| **`options-cli`** | Contract/account/position/risk/settlement admin, membership, stats, state digest and pending-outbox reads | this README |
| **Matching engine** | Executes the option order as a normal limit/market engine order; one unchanged engine/Raft group per contract | [`match_engine/`](../match_engine/README.md) |
| **Spot ledger** | Source of collateral; `Deposit`/`Withdraw` move USDT through the bridge escrow user | [`ledger/`](../ledger/README.md) |
| **Order entry BFF** | Reserves premium/IM with `PlaceOptionIntent`, returns a durable intent, then the dispatcher submits it | [`order_system/`](../order_system/README.md) |

## 🔄 Lifecycle at a glance

```text
spot USD/USDT
   │ options-bridge deposit (idempotent, replicated transfer table)
   ▼
option collateral ── PlaceOptionIntent (premium for buys, stress IM for sells; submit outbox)
   │                         │
   │                         ├─ options-dispatcher (sole engine writer; ClaimOutbox lease)
   │                         │    └─ engine Batch (Place/Cancel/Amend)
   │                         │         └─ BindOptionOrder
   │                         ▼
   │                  options-ingestor (ordered engine events)
   │                         └─ ApplyOptionEvents
   ▼
signed position + premium/margin accounting
   └─ SettleExpiryBatch ──► intrinsic cash settlement, margin release, insurance/shortfall
```

- **Buy:** the premium plus fee is reserved in the user's available collateral and consumed on fill.
  A long position carries no margin.
- **Sell:** stress-based initial margin plus fee is reserved; the position keeps the margin and
  releases it proportionally on a partial close or in full at settlement.
- **Reduce-only:** closes/reduces without new initial margin and cannot flip the position; sibling
  reduce-only working volume is reserved through a derived index.
- **Risk gates:** a stale/missing checkpoint blocks new short risk (a paid-in-full buy still works),
  an explicit under-backed bridge observation blocks new risk, and a close-only target allows only
  cancels/reductions.

## ♾️ The ledger

- **Raft/WAL:** the shared `matchengine-raft` segmented `LogStore` plus one apply task. WAL fsync
  defaults to every append; `--wal-fsync-ms N` batches it. `--snapshot-logs`,
  `--snapshot-interval-ms` and `--max-snapshot-bytes` control snapshots.
- **Wire v1 / snapshot v1:** versioned postcard commands/responses and an independent snapshot
  format (`MROPTSNP`, version 1). The option schema is not the perp schema; there is no
  mixed-version rolling upgrade across the spot or perpetual trains.
- **Contract:** `OptionContractSpec` with target/symbol ids, underlying/quote/settlement/premium
  assets, multiplier (100 for the QQQ reference), strike, right (call/put), European exercise, cash
  settlement, expiry/last-trade/settlement timestamps, tick/lot/min/max/position/exercise caps,
  price band, max leverage, fee rates and insurance pool. V1 enforces **one contract per engine
  target**.
- **Risk policy:** per underlying — standard/market-maker leverage caps, IM/MM floor rates and
  buffers, optional short-notional/short-contract/open-interest caps, close-only/liquidation health
  thresholds, and checkpoint max age.
- **Risk checkpoint:** per underlying — underlying price, epoch and one mark per contract with
  `mark`, `iv`, `stress_im_per_contract` and `stress_mm_per_contract`. Placements that need margin
  are rejected with `stale_risk`/`risk_checkpoint_missing` outside the policy window.
- **Margin:** `N = max(S, K) × multiplier × contracts`;
  `IM = ceil(im_buffer × max(stress_im × q, im_floor × N, N / L_max))`;
  `MM = ceil(mm_buffer × max(stress_mm × q, mm_floor × N))`. The quote endpoint returns premium,
  notional, IM/MM, fee, required hold, effective leverage, max contracts and the risk epoch.
- **Outbox:** `PlaceOptionIntent` / `CancelOptionIntent` / `AmendOptionIntent` append a pending
  outbox record in the same replicated entry as the collateral/position mutation. `ClaimOutbox`
  takes a replicated lease (1–300 s), the dispatcher writes the engine, then `BindOptionOrder`
  seals the engine sequence. A full fill retires a pending cancel/amend; cancels and binds are
  idempotent under deterministic client keys.
- **Fills:** one engine fill event per taker is applied atomically for both sides. The ledger moves
  premium from the buyer's hold to the seller, books fees, updates signed positions and releases or
  keeps margin. Dedupe is by `(target, log_index, ordinal)` with a bounded seen-fill ring.
- **Expiry settlement:** `SettleExpiryBatch` requires the contract to be past `expiry_ts` and to
  have no non-terminal orders, records one immutable `ExpirySettlement` per epoch, then settles
  positions in user order with `max_positions` paging (`0` = all). Longs receive intrinsic value;
  shorts release margin, pay with available collateral, draw the insurance pool for any shortfall,
  and any remainder is recorded as `shortfall` — a user balance never goes negative. A settled
  position reads as `null`, and the contract status becomes `settled`.
- **Bridge:** a replicated transfer table with `pending`/spot-source/spot-destination/options-applied
  states, per-user history, liability/backing reads and a `bridge_not_backed` gate. Reconciliation
  compares the spot escrow balance with total option collateral liability.
- **Retention:** terminal orders are capped at 100,000, bridge transfers at 10,000, and seen fills
  are a 1,000,000-entry ring; event cursors advance with committed ingestion. Snapshot v1 carries
  the retained tables plus the derived indexes rebuilt on load.

## 🔌 API

The gRPC service is `matchengine.options.v1.LedgerApi` (`proto/ledger.proto`), versioned postcard
payloads. Writes are leader-routed; reads accept `min_seq` for read-your-writes and may target a
follower. `SubmitBatch` accepts 1..=128 non-nested commands as one caller batch.

JSON reads (`Read`) include:

- `contract:<id>`, `contracts` (via stats/bootstrap)
- `account:<user>:<asset>`, `positions:<user>`, `position:<user>:<contract>`
- `risk:<user>:<contract>`, `contract_risk:<contract>`, `mark:<contract>`
- `margin_quote:<user>:<contract>:<side>:<price>:<volume>:<reduce_only>:<margin_mode>:<leverage>:<now_ms>`
- `settlement:<contract>`, `settlement:<contract>:<user>`, `settlements:<user>`
- `order:<order_id>`, `order_by_sequence:<target>:<sequence>`, `outbox:<limit>`, `target:<target>`
- `insurance:<pool>`, `bridge:<transfer_id>`, `bridges:user:<user>:<limit>`,
  `bridges:pending:<limit>`, `bridges:<state>:<limit>`, `bridge_stats`, `bridge_liability:<asset>`,
  `bridge_backing:<asset>`
- `stats`, `cluster`, `state_hash` / `state_digest`

`options-ledger --status-addr` serves `GET /health`, `/ready` and `/metrics`; metrics include Raft
state, `options_state_seq`, account/hold/contract/position/order/settlement counts, outbox and lease
counts, insurance and bridge gauges, submit coalescing counters and `AwaitPending` counters.

## ▶️ Run

Start one ledger voter, initialize it and configure the reference contract:

```bash
options-ledger --id 1 --api-addr 127.0.0.1:7200 --raft-addr 127.0.0.1:7201 --init \
  --bootstrap-contracts ./contracts.json

options-cli set-risk-policy --underlying QQQ --max-leverage-standard 5 \
  --max-leverage-market-maker 8 --im-floor-rate 0.05 --mm-floor-rate 0.03 \
  --im-buffer 1 --mm-buffer 1 --max-risk-age-ms 5000

options-cli set-risk-checkpoint --checkpoint ./checkpoint.json
options-cli quote --user 7 --contract 1 --side sell --price 100 --volume 1
options-cli settle-expiry --contract 1 --epoch 1 --settlement-price 600 \
  --evidence qqq-close
```

Run the write/apply workers against one engine target:

```bash
options-dispatcher --ledger-addr 127.0.0.1:7200 \
  --engine 1=127.0.0.1:21001=1

options-ingestor --ledger-addr 127.0.0.1:7200 \
  --ingest 1=127.0.0.1:21001=1=1
```

Move collateral through the spot bridge (defaults: spot ledger `127.0.0.1:7000`, option ledger
`127.0.0.1:7200`, escrow user `u64::MAX`, asset `USDT`):

```bash
options-bridge deposit  --user 7 --amount 1000 --external-ref 1
options-bridge withdraw --user 7 --amount 100 --external-ref 2
options-bridge run       # process pending transfers and reconcile
options-bridge reconcile # print one backing report
```

The ledger binary also renders `--init` from `--members id=raft_addr,...` and bootstraps contracts
from `--bootstrap-contracts`, so the control plane can start a managed cell without a separate
admin call. Bootstrap is idempotent: a contract that already exists is skipped.

## 🧪 Tests

From `options_ledger/`:

- `cargo test` — 22 library/unit tests plus four integration suites:
  - `options_e2e.rs`: single-voter collateral → intent → claim/lease → bind → fill → cancel →
    paged expiry settlement, snapshot reopen, bootstrap idempotence, idle-dispatcher
    `AwaitPending` (no write), and backup/restore state-digest parity.
  - `options_pipeline.rs`: a real match engine, dispatcher and ingestor turn option intents into
    positions, amend through the engine, release holds on cancel, and settle at expiry.
  - `options_ha.rs`: three-voter leader kill and one-to-three voter growth with the leader-aware
    client, replicated claims and `SubmitBatch`.
  - `options_bridge.rs`: deposit/withdraw exactly-once, crash recovery after each spot leg,
    reconciliation and the under-backed risk gate.
- `cargo fmt --all -- --check`
- `cargo clippy --all-targets -- -D warnings`

`options-ledger --status-addr` and the real binary SIGTERM path are covered by `tests/status.rs`.
