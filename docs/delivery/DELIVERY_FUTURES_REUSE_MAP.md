# Delivery futures source-code reuse map

> **Status (2026-12-21): V1 implemented.** This map records the source-code reuse behind the landed
> delivery-futures V1 (ledger, workers, BFF, terminal and control plane); remaining slices are
> tracked in [`README.md`](./README.md#remaining-work). It maps each delivery-futures module to the
> existing Matchengine source it should depend on, copy, or adapt.
> The design is in [`DELIVERY_FUTURES_DESIGN.md`](./DELIVERY_FUTURES_DESIGN.md); product mechanics
> and the perpetual/options comparison are in
> [`DELIVERY_FUTURES_SURVEY.md`](./DELIVERY_FUTURES_SURVEY.md). Paths below are relative to the
> repository root. "Copy" means start from the existing file and rename/adapt types; "reuse" means
> depend on the existing crate/module unchanged; "new" means no direct source exists.

## 1. Reuse strategy in one page

Delivery futures are closest to **perpetual** for ledger/outbox/engine/liquidation/risk plumbing
and closest to **options** for expiry lifecycle, paged settlement, worker supervision, packed engine
sharding and listing automation. The recommended implementation therefore:

1. **Reuses unchanged:** `shared/ledger-kit`, `shared/service`, `match_engine`, order-system shared
   engine/routing/private-stream/rate-limit infrastructure, market-data discovery/mark-source
   plumbing, control-plane operator lease/render/status patterns, and the existing spot bridge.
2. **Copies/adapts from `perp_ledger/`:** ledger state machine, outbox/leases, dispatcher, ordered
   ingestor + D21 router, bridge binding, mark service, liquidation worker, API/client/status/
   snapshot/wire/CLI — changing linear/USDT/funding assumptions to inverse/base-coin/no-funding and
   adding contract status/settlement.
3. **Copies/adapts from `options_ledger/`:** expiry phase driver, contract status state machine,
   immutable settlement record + paged settlement, source-quorum helper, dynamic target file,
   worker supervisor, retention/archive patterns; and from options control plane: packed supervisor
   engine grouping, listing planner, `LiveContract`/`MarketDataRegistration` projections.
4. **Adds new:** `delivery_ledger/src/math.rs` (inverse formulas), delivery contract/status/
   settlement types, delivery mark formula + 30-minute settlement window, `delivery_flow.rs`,
   delivery control-plane model/renderer/listing policy, delivery market-data/terminal surfaces.
5. **Keeps product schemas local** (`wire v1`, snapshot magic `MRDLVSNAP` v1, proto package
   `matchengine.delivery.v1`); never adds product wire/snapshot types to `shared/`. Shared
   extraction is limited to product-agnostic helpers (optional worker supervisor/quorum helper
   extraction after the first slice).

## 2. Proposed new crate layout

```text
delivery_ledger/
  Cargo.toml
  build.rs
  proto/ledger.proto                 # package matchengine.delivery.v1; copied from perp proto
  README.md
  src/
    lib.rs                           # Raft type config, exports (copy perp/options lib.rs)
    types.rs                         # DeliveryContractSpec/status/settlement/position/commands/events (adapt perp types.rs + options status/settlement patterns)
    math.rs                          # NEW: inverse notional/PnL/entry/margin/liquidation/bankruptcy/fees
    state.rs                         # copy/adapt perp_ledger/src/state.rs; remove funding; add status/settlement
    state/tests.rs                   # adapt perp state tests + inverse/settlement tests
    wire.rs                          # WIRE_VERSION=1, codec "delivery-ledger" (copy perp/options wire.rs)
    api.rs                           # gRPC LedgerApi; copy perp api.rs, proto package renamed
    network/mod.rs                   # copy perp network/mod.rs
    network/grpc.rs                  # copy perp network/grpc.rs
    client.rs                        # copy perp client.rs; rename types; add settlement/status reads
    submit.rs                        # copy perp submit.rs; bind DeliveryCommand/Response
    read_budget.rs                   # copy perp read_budget.rs (or later extract shared)
    bootstrap.rs                     # copy perp bootstrap.rs -> contracts.json; copy options hot-reload
    targets.rs                       # copy options targets.rs for dynamic contract targets/rollover
    bridge.rs                        # copy perp bridge.rs; asset = base coin; shared bridge worker
    dispatch.rs                      # copy perp dispatch.rs; rename; zero engine fees; targets reload
    ingest.rs                        # copy perp ingest.rs + D21 router; rename; contract status guards
    mark.rs                          # copy/adapt perp mark.rs; delivery SMA30 basis + settlement window
    liquidation.rs                   # copy/adapt perp liquidation.rs; inverse sizing/decision ids
    expiry.rs                        # copy/adapt options expiry.rs; delivery phase driver + settlement source
    risk.rs                          # copy options risk.rs SourceSample/quorum_price (or shared helper)
    status.rs                        # copy perp status.rs; delivery metrics/console
    store/mod.rs                     # copy perp store/mod.rs
    store/state_machine.rs           # copy perp state machine; snapshot magic MRDLVSNAP v1
    bin/
      delivery-ledger.rs             # copy perp-ledger.rs
      delivery-dispatcher.rs         # copy perp-dispatcher.rs
      delivery-ingestor.rs           # copy perp-ingestor.rs
      delivery-bridge.rs             # copy perp-bridge.rs
      delivery-mark.rs               # copy/adapt perp-mark.rs
      delivery-expiry.rs             # copy/adapt options-expiry.rs
      delivery-liquidator.rs         # copy/adapt perp-liquidator.rs
      delivery-worker-supervisor.rs  # copy options-worker-supervisor.rs (or shared extraction)
      delivery-cli.rs                # copy perp-cli.rs / options-cli.rs
```

Also proposed:

- `order_system/src/delivery_flow.rs` — copy/adapt `perp_flow.rs` for inverse holds/margin/mark gate/
  contract status/expiry reads; new target fields in `state.rs`/`main.rs`; optional
  `delivery_api.rs` for `/delivery/v1` and later `/dapi/v1`.
- `k8s_control_plane`: `DeliveryLedgerService` model/CRD/render copied from `PerpLedgerService` plus
  options worker supervisor/listing/LiveContract patterns; update `check-docs.py`/counts.
- `market_data_system`: delivery mark source + contract status/settlement fields; terminal delivery
  workspace (reuse perp UI components).

## 3. Directly reused dependencies (no copy)

| Existing path | Use in delivery | Notes |
|---|---|---|
| `shared/ledger-kit/src/wire.rs` | Versioned postcard `WireCodec` | `delivery_ledger/src/wire.rs` uses `WireCodec::new("delivery-ledger")` |
| `shared/ledger-kit/src/submit.rs` | Submit coalescer / group commit | Bind `DeliveryCommand`/`DeliveryResponse` via `SubmitCommand`/`SubmitResponse` |
| `shared/ledger-kit/src/grpc_client.rs` | Keepalive/timeouts/channel profile | Reuse in all delivery clients/workers |
| `shared/ledger-kit/src/api.rs` | API addr/forward status helpers | Reuse in `api.rs`/status |
| `shared/ledger-kit/src/bridge.rs`, `bridge_cli.rs` | Idempotent spot↔product bridge worker/CLI | Asset is base coin; no bridge state-machine copy |
| `shared/ledger-kit/src/bootstrap.rs` | Snapshot timer helper | Reuse in `delivery-ledger` binary |
| `shared/ledger-kit/src/network.rs`, `raft_grpc.rs` | Shared Raft/gRPC transport | Reuse via delivery network module |
| `shared/service/src/retry.rs` | `Backoff`, `FailureLog` | Reuse in workers/routers/BFF feed |
| `shared/service/src/lib.rs` | Lease/shutdown/now_ms/HTTP helpers | Reuse; delivery lease is replicated in ledger state |
| `match_engine/` | Matching engine + order book + event log + gRPC | **No change.** Configure one symbol per contract; engine fee rates zero; ledger computes fees |
| `order_system/src/{engine_grpc.rs,routing.rs,freeze.rs,private_assets.rs,private_events.rs,private_stream.rs,rate_limit.rs,load_shed.rs,shared_kv.rs}` | BFF shared infrastructure | Reuse; add `Product::Delivery` branches where exhaustive product enums match |
| `market_data_system/src/{mark_source.rs,discovery_k8s.rs,options_lifecycle.rs,config.rs,protocol.rs,server.rs}` | Public mark/feed/discovery/stream infrastructure | Reuse patterns; add delivery mark/contract fields and `LiveProduct::Delivery` |
| `k8s_control_plane/src/{operator.rs,feed.rs,render.rs,api.rs,gui.rs,store.rs,backup.rs,dryrun.rs,provision.rs,billboard.rs,crd.rs}` | Operator lease/actuation, catalog/render/status, LiveContract/feed | Reuse patterns; add `DeliveryLedgerService`/`LiveProduct::Delivery`/renderer/planner |
| `ledger/` (spot) | Collateral source for bridge; `Deposit`/`Withdraw` external refs | **No change**; reserve base-coin spot asset and escrow user |

## 4. Perpetual source reuse (copy/adapt)

| Existing path | Action | Delivery changes |
|---|---|---|
| `perp_ledger/src/types.rs` | **Copy → adapt** `delivery_ledger/src/types.rs` | Replace `InstrumentSpec` with `DeliveryContractSpec` + `DeliveryMarginTier` + `DeliveryContractStatus`; keep `OrderSide`, `OrderState`, `OutboxKind/State`, `PositionState`, `Hold`, `OutboxRecord`, `OutboxLease`, `OrderIntent`, `ConditionalOrder`, `DecisionRecord`, `TargetStatus`, `RouterBinding`, `BridgeTransfer/State`, `PerpEvent`→`DeliveryEvent`, `PerpPosting`→`DeliveryPosting`; remove `FundingState`, `FundingSweep`, `FundingNotional`; add `DeliverySettlement`, `DeliverySettlementRecord`; add `contract`/`target` fields and settlement reads. Keep JSON-safe u128 serialization helper for ids if copying from options/perp views |
| `perp_ledger/src/state.rs` | **Copy → adapt** `delivery_ledger/src/state.rs` | Keep account/bucket/hold/outbox/lease/risk-index/reduce-only/bridge/router/conditional/ADL/backstop/read-budget/validate structure. Replace linear math in `PlacePerpIntent`, `apply_fill_to_order`, `position_risk`, `liquidation_price`, `bankruptcy_price`, `StartLiquidation*`, `settle_liquidation_delta`, `absorb_shortfall` with `math.rs` inverse/base-coin versions; remove all funding state/commands/sweeps/tests; add `contracts`/status/settlement records/cursors/`SetContractStatus`/`SettleDeliveryBatch`; add contract status gates to placements/amends/events; adapt `CanonicalState`/snapshot canonical shape for delivery fields (v1) |
| `perp_ledger/src/state/tests.rs` | **Copy → adapt** | Keep outbox/reduce-only/amend/fill/liquidation/ADL/bridge/router/snapshot tests as templates; replace linear expected numbers with inverse golden values; add delivery expiry/settlement tests |
| `perp_ledger/src/store/state_machine.rs`, `store/mod.rs` | **Copy → adapt** | Snapshot file `current.snap`, magic `MRDLVSNAP`, snapshot version 1; `CanonicalState` type; API/read handlers for delivery types; copy snapshot clone/encode/restore/validate patterns |
| `perp_ledger/src/wire.rs` | **Copy → adapt** | `WIRE_VERSION = 1`, `WireCodec::new("delivery-ledger")`, delivery command/response types |
| `perp_ledger/src/api.rs`, `network/mod.rs`, `network/grpc.rs`, `client.rs`, `submit.rs` | **Copy → adapt** | Proto package `matchengine.delivery.v1`; client methods for contract/status/settlement reads and settlement batch; keep leader-aware redirect/read `min_seq`/read budget; bind `DeliveryCommand`/`DeliveryResponse` |
| `perp_ledger/src/bootstrap.rs` | **Copy → adapt** | `BootstrapContract`/`contracts.json` camelCase schema; idempotent `ConfigureContract`; copy options bootstrap file reload-on-change behavior for quarterly additions |
| `perp_ledger/src/dispatch.rs` | **Copy → adapt** | `DeliveryDispatcher`; claim outbox/lease, coalesce by target, rebuild engine orders; set engine order fee rates zero; reuse `GrpcClientProfile`/`Backoff`/`FailureLog`; optional targets file reload from options dispatcher |
| `perp_ledger/src/ingest.rs` | **Copy → adapt** | `DeliveryIngestor`/`DeliveryIngestorSet`/`DeliveryRouter`; keep D21 sequence→cell binding log, same-page amendment handling and unbound grace; rename events/postings; guard `Settled`/`Delisted` (ignore late fills, no reopen); compute fees in ledger/posting cell from spec |
| `perp_ledger/src/bridge.rs` | **Copy → adapt** | `DeliveryLedgerClient` implements shared `BridgeProductClient`; asset = base coin; labels "delivery"; reuse `BridgeWorker` unchanged |
| `perp_ledger/src/read_budget.rs` | **Copy** (or later extract shared) | Same weighted read budget/page cost; add settlement/contract read keys costs |
| `perp_ledger/src/status.rs` | **Copy → adapt** | Delivery status/metrics/console labels, contract/status/settlement metrics; reuse read-only console assets |
| `perp_ledger/src/bin/perp-ledger.rs` | **Copy → adapt** | `delivery-ledger`; bootstrap contracts file reload; status/API/raft flags |
| `perp_ledger/src/bin/perp-dispatcher.rs` | **Copy → adapt** | `delivery-dispatcher`; targets file optional; zero engine fees |
| `perp_ledger/src/bin/perp-ingestor.rs` | **Copy → adapt** | `delivery-ingestor`; targets file optional; contract status guards |
| `perp_ledger/src/bin/perp-bridge.rs` | **Copy → adapt** | `delivery-bridge`; asset base coin; escrow user; reconcile liability |
| `perp_ledger/src/bin/perp-cli.rs` | **Copy → adapt** | `delivery-cli`; contract/status/settlement/insurance/bridge/outbox reads and admin commands |
| `perp_ledger/src/mark.rs` + `bin/perp-mark.rs` | **Copy → adapt** | Keep venue quote adapters, source guards, NATS/HTTP, checkpoint, trigger loop. Replace mark formula: index + 30s SMA basis; final 30 min running index average; add per-contract 1,800-sample settlement ring + `/v1/settlement/{contract}`; support multiple contracts per process; remove funding fields/P2; add delivery mark fields (`basis`, `ma30`, `windowSampleCount`, `settlementReady`, `deliveryDate`) |
| `perp_ledger/src/liquidation.rs` + `bin/perp-liquidator.rs` | **Copy → adapt** | Keep decision id/worker budget/mark gate/risk-order TTL/auction flow; replace `target_volume`/liquidation math assumptions with inverse equity/MM; add contract status guard (only Trading/CloseOnly; stop in ExpiryHalt); batch multiple contracts; base-coin liquidation fee/ADL ranking |
| `perp_ledger/src/funding.rs` + `bin/perp-funding.rs` | **Do not copy** | Delivery has no funding; remove commands/state/worker/snapshot fields |
| `perp_ledger/tests/*` | **Copy → adapt** | Reuse client_redirect/pipeline/scale test structure; add inverse math, settlement, expiry tests |

## 5. Options source reuse (copy/adapt)

| Existing path | Action | Delivery changes |
|---|---|---|
| `options_ledger/src/expiry.rs` | **Copy → adapt** | Keep `ExpiryWorker`/`ExpiryWorkerSet` phase driver, spec cache, cancel grace/force-expire, source adapters (`Static`/`File`/`Http`), config-file loader, paged settlement loop, delist. Replace intrinsic settlement with delivery settlement price window + `SettleDeliveryBatch`; use `delivery-mark` `/v1/settlement` primary and quorum fallback; contract terms delivery timestamps/cutoff/window; keep immutable settlement/first-price-wins logic |
| `options_ledger/src/risk.rs` (`SourceSample`, `quorum_price`, source fetch) | **Copy or extract shared** | Reuse for fallback settlement sources/evidence; no Black-Scholes/IV/stress code needed |
| `options_ledger/src/targets.rs` | **Copy → adapt** | Dynamic target file reload for dispatcher/ingestor/BFF across quarterly rollover; deterministic revision/hash stale guard |
| `options_ledger/src/bin/options-worker-supervisor.rs` | **Copy → extract shared** | Generalize into shared worker supervisor (no product schema) or copy as `delivery-worker-supervisor`; keep child binaries/args, rollout batches, restart backoff, `/health`/`/ready`/`/processes`, shutdown |
| `options_ledger/src/types.rs` `ContractStatus`, `ExpirySettlement`, `OptionSettlement` | **Copy patterns → adapt** | Reuse status state machine/accepts_new_risk/accepts_reduction semantics; adapt names/fields; delivery settlement record includes inverse PnL/fee/shortfall; no option right/strike/premium/exercise fields |
| `options_ledger/src/state.rs` `settle_expiry`/`settle_position`/status gates/retention | **Copy patterns → adapt** | Keep paged user cursor/idempotent epoch/immutable settlement/no-negative-balance/insurance/shortfall/position removal/derived index cleanup; replace intrinsic math/fee with inverse delivery math/settlement fee; add delivery contract status/settlement commands |
| `options_ledger/src/state.rs` COW snapshot/archive/retention | **Borrow patterns, not necessarily V1** | Perp state first; if snapshot overlap/1M-scale needs it, borrow options `Arc` COW snapshot/background archive writer and terminal retention caps |
| `options_ledger/src/bootstrap.rs` hot reload | **Copy pattern** | `contracts.json` reload on content hash; idempotent `ConfigureContract` on leader |
| `options_ledger/src/client.rs` binary reads/streaming | **Borrow patterns if needed** | Delivery BFF/terminal may want binary internal reads/user events; start with perp JSON/typed reads, add binary/stream if latency/UI needs |
| `options_ledger/src/bin/options-expiry.rs` config file | **Copy → adapt** | `delivery-expiry-0.json` terms per contract (expiry/cutoff/settlement window/sources) |
| `options_ledger/src/bin/options-pricer.rs`, `pricing.rs`, `risk.rs` stress/Black-Scholes | **Do not copy** | Options-specific pricing/margin model not applicable |

## 6. Control plane, engine grouping, market data and UI reuse

| Existing path | Action | Delivery changes |
|---|---|---|
| `k8s_control_plane/src/model.rs` `PerpLedgerServiceSpec`/`PerpMarket`/`PerpLedgerWorkers` | **Copy → adapt** | New `DeliveryLedgerService`/`DeliveryContractBinding`/`DeliveryLedgerWorkers`/`DeliveryLedgerStatus`; asset/contract/expiry/margin/fee/mark fields; listing policy; keep perp fields that apply (replicas/storage/apiPort/instancePrefix/spotLedger/escrowUser/walSync/snapshot/readBudget/resources/paused) |
| `k8s_control_plane/src/model.rs` `OptionLedgerServiceSpec`/`OptionExpiry`/`OptionSeries`/`OptionListingSpec` | **Borrow patterns** | Worker supervisor mode, listing policy/status/listings, contract status/expiry fields; no need for separate Underlying/Expiry/Series CRDs in V1 (embed contract terms) |
| `k8s_control_plane/src/crd.rs`, `store.rs`, `api.rs`, `gui.rs`, `dryrun.rs`, `provision.rs`, `backup.rs` | **Copy/adapt wiring** | Add `CrdKind::DeliveryLedgerService`, catalog map, CRUD/validation/status, GUI cards, dryrun/provision/backup kind `delivery-ledger`; update CRD totals/docs/`check-docs.py` |
| `k8s_control_plane/src/render.rs` `perp_ledger_*` functions | **Copy → adapt** | `delivery_ledger_services`, PDB, NetworkPolicy, bootstrap ConfigMap (`contracts.json`), StatefulSet, worker supervisor ConfigMap/Deployment/Service; reuse `perp_mark`/`perp_risk` render patterns or supervisor children; `delivery-expiry` config |
| `k8s_control_plane/src/render.rs` option family supervisor/worker supervisor/contracts render | **Borrow patterns** | Packed supervisor engine shard (`SymbolShard` `packed`/`supervisor`), `processes.json`, worker supervisor children, `contracts.json`/`expiry-0.json`/targets files; no new engine deployment mechanism |
| `k8s_control_plane/src/options_plan.rs`, `operator.rs` | **Borrow pattern → new delivery planner** | Quarterly calendar/deterministic IDs/materialization/retirement; run under existing Lease; `DeliveryLedgerService.spec.listing` gate; no new controller/pod |
| `k8s_control_plane/src/feed.rs`, `billboard.rs`, `model.rs` `LiveContract` | **Extend** | Add `LiveProduct::Delivery`, delivery terms (expiry/contractType/alias/multiplier/cutoff/window), ledger binding/status/settlement, `MarketDataRegistration` per contract; reuse discovery/feed projection |
| `k8s_control_plane/src/model.rs` `OrderSystemProduct`/`OrderSystemTarget` | **Extend** | Add `Delivery` product and target fields (`deliveryLedgerAddr`, optional shards, contract/target, mark addr, optional targets file); render `delivery-targets.json` |
| `market_data_system/src/mark_source.rs`, `config.rs`, `protocol.rs`, `server.rs` | **Copy/adapt pattern** | Delivery mark source (NATS/HTTP fallback), public mark/index/settlement fields, contract status/expiry metadata, `LiveContract` product; reuse source loop/caching |
| `market_data_system/src/options_lifecycle.rs`, `discovery_k8s.rs` | **Borrow pattern** | Delivery contract lifecycle/status events; discovery registration/readiness for delivery symbols |
| `trading_terminal/` perp workspace/components | **Borrow/reuse** | Delivery mode/contract selector, expiry countdown, basis/APR, settlement window/status/history; reuse perp ticket/positions/order components; no new terminal architecture |
| `order_system/src/perp_flow.rs` | **Copy → adapt** `delivery_flow.rs` | Keep intent/hold/outbox/mark gate/user state cache/read shape; replace linear margin/notional/fee with inverse/base-coin; add contract status/close-only/alias/settlement reads; reuse `RoutedClient`, `EngineGrpcClient`, `MarkClient`, `freeze` patterns |
| `order_system/src/state.rs`, `main.rs`, `routing.rs`, `api.rs` | **Extend** | Add `Product::Delivery`/target fields/dynamic targets reload/routes; add `delivery_api.rs` native `/delivery/v1`; later `/dapi/v1` adapter |
| `order_system/src/options_api.rs`, `eapi.rs` | **Borrow pattern** | Binance-compatible adapter style/auth/rate-limit/error mapping for future `/dapi/v1`; no direct copy of option fields |
| `docs/API_REFERENCE.md`, `docs/ETCD_STORAGE.md`, `docs/CONTRACT_BILLBOARD.md`, `docs/HISTORY.md`, `TODO.md`, `AGENTS.md`, READMEs | **Update in implementation slice** | Delivery routes/CRD counts/wire/snapshot versions/backup kind/quickstart/demo; `check-docs.py` checks must pass |

## 7. Tricky adaptation notes (review before copying)

1. **State math is pervasive.** `perp_ledger/src/state.rs` contains linear formulas in placement
   holds, fill PnL/entry/margin, position risk/health, liquidation price, bankruptcy price,
   liquidation fee/surplus/shortfall, ADL/socialized-loss notional, price-band/checkpoint logic.
   Search every `price * volume`, `mark * size`, `(price - entry) * qty`, `* quote_asset` assumption
   and route it through `math.rs` or base-asset accounting.
2. **Fees:** perp/options set engine fee rates differently; delivery should set engine order fee
   rates to zero and have the ledger compute `fee_base = |volume| * M / price * rate`. Ensure BFF
   freeze estimates, hold amounts, amend targets, liquidation/backstop orders and cross-cell
   postings all agree with that single rule.
3. **Entry price:** replace linear weighted average with harmonic/base-notional-weighted average;
   add tests for add/partial close/flip and mixed-price fills.
4. **Short liquidation:** inverse shorts can have no finite price liquidation when margin exceeds
   entry base notional; use `liquidation_price = 0` sentinel and keep health/liquidation-candidate
   behavior correct (don't index 0 as a valid price; document risk view meaning).
5. **Maintenance amount:** perp `MarginTier` has no `maintenance_amount`; add it and adapt
   `maintenance_margin_rate`/`maintenance_margin` helpers and tier selection by base notional.
6. **Funding removal:** remove `funding_index` from positions, funding account/sweeps/commands,
   funding producer binary, funding mark P2 reference, funding tests, snapshot canonical fields.
   `SetMarkCheckpoint`/band sweep and conditionals remain.
7. **Expiry vs liquidation:** stop liquidator in `ExpiryHalt`; settlement requires no non-terminal
   orders; late fills after `Settled`/`Delisted` ignored; no position reopen.
8. **Settlement price provenance:** delivery mark service's 30-min window is primary; fallback
   quorum/static only when configured; ledger stores evidence/immutable record and rejects a
   conflicting second price; worker restarts adopt existing record and page.
9. **Mark formula:** remove funding P2/EMA basis; implement 30s SMA basis and final-30min running
   index average; keep source quorum/outlier/staleness/health gates and mark checkpoint/trigger.
10. **Dynamic targets/listing:** options `targets.rs` reload pattern and operator planner are the
    template; delivery has only current/next quarter, so keep the planner simple/deterministic;
    avoid new pods/CRDs beyond `DeliveryLedgerService`.
11. **CRD count/docs:** adding `DeliveryLedgerService` changes generated facts; update
    `check-docs.py`, `README.md`, `README_CN.md`, `AGENTS.md`, control-plane docs, ETCD/BILLBOARD/
    API docs; do not leave counts inconsistent.
12. **Engine fee/volume units:** engine order `volume_unit = Base` means contracts for delivery;
    engine `price` USD; ensure symbol decimals/tick/step and BFF validation align; no engine
    changes.

## 8. Phased implementation slices (with tests)

| Slice | Files | Exit criteria |
|---|---|---|
| **S1: ledger core** | `delivery_ledger/{Cargo.toml,build.rs,proto,src/{lib,types,math,state,wire,store,api,client,submit,read_budget,status,bootstrap,bin/delivery-ledger,bin/delivery-cli}.rs}` | Math golden tests; state invariants/snapshot/wire v1; contract status/settlement paging; CLI configure/read; no engine/BFF |
| **S2: engine/BFF/bridge/risk** | `dispatch.rs`, `ingest.rs`, `bridge.rs`, `bin/delivery-{dispatcher,ingestor,bridge}.rs`, `mark.rs`/`bin/delivery-mark.rs`, `liquidation.rs`/`bin/delivery-liquidator.rs`, `order_system/src/delivery_flow.rs` + `Product::Delivery`/target wiring | End-to-end place/fill/close/amend/reduce-only; bridge deposit/withdraw/reconcile; mark service; liquidation/ADL/insurance pipeline tests |
| **S3: expiry/listing/control plane** | `expiry.rs`/`bin/delivery-expiry.rs`, `bin/delivery-worker-supervisor.rs`, `k8s_control_plane` DeliveryLedgerService model/CRD/render/planner/LiveContract/feed, `market_data_system` delivery mark/lifecycle, `order_system` `/delivery/v1`/targets, terminal delivery mode | Expiry close-only/halt/settle/delist tests; listing/rollover zero-restart; control-plane render/status/backup; live quickstart |
| **S4: hardening/docs** | Perf/soak/failure drills, quickstart/demo scripts, `/dapi/v1` adapter if approved, shared extraction cleanup, docs/check-docs/acceptance evidence | All gates in design §9; existing spot/perp/options suites unchanged; docs/counts green |

## 9. What not to borrow

- Linear perp notional/PnL/margin/liquidation/fee formulas, USDT collateral, funding sweeps,
  funding mark P2, perp `MarginTier` without maintenance amount, perp funding tests/snapshots.
- Options premium/Black-Scholes/IV/Greeks/stress margin, option strike/right/exercise/auto-exercise,
  option contract CRDs (`OptionUnderlying`/`OptionExpiry`/`OptionSeries`/`OptionsRiskPolicy`) and
  options pricer, options intrinsic settlement math.
- Options per-contract worker Deployments (use supervisor) and per-contract ledger cells (delivery
  uses one cell per collateral coin).
- Bare-metal/LD4 colocation, no-TLS assumptions or speed-bump/MMP market-structure features from
  the Deribit investigation: those are separate product/deployment decisions, not part of delivery
  V1.
