# Options documentation

Options are the next product build priority. The V1 ledger slice is implemented in
[`options_ledger/`](../../options_ledger/README.md); the remaining slices (off-ledger pricer/risk
service, order-entry BFF integration, chain-first terminal and the `OptionLedgerService` control-plane
CRD) are design-level.

- [Options ledger](../../options_ledger/README.md) — implemented V1 ledger: contracts, USD
  collateral/holds, signed positions, stress margin, intents/outbox, dispatcher/ingestor/bridge,
  expiry settlement and the API/CLI surface.
- [Options system survey](OPTIONS_SYSTEM_SURVEY.md) — market survey, feature inventory, design
  principles, architecture options, reuse map, data model, expiry/settlement, margin/risk, open
  decisions O1–O12, phased plan and sources.
- [Options system architecture and V1 design](OPTIONS_SYSTEM_DESIGN.md) — component architecture,
  contract-family supervisor (one existing engine per contract), dynamic market-data registration,
  separate options ledger, pricing/risk, expiry settlement, data model, failure/recovery and phased
  acceptance gates.
- [Binance-compatible options API](OPTIONS_BINANCE_API.md) — `/eapi/v1` public/private REST,
  `/market`/`/public`/`/private` WebSocket streams, auth, schemas, errors, rate limits, margin
  extensions and compatibility deviations.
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
