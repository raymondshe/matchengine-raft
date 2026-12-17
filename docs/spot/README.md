# Spot documentation

Spot-specific design, ledger and settlement documents. Platform-wide documents stay one level up
in [`docs/`](../).

- [Product API reference](../API_REFERENCE.md#3-spot-bff) — Spot BFF REST, `/api/v3` subset and public WebSocket streams.

- [Fee deduction](FEE_DEDUCTION.md) — base/quote volume semantics, asset metadata, tick/lot rules,
  fee assets and freeze policy.
- [In-memory asset management](IN_MEMORY_ASSET_MANAGEMENT.md) — condensed design decisions:
  accounts/holds, double-entry postings, order intents, cross-cell and database-projection
  contracts and remaining open items (current contract: [`../../ledger/README.md`](../../ledger/README.md)).
- [Ledger Raft implementation](LEDGER_RAFT_IMPLEMENTATION.md) — historical blueprint and
  architecture/reuse decisions for the spot ledger's OpenRaft group, gRPC transport and snapshots
  (current contract: [`../../ledger/README.md`](../../ledger/README.md)).
- [Ledger recovery matrix](LEDGER_RECOVERY_MATRIX.md) — submission/event eviction, quarantine,
  restart and archive resync scenarios.
- [Ledger pipeline latency](LEDGER_PIPELINE_LATENCY.md) — placement-to-settlement latency and the
  applied-sequence watch.

The shared spot/perp ledger scale and storage design is
[`../LEDGER_SCALE_DESIGN.md`](../LEDGER_SCALE_DESIGN.md); the unified spot/perpetual/options user-ID
sharding and migration design is
[`../LEDGER_USER_SHARDING_DESIGN.md`](../LEDGER_USER_SHARDING_DESIGN.md). The spot service's
operational and deployment docs remain in the common documentation tree. Contract/feed registration is mapped in
[`../ETCD_STORAGE.md`](../ETCD_STORAGE.md); the operator-written `LiveContract` read model (#53a)
and spot feed registration (#53b) are landed, with the design in
[`../CONTRACT_BILLBOARD.md`](../CONTRACT_BILLBOARD.md).
