# API-DLV-02 — Inverse limit/market lifecycle

Deposits base-coin collateral for the fixed user and a second isolation account,
then checks a GTC maker buy and crossing IOC taker sell at the book mid with
exact inverse margin, worst-case hold, maker/taker base-coin fees, position
entry/margin/liquidation and `account_risk` projections. Both positions close
at a controlled second interior price: the long rests a reduce-only sell with a
fee-only reserve and the short crosses it with a reduce-only buy; realized
inverse PnL, fees, released margin and flat account/position views are checked
exactly through shared `/api/v1/perp/account`, `/api/v1/positions` and
`/delivery/v1/{account,positions,orders,mark}` plus `/api/v1/events` fill rows.

Also asserts IOC no-fill cancellation with unchanged account, FOK unfillable
rejection, market-open and reduce-only market-close inverse accounting, and
unsupported quote-volume/stop/iceberg/leverage/step/tick fields rejected before
any hold or order row. Collateral is withdrawn at the end.
