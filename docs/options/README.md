# Options documentation

Options V1 is implemented. The ledger and off-ledger pricer live in
[`options_ledger/`](../../options_ledger/README.md). The cross-product browser/partner API map is
[`../API_REFERENCE.md`](../API_REFERENCE.md#5-options-bff); the options-specific wire contract and private
stream are [`OPTIONS_BINANCE_API.md`](./OPTIONS_BINANCE_API.md) and
[`OPTIONS_WEBSOCKETS.md`](./OPTIONS_WEBSOCKETS.md). The options stack includes dynamic
market-data discovery, the order-entry BFF with its native `/options/v1` and Binance-compatible
`/eapi/v1` REST surface, the `options-expiry`/`options-risk` workers, the options CRDs and
`OptionLedgerService` cell renderer/API/GUI, the family discovery/ready gate and listing lifecycle,
and the chain-first terminal. The dynamic target catalog (#54 S3), the #49c WebSocket surface,
the strategy/IV builder (UI-4) and discovery registry HA (#47 D4) are complete. The `LiveContract`
settlement/tombstone slice (#53d) is complete. The #57 performance/scale slices and the
100k/1M-position acceptance are complete ([acceptance table](./OPTIONS_LEDGER_ACCEPTANCE.md)).
The 2026-12-14 audit (#58), its
2026-12-15 follow-ups (#58a–#58f: open-order indexes, amend gates, batched `GetOrders` dispatcher
reads, background archive writer, bridge counters and snapshot-overlap/cap tests), its P3
cleanup (#58g/#58h) and the `LiveContract` consumer review (#53f) are complete. The
daily-expiry/next-date chain automation is implemented; see
[`OPTIONS_DAILY_EXPIRY.md`](./OPTIONS_DAILY_EXPIRY.md). It reuses the operator and the existing
supervisor shard and adds no new deployment or CRD. Its ledger-retention slice R0 removes a full
close, liquidation or settlement position, drops the settlement paging cursor on completion, drops
the target gate on delist, and trims dead rows when older snapshots load. D0 added the additive
`spec.listing`/`status.chain`/`optionsDiscovery` schema and a pure planner with the read-only
`GET /api/v1/option-ledger-services/{name}/plan` preview (dates, strikes, deterministic ids,
capacity and conflicts); D1a/b added materialization, `openTs`, `status.chain` and the
readiness/projections; D2 added zero-restart pickup; D3 added ledger-aware settlement and retirement;
R1–R4 bound the ledger's terminal state, filter stale marks, archive before prune and guard the
reduce-only fill race. D4 is verified on the OrbStack quickstart (40 contracts/11 expiries, zero pod
restarts across a `liveExpiries` 2→10 rotation); the checked-in quickstart profile runs the single
20-contract static weekly chain in `quick-options-261225` with the planner disabled (`cadence:
weekly`, `expiryWeekday: friday`) so the 12 GB OrbStack lab does not materialize additional
42-child date shards. Weekly cadence rolls holiday weekdays back inside the week and retired dates
do not consume live slots. The manager can explicitly close a generated date via
`POST /api/v1/option-ledger-services/{name}/chains/{date}/close`; `spec.listing.retiredDates` marks
administratively closed dates so the operator drains and deletes their bindings, workers, targets,
engine children, generated CRs and per-date shard even with the planner disabled, while retaining
ledger settlement history. `scripts/options-weekly-rotation-drill.sh` exercises that path end to
end. Date shards are named
`<target>-<YYMMDD>`; the static 12-25 chain is `quick-options-261225` and pins
`spec.workloadName: quick-options`, so the catalog rename adopted its existing StatefulSet, Services
and PVCs instead of recreating per-contract engine state. Retirement is catalog/label-driven and
staged: after the ledger reports the date's contracts terminal (`Delisted`, or `Settled` with no
open orders/positions after the configured post-settlement delay) and the retention window
elapses, the operator discovers old dates even without live bindings or labels (manifest-owned
chains included), pauses routes and deployments, waits for engine children, worker children,
dispatcher/ingestor lanes, BFF targets and feed registrations to drain, then deletes the date's
`TradingSymbol`/series/expiry/deployment CRs and its shard; the per-expiry clone template spec is
snapshotted in `OptionLedgerService.status.templateShard`, so the empty template shard is deleted
once retired while future date shards still clone from the snapshot. The OrbStack
`match-quickstart` lab runs the daily chain on the current `0.0.41` quickstart images; the listing
and zero-restart evidence is recorded in `OPTIONS_DAILY_EXPIRY.md`.
The #49c WebSocket surface is implemented in
[`OPTIONS_WEBSOCKETS.md`](./OPTIONS_WEBSOCKETS.md): a private `/private/stream` fed by the
options-ledger `StreamUserEvents`/`GetUserOverview` feed, plus `/market`/`/public` aliases on the
existing market-data hub. It adds no new pod or CRD. The options mark source projects
`<underlying>@optionMarkPrice` (pricer mark/IV/Greeks + live BBO), `!index@arr`, `!optionSymbol`,
`optionTicker` and `optionOpenInterest`; the private hub emits `GREEK_UPDATE` and
`RISK_LEVEL_CHANGE`. Listen keys use the shared NATS JetStream KV bucket with a process-local
fallback.
The
**supervisor family shard is live**: the production QQQ cell runs the 82-contract chain in one
3-pod packed supervisor shard, with one single-symbol engine child per contract per pod and
`processes.json` add/remove for daily expiry rotation; the quickstart lab keeps the historical
20-contract static weekly chain in `quick-options-261225` and rotates one generated
14-contract weekly date at a time in its own `quick-options-<YYMMDD>` shard (retiredDates skip the
historical dates, the next unretired weekly expiry is `qqq-270212`, and the operator waits for each
expired generated shard to retire before materializing its successor). Risk and expiry are batched: one `options-risk` child (repeated
`--contract`) and one `options-expiry` child (per-contract `expiry-0.json` terms) plus the
dispatcher, ingestor and bridge run as children of one combined `options-worker-supervisor` pod
per options cell. The production reference and the quickstart single-chain lab therefore use **five** worker
children, not 167 or 295, and a new strike/date replaces only the affected child. Each contract
keeps the replicated spec cached for 30 s and a settled contract short-circuits, so the idle poll
cadence (1 s by default) does not read the ledger on every tick. A multi-book engine
group is documented as
a deferred alternative if the live chain outgrows process packing
([grouping note](./OPTIONS_ENGINE_GROUPING.md)). Contract/feed registration is mapped in
[`../ETCD_STORAGE.md`](../ETCD_STORAGE.md); the operator-written `LiveContract` read model (#53a)
and the option feed registration (#53b) are landed, with the design in
[`../CONTRACT_BILLBOARD.md`](../CONTRACT_BILLBOARD.md).

![Options 500-strike virtualization stress view](./trading-terminal-options-stress.jpg)

*Vite dev stress view (`?optionsStress=500`): 500 synthetic QQQ strikes, 31 mounted rows and the full 500-strike scroll body. A rendering/performance fixture, not live market data.*

The live QQQ reference cell lists the full **82-contract** `qqq-261225` chain (strikes 400–800 in 10-point steps, calls and puts) in one 3-pod supervisor shard with one engine child per contract per pod. The 500-strike image above is the dev-only `?optionsStress=500` fixture; the quickstart lab keeps the historical 20-contract weekly chain and rotates one generated 14-contract weekly successor at a time. The terminal shows the tradeable targets.

- [Options ledger acceptance](./OPTIONS_LEDGER_ACCEPTANCE.md) — #57 100k/1M-position scale,
  snapshot, read/apply, BFF cold-cache and worker-roll evidence.
- [Options ledger](../../options_ledger/README.md) — the V1 ledger: contracts, USD
  collateral/holds, signed positions, stress margin, intents/outbox, dispatcher/ingestor/bridge,
  `options-expiry`/`options-risk` workers (per contract or under `options-worker-supervisor`),
  expiry settlement, the API/CLI surface and a read-only `/console/` on the status listener
  (`spec.consoleHost` links it from the manager).
- [Options control plane](../KUBERNETES_CONTROL_PLANE.md) — the options control plane:
  CRDs and `OptionLedgerService`, reference data, family preflight, contract/risk
  bootstrap, workers, manager API/GUI, the discovery/ready gate, listing/expiry statuses,
  metrics/alerts, option backup and the `options-qqq` reference cell. Packed supervisor family
  shards are supported (the live 82-contract chain uses one), as are dedicated shards.
  The dynamic target catalog (S3) and the `LiveContract` settlement/tombstone slice
  (#53d), the S4 readiness/add/remove/one-pod roll drills and the S5 rotation/failure/rollback
  drills are live; discovery registry HA (#47 D4) is complete ([design](OPTIONS_SYSTEM_DESIGN.md) §2.2, [grouping](OPTIONS_ENGINE_GROUPING.md)).
- [Options terminal](../../trading_terminal/README.md#options-mode) — chain-first
  workspace: underlying/expiry strip, filters, windowed two-sided chain, contract/underlying chart,
  WebSocket book/tape with BFF fallback, margin/leverage ticket, add-margin panel, payoff,
  strategy builder/IV surface, positions/open orders/order history/exercise/transactions,
  mobile bottom sheet and deep links. The private user-data stream is implemented.
  The page keeps one public `/md/ws` (or the `/mdopt/ws` options-cell fallback) plus one private
  socket, and only the live browser tab holds them (a 2 s cross-tab lease; `data-private-sockets`
  reports the active private socket).
- [Options pricer/risk service](../../options_ledger/README.md) — the `options-pricer` service:
  Black-Scholes marks, bid/ask IV, Greeks, per-expiry/right surface, the QQQ/USD stress checkpoint,
  source quorum/staleness/move guards, NATS mark view and the bounded `/v1/chain` read model.
- [Options system survey](OPTIONS_SYSTEM_SURVEY.md) — condensed market/feature survey, design
  principles, architecture/reuse decisions, outcomes of decisions O1–O12 and the historical phased
  plan with current status (design owned by [`OPTIONS_SYSTEM_DESIGN.md`](./OPTIONS_SYSTEM_DESIGN.md)).
- [Options system architecture and V1 design](OPTIONS_SYSTEM_DESIGN.md) — component architecture,
  contract-family supervisor (reusing the spot supervisor mode; one existing engine per
  contract), dynamic market-data registration, separate options ledger, pricing/risk, expiry
  settlement, data model, failure/recovery and phased acceptance gates.
- [Daily expiry and next-date chain automation](OPTIONS_DAILY_EXPIRY.md) — daily listing calendar,
  deterministic strike/contract IDs, the existing operator as the planner, one long-lived
  supervisor shard, zero-restart contract pickup, source-quorum settlement, and bounded ledger
  compaction/retention for expired contracts. Adds no new Deployment, StatefulSet or CRD.
- [Options BFF and Binance-compatible API](OPTIONS_BINANCE_API.md) — implemented
  `order_system` options target, native `/options/v1` reads/mutations and the signed `/eapi/v1`
  REST subset, with auth, schemas, errors, rate limits, margin extensions, deviation notes and the
  implemented private/public WebSocket scope (#49c).
- [Options trading UI](OPTIONS_TRADING_UI.md) — Binance-referenced chain-first layout, expiry and
  strike filters, margin ticket, payoff, positions/orders/history and responsive behaviour.
  [Interactive wireframe](options-terminal-wireframe.html) · [screenshot](options-terminal-wireframe.jpg).
- [Options margin and writing leverage](OPTIONS_MARGIN_AND_LEVERAGE.md) — cash-secured/margin
  writing, stress IM/MM, 5×/8× leverage caps, worked QQQ/USD examples, health/liquidation/backstop and
  the insurance pool.
- [Market-data dynamic symbol discovery](../MARKET_DATA_DISCOVERY.md) — the register/heartbeat/
  retire protocol that adds a new contract engine's feed, WebSocket streams and TDengine history
  without a market-data restart.
- [Ledger user-ID sharding and migration](../LEDGER_USER_SHARDING_DESIGN.md) — unified
  spot/perpetual/options family/catalog routing, per-product state ownership, fenced shadow
  migration (split/carve/merge) and cross-shard operations.

Platform-wide design and the reusable spot/perp infrastructure remain in the common documentation
tree one level up in [`docs/`](../).
