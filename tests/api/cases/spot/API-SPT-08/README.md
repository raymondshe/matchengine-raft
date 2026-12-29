# API-SPT-08 — Self-trade prevention / owner identity

The public REST `PlaceTicket` does not expose engine schema-v11 STP owner
identity or modes; order projections report `selfTradePreventionMode: NONE`.
This case pins the manifest gap `rest-stp-owner-identity-not-exposed`, sends an
ignored STP field on same-owner maker/taker tickets, proves the self-trade
executes (maker + taker rows, exact balance deltas), and cancels the maker
remainder.
