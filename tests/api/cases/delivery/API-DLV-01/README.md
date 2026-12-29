# API-DLV-01 — Contract discovery and lifecycle metadata

Reads `/delivery/v1/contracts` and asserts the current-quarter (expired) and
next-quarter BTC/ETH contracts with dated symbols, target ids, aliases,
inverse multiplier, tick/step, fee and settlement terms, expiry/cutoff/last
trade/settlement timestamps, insurance pool and no-funding mark metadata.
Resolves `BTCUSD_QUARTER`, `BTCUSD_NEXT_QUARTER`, dated symbols, target ids and
`ETHUSD_NEXT_QUARTER` through `/delivery/v1/mark/{symbol}`, checks live healthy
sources, zero funding/basis fields, null shared `risk.funding`, and absence of
delivery funding routes plus rejection of the delivery symbol by perp
funding/premium endpoints.
