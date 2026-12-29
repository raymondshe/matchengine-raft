# API-SPT-09 — Market hours and target phase

Checks `exchangeInfo`/`backends` market-hours metadata agreement for SPYIUSD;
in the closed session it asserts native place/freeze and `/api/v3` place
rejections with `target_closed`, no balance mutation and no open order. On the
open 24/7 GBPUSD target it uses the fixture-only `ledger-cli close-target`
hook (operator recovery `open-target` always runs afterward) to verify the
close-only phase projection, native/v3 new-order and amend rejection, allowed
cancel with exact hold release, and accept/reject behavior after reopening.
