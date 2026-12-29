# API-SPT-06 — Iceberg

Validates native `display_volume` rejection bounds (greater than volume,
negative, off step) with no balance mutation. Rests two icebergs at one price,
checks visible/hidden tranches in the public book and `/api/v3` `icebergQty`,
partially fills and refills the first tranche (engine preserves its sequence and
queue priority over the second iceberg), amends the second iceberg down while
keeping its sequence, cancels both and reconciles balances from trade rows.
Finally places and cancels a `/api/v3` `icebergQty` order.
