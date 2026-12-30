# `grid-core` — pure deterministic grid state machine

Standalone edition-2024 Rust crate, Rust 1.95 compatible, zero external dependencies. It is shared
by the spot, perpetual and delivery ledgers, but is not a product wire/snapshot schema and does not
live under `shared/`'s network/service crates.

## Contract

- Uses the engine's 18-scale `Fixed` (`i128`, `1e18`); adapters convert with
  `Fixed::from_raw(engine_fixed.raw())` and back with `matchengine::Fixed::from_raw(core_fixed.raw())`.
- Pure: no clock, RNG, I/O, network, filesystem or ledger state. Every arithmetic operation is
  checked. Deterministic keys come from pure `splitmix64` mixing (`keys`).
- `GRID_SEMANTICS_VERSION = 1` is persisted with each strategy; any behavioral change bumps it.
- `levels::validate_params` and `levels::build_levels` implement the arithmetic and geometric
  interior-level formula from the functional spec using exact integer math (no floats).
- `machine::{plan, fence, resume, on_fill, on_child_terminal, on_observation, on_transfer,
  required_reserve, on_external_child_missing, takeable_balance, is_fenced}` return ordered
  `Effect`s; the product ledger applies them atomically with the fill/command in one Raft entry.
  `StrategySnapshot` supplies authoritative balances/holds/margin from that ledger, so
  `required_reserve` and `takeable` are derived rather than duplicated state.
- Product adapters own fee policy, lot rounding, margin/tier math, holds, outbox records and
  product lifecycle gates.

See [`docs/grid/GRID_TRADING_DECISIONS.md`](../docs/grid/GRID_TRADING_DECISIONS.md) for frozen
M0 semantics and [`docs/grid/GRID_TRADING_ARCHITECTURE.md`](../docs/grid/GRID_TRADING_ARCHITECTURE.md)
for the full design.

## Spot demo and tests

Demos and tests use existing spot symbols (GBP/USD with its real 0.00001 tick and 0.01 lot step,
plus SPYI/USD rules). Run the deterministic demo with:

```sh
cargo run --example spot_demo
```

## Checks

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
rustup run 1.95.0 cargo check --all-targets --locked
```
