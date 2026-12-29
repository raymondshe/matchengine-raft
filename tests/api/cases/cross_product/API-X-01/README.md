# API-X-01 — Cross-product isolation

Checks wrong target/symbol rejection across spot `/api/v3/order`, perp
`/fapi/v1/order` and shared account, delivery positions/account, and options
contract/quote, plus unknown option underlying (`404
options_unknown_underlying`, empty positions). After cleaning and funding the
shared user's perp/delivery/options collateral, it snapshots spot balances,
perp account, delivery account and options account Oracle. A resting
place/cancel on each product (spot, perp, delivery, options) is asserted to
leave every other product's exact balances/positions/holds unchanged and to
restore its own baseline after cancel.

Per-product history endpoints are checked not to include other products'
client order ids. Finally an options long is opened against the book, verified
in `positions?underlying=QQQ`, `account?underlying=QQQ` and `/overview`, while
another symbol/unknown underlying excludes it/returns empty or error, then
closed flat and collateral withdrawn.
