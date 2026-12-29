# API-OPT-01 — Contract, chain and quote metadata

Asserts canonical contract metadata (symbol/target/underlying/strike/right,
multiplier, tick/step, fees, expiry/cutoff/settlement and precision), catalog
retention of active put/other-strike and historical settled contracts, chain
envelope/revision/paging/ETag/304 behavior and per-row mark/IV/Greeks/stress
terms, plus `/options/v1/mark` fields and decimal Greeks.

Deposits USD collateral, checks an exact independent premium/fee/required-hold
BUY quote, places a resting BUY at the same price and verifies account hold and
order `hold_amount` parity, then cancels and checks exact release. A settled
contract quote is rejected with `options_contract_not_trading`. Collateral is
withdrawn at the end.
