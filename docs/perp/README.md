# Perpetual documentation

Perpetual-market design, risk and operations documents. Platform-wide documents stay one level up
in [`docs/`](../).

- [Product API reference](../API_REFERENCE.md#4-perpetual-bff) — Perpetual BFF REST, mark/index reads and public WebSocket streams.

- [Perpetual design record](PERPETUAL_DESIGN.md) — product scope, separate perp ledger, margin,
  mark, funding, liquidation/ADL, bridge and the open decision log D1–D21 (current contract:
  [`../../perp_ledger/README.md`](../../perp_ledger/README.md)).
- [Perpetual V1 contract specification](PERPETUAL_V1_CONTRACT.md) — versioned `perp-v1.0`
  signed-off V1 decisions (D1–D21), API scope, releases and deferrals.
- [Perpetual V1 capacity budget](PERPETUAL_CAPACITY_BUDGET.md) — published per-cell positions,
  accounts, memory/snapshot, latency, retention and scale-out trigger budget.
- [Perpetual V1 MVP](PERPETUAL_MVP.md) — one-command stack, wallet bridge, trade and position
  walkthrough.
- [Perpetual scale audit](PERPETUAL_SCALE_AUDIT.md) — thousands of symbols, ~1M positions, cell
  sizing, snapshots and sharding.
- [Perpetual industry notes](PERPETUAL_INDUSTRY_NOTES.md) — competitive review of mark/funding,
  liquidation, margin and architecture.
- [Mark price](MARK_PRICE.md) — three-reference index/mark, source policy, guards, API and worked
  example.
- [Liquidation and funding](LIQUIDATION_AND_FUNDING.md) — auction, ADL, insurance, socialized loss
  and funding sweeps.
- [HA architecture](perp-ha.html) — interactive perpetual service architecture with HA modes.

The shared spot/perp ledger scale and storage design is
[`../LEDGER_SCALE_DESIGN.md`](../LEDGER_SCALE_DESIGN.md); the unified spot/perpetual/options user-ID
sharding and migration design is
[`../LEDGER_USER_SHARDING_DESIGN.md`](../LEDGER_USER_SHARDING_DESIGN.md). The `perp_ledger/` crate README remains
the implementation guide, including the read-only `/console/` on the status listener and the
`spec.consoleHost` manager link. Contract/feed registration is mapped in
[`../ETCD_STORAGE.md`](../ETCD_STORAGE.md); the operator-written `LiveContract` read model (#53a)
and perp feed registration (#53b) are landed, with the design in
[`../CONTRACT_BILLBOARD.md`](../CONTRACT_BILLBOARD.md).
