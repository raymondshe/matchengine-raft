# API-DLV-06 — Settlement and no double settlement

Checks the active delivery contract reports null settlement/no records, then
reads the expired delisted contract's immutable settlement record and per-user
rows. Each row's inverse realized PnL and base-coin settlement fee are checked
with the exact Decimal oracle against the settlement price and entry price.
Limit handling and the ignored `user_id` filter are asserted with the latter
pinned in the manifest gap `delivery-settlement-records-user-filter-ignored`.

A fixture-only `delivery-cli settle-batch` retry with identical terms must leave
the public settlement and records byte-for-byte identical (no duplicate
payout); a conflicting same-epoch price is rejected with no mutation. On a
fresh lab where the expired contract has no settlement yet, the fixture seeds a
deterministic historical record and restores delisted status. Live active
contract open-position settlement payout/insurance/shortfall needs a disposable
contract or clock fixture and is pinned as
`delivery-live-settlement-payout-fixture-required`.
