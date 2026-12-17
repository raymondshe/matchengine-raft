# BFF and market-data interface conformance matrix

This matrix is the lab-test evidence for the 2026-12-16 BFF/market-data interface review
acceptance checks and the #63a–#63m implementation. It is intentionally runnable without OrbStack:

```sh
./scripts/bff-market-data-conformance.sh
```

Each row names the automated test that asserts the contract; the script runs every named test in
`order_system/` or `market_data_system/`.

| # | Review acceptance check | Automated evidence | Notes |
| -: | --- | --- | --- |
| 1 | `newClientOrderId` response fields; same-key retry after a BFF restart/replica returns the same order and never duplicates; query/cancel by `origClientOrderId` on another replica | `ledger_only_place_is_submitted_once_by_the_dispatcher`, `bff_serves_a_perp_target_and_binds_the_perp_intent`, `options_bff_native_and_binance_surfaces_round_trip` | Spot and options retry through a fresh `DemoApp`/`OptionsApiState`; perp duplicate resolution now returns the bound order/sequence instead of a second 202. |
| 2 | Cancel/amend by client id reaches terminal state within `waitMs` or an explicit pending state; terminal user-stream frames carry `clientOrderId`; no timed-out `PENDING_CANCEL` is stranded | `ledger_only_place_is_submitted_once_by_the_dispatcher`, `bff_serves_a_perp_target_and_binds_the_perp_intent`, `options_bff_native_and_binance_surfaces_round_trip`, `normalized_order_frames_carry_client_intent_and_event_ids` | Spot cancelReplace resolves by `origClientOrderId`; the spot test restarts a dispatcher after a timed-out cancel and waits for the terminal ledger/engine state. |
| 3 | `DELETE allOpenOrders?symbol=A` / `cancel-all?underlying=QQQ` isolate other symbols/underlyings, cancel >128 orders and report per-order outcomes | `options_mass_cancel_is_scoped_and_paginates_past_128`, `ledger_only_place_is_submitted_once_by_the_dispatcher`, `bff_serves_a_perp_target_and_binds_the_perp_intent` | Options covers >128 + underlying/group/expiry/side scopes across two underlyings; spot/perp cover symbol/side scoping, error envelopes and client ids in the per-order report. |
| 4 | Options `orders?symbol=A` returns only A; `positions?underlying=QQQ`/`account?underlying=QQQ` span contracts without a target; expiry rotation keeps snapshots working | `options_bff_native_and_binance_surfaces_round_trip`, `options_mass_cancel_is_scoped_and_paginates_past_128` | Includes 150-order cursor pagination and underlying-wide positions/account/margin across two QQQ expiries plus SPY isolation. |
| 5 | Fast WS delivers non-conflated `bookTicker`/depth/trade/`optionMarkPrice`; an injected sequence gap produces `resync` + fresh snapshot/REST recovery; reconnect with `afterSeq`/`after_log_index` replays private events exactly once | `fast_profile_delivers_non_conflated_depth_and_trades`, `options_mark_and_index_streams_follow_the_pricer`, `gap_notice_resyncs_and_recovers_with_fresh_depth`, `source_loss_requires_a_fresh_snapshot_before_ready`, `replay_ring_replays_after_cursor_and_resyncs_out_of_range`, `burst_pages_are_not_lost_or_duplicated_and_reconnect_backfills` | The market-data service now also serves REST `/api/v3/depth` and `/fapi/v1/depth` from the same shadow book/`lastUpdateId` as WS snapshots and fails closed while stale. |
| 6 | Expired/cutoff/close-only rejects new risk with a documented code while cancel and reduce-only still succeed | `options_bff_native_and_binance_surfaces_round_trip`, `ledger_only_place_is_submitted_once_by_the_dispatcher`, `bff_serves_a_perp_target_and_binds_the_perp_intent` | Close-only returns `CLOSE_ONLY`/`-2010 contract_not_trading` for new risk; the options test places a reduce-only order and cancels it by client id while close-only. |
| 7 | Binance-shaped order/fill history supports time/ID/cursor pagination and returns real trade id, fill time, maker/taker and fee/asset | `ledger_only_place_is_submitted_once_by_the_dispatcher`, `bff_serves_a_perp_target_and_binds_the_perp_intent`, `options_bff_native_and_binance_surfaces_round_trip` | Tests compare fill timestamps to persisted order timestamps, assert deterministic trade ids distinct from order ids, both maker/taker sides, fee asset/fee fields and cursor/fromId/time filters. Shared fee rates in these fixtures are zero; fields still project the ledger fill values. |
| 8 | REST depth matches WS `lastUpdateId`/`U`/`u`; spot/perp depth/trades/ticker/mark shapes; `exchangeInfo` symbol/status/expiry/`marketDataSymbol` match `/md/info` and `/eapi/v1/exchangeInfo` | `rest_depth_matches_ws_snapshot_and_updates`, `gap_notice_resyncs_and_recovers_with_fresh_depth`, `spot_and_perp_market_data_rest_endpoints_match_contracts`, `options_bff_native_and_binance_surfaces_round_trip`, and the #63g `/md/info` identity assertions in `market_data_system/tests/ws.rs` (`serves_the_test_page_and_info`) and `market_data_system/tests/discovery.rs` | Market-data REST depth is checked directly against a WS snapshot and subsequent delta; BFF REST shapes, kline symbol rewrite, ticker/mark/funding/OI and canonical BFF/eapi/options identity metadata are checked in their crate suites. |
| 9 | Every error uses the shared envelope with correct HTTP status/code and `retryable`/`Retry-After`; an ambiguous timeout is never `REJECTED` | `spot_perp_options_and_demo_errors_share_the_envelope`, `rate_limit_and_timeout_envelopes_keep_retry_metadata`, plus the timeout portions of the three order-entry tests | Covers 400/409/429/503/504, legacy `error` compatibility, `Retry-After`, and timeout → `PENDING_NEW`/`PENDING_CANCEL`/`PENDING_AMEND`. |
| 10 | One listen key receives normalized `executionReport`/`ORDER_TRADE_UPDATE`/`ACCOUNT_UPDATE` frames with `clientOrderId` and event cursor; reconnect has no gaps/duplicates; rotation/expiry emits `listenKeyExpired` | `normalized_order_frames_carry_client_intent_and_event_ids`, `burst_pages_are_not_lost_or_duplicated_and_reconnect_backfills`, `replay_ring_replays_after_cursor_and_resyncs_out_of_range`, `product_listen_keys_share_one_store_and_revocation_hook`, `desk_key_revocation_sends_listen_key_expired_and_closes_socket` | Covers both product protocols, shared key store, expiration/deletion hooks and cursor replay dedupe. |

## Implementation deltas found while building this matrix

- The market-data service had WS snapshots/deltas but no REST depth endpoint; `/api/v3/depth` and
  `/fapi/v1/depth` now read the same shadow book and `lastUpdateId` as the snapshot.
- Perp duplicate placement returned a generic pending 202 even when the durable intent was already
  bound; it now returns the same accepted order and engine sequence (pending remains only for an
  unbound key).
- Spot/perp mass-cancel now carries the persisted `clientOrderId` in per-order outcomes, and the
  tests assert side/symbol isolation and the shared error envelope for missing/unknown symbols.
- Options close-only tests now prove reduce-only placement and cancel remain live while new risk is
  rejected.


## Related #63n enhancement slice evidence

- `market_data_system/tests/ws.rs::all_market_ticker_arrays_and_configured_kline_intervals`
  covers the periodic sorted `!miniTicker@arr` / `!ticker@arr` frames, subscribe-time hydration,
  synthetic owners being hidden from `/info`, and a configured wider `kline_5m` subscription.
- `order_system/src/exchange_api.rs::tests::position_risk_rows_project_liquidation_and_adl_fields`
  plus the HTTP `/fapi/v1/positionRisk` assertion in `bff_serves_a_perp_target_and_binds_the_perp_intent`
  cover the read-only perp liquidation/ADL risk projection.
