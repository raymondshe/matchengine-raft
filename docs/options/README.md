# Options documentation

Options V1 is implemented. The ledger and off-ledger pricer live in
[`options_ledger/`](../../options_ledger/README.md). The options stack includes dynamic
market-data discovery, the order-entry BFF with its native `/options/v1` and Binance-compatible
`/eapi/v1` REST surface, the `options-expiry`/`options-risk` workers, the options CRDs and
`OptionLedgerService` cell renderer/API/GUI, the family discovery/ready gate and listing lifecycle,
and the chain-first terminal. The strategy/IV builder (UI-4), the private user-data WebSocket
(#49c) and the dynamic target catalog plus rotation/rollout drills (S3–S5 of #54) remain. The
**supervisor family shard is live**: the live QQQ cell runs the 82-contract chain in one 3-pod packed supervisor shard, with one
single-symbol engine child per contract per pod and `processes.json` add/remove for daily expiry
rotation. Risk and expiry run under one `options-worker-supervisor` pod per component (82 children
each), so the chain uses two worker pods instead of 164. A multi-book engine group is documented as
a deferred alternative if the live chain outgrows process packing
([grouping note](./OPTIONS_ENGINE_GROUPING.md)). Contract/feed registration is mapped in
[`../ETCD_STORAGE.md`](../ETCD_STORAGE.md); the proposed normalized live-contract billboard
(including the option feed registration) is [`../CONTRACT_BILLBOARD.md`](../CONTRACT_BILLBOARD.md).

![Options 500-strike virtualization stress view](./trading-terminal-options-stress.jpg)

*Vite dev stress view (`?optionsStress=500`): 500 synthetic QQQ strikes, 31 mounted rows and the full 500-strike scroll body. A rendering/performance fixture, not live market data.*

The live QQQ reference cell lists the full **82-contract** `qqq-261225` chain (strikes 400–800 in 10-point steps, calls and puts) in one 3-pod supervisor shard with one engine child per contract per pod. The 500-strike image above is the dev-only `?optionsStress=500` fixture; the live chain is 41 strikes. The terminal shows the tradeable targets.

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
  The dynamic target catalog (S3) and rotation/rollout drills (S4/S5) remain
  ([design](OPTIONS_SYSTEM_DESIGN.md) §2.2, [grouping](OPTIONS_ENGINE_GROUPING.md)).
- [Options terminal](../../trading_terminal/README.md#options-mode) — chain-first
  workspace: underlying/expiry strip, filters, windowed two-sided chain, contract/underlying chart,
  WebSocket book/tape with BFF fallback, margin/leverage ticket, add-margin panel, payoff,
  positions/open orders/order history/exercise/transactions, mobile bottom sheet and deep links.
  The UI-4 strategy builder/IV surface and the private user-data stream remain future work.
- [Options pricer/risk service](../../options_ledger/README.md) — the `options-pricer` service:
  Black-Scholes marks, bid/ask IV, Greeks, per-expiry/right surface, the QQQ/USD stress checkpoint,
  source quorum/staleness/move guards, NATS mark view and the bounded `/v1/chain` read model.
- [Options system survey](OPTIONS_SYSTEM_SURVEY.md) — market survey, feature inventory, design
  principles, architecture options, reuse map, data model, expiry/settlement, margin/risk, open
  decisions O1–O12, phased plan and sources.
- [Options system architecture and V1 design](OPTIONS_SYSTEM_DESIGN.md) — component architecture,
  contract-family supervisor (reusing the spot supervisor mode; one existing engine per
  contract), dynamic market-data registration, separate options ledger, pricing/risk, expiry
  settlement, data model, failure/recovery and phased acceptance gates.
- [Options BFF and Binance-compatible API](OPTIONS_BINANCE_API.md) — implemented
  `order_system` options target, native `/options/v1` reads/mutations and the signed `/eapi/v1`
  REST subset, with auth, schemas, errors, rate limits, margin extensions, deviation notes and the
  remaining WebSocket follow-ups.
- [Options trading UI](OPTIONS_TRADING_UI.md) — Binance-referenced chain-first layout, expiry and
  strike filters, margin ticket, payoff, positions/orders/history and responsive behaviour.
  [Interactive wireframe](options-terminal-wireframe.html) · [screenshot](options-terminal-wireframe.jpg).
- [Options margin and writing leverage](OPTIONS_MARGIN_AND_LEVERAGE.md) — cash-secured/margin
  writing, stress IM/MM, 5×/8× leverage caps, worked QQQ/USD examples, health/liquidation/backstop and
  the insurance pool.
- [Market-data dynamic symbol discovery](../MARKET_DATA_DISCOVERY.md) — the register/heartbeat/
  retire protocol that adds a new contract engine's feed, WebSocket streams and TDengine history
  without a market-data restart.

Platform-wide design and the reusable spot/perp infrastructure remain in the common documentation
tree one level up in [`docs/`](../).
