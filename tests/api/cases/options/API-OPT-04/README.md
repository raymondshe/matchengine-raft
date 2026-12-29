# API-OPT-04 — Self-trade prevention

Pins the documented REST STP gap (`options-native-stp-field-absent`): native
`PlaceTicket` has no `selfTradePreventionMode`, and an extra field is ignored.
For each of `NONE`, `EXPIRE_TAKER`, `EXPIRE_MAKER`, and `EXPIRE_BOTH`, a
same-owner resting buy and crossing IOC sell are both canceled by the engine's
`cancel_resting` STP with zero fills, no position, and an unchanged account.
Signed `/eapi/v1/order` STP modes reject `401` while the quickstart BFF lacks an
options API key (`options-private-auth-unconfigured-on-quickstart`).
