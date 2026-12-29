# API-SPT-10 — Wallet/escrow transfers

Runs Spot↔perp USDT deposit/withdrawal (including duplicate `client_transfer_id`
idempotency, TRANSFER income row and an insufficient-collateral withdrawal that
fails asynchronously without balance change), Spot↔options collateral
deposit/withdraw with `/options/v1/account` agreement, and Spot↔delivery BTC
collateral round-trip with `/delivery/v1/account` agreement. The unified history
target projection quirk for delivery rows is pinned in the manifest.
