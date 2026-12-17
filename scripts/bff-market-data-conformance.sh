#!/usr/bin/env bash
# Focused lab conformance matrix for the BFF/market-data interface review (§5).
# The matrix, evidence notes and implementation deltas live in
# docs/BFF_MARKET_DATA_CONFORMANCE.md.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

order_test() {
    echo "==> order_system: $1"
    cargo test --manifest-path "$ROOT/order_system/Cargo.toml" "$1" -- --nocapture
}

md_test() {
    echo "==> market_data_system: $1"
    cargo test --manifest-path "$ROOT/market_data_system/Cargo.toml" --test ws "$1" -- --nocapture
}

# Spot, perp and options end-to-end order entry/lifecycle/history/settings.
order_test ledger_only_place_is_submitted_once_by_the_dispatcher
order_test bff_serves_a_perp_target_and_binds_the_perp_intent
order_test options_bff_native_and_binance_surfaces_round_trip
order_test options_mass_cancel_is_scoped_and_paginates_past_128
order_test spot_and_perp_market_data_rest_endpoints_match_contracts

# Shared errors, retries and timeouts.
order_test spot_perp_options_and_demo_errors_share_the_envelope
order_test rate_limit_and_timeout_envelopes_keep_retry_metadata

# Unified private stream replay/frames and listen-key expiry.
order_test normalized_order_frames_carry_client_intent_and_event_ids
order_test burst_pages_are_not_lost_or_duplicated_and_reconnect_backfills
order_test replay_ring_replays_after_cursor_and_resyncs_out_of_range
order_test product_listen_keys_share_one_store_and_revocation_hook
order_test desk_key_revocation_sends_listen_key_expired_and_closes_socket

# Fast WS conflation, injected gap recovery and REST-vs-WS depth identity.
md_test rest_depth_matches_ws_snapshot_and_updates
md_test fast_profile_delivers_non_conflated_depth_and_trades
md_test options_mark_and_index_streams_follow_the_pricer
md_test gap_notice_resyncs_and_recovers_with_fresh_depth
md_test source_loss_requires_a_fresh_snapshot_before_ready
md_test serves_the_test_page_and_info

# Related #63n lab additions.
order_test position_risk_rows_project_liquidation_and_adl_fields
md_test all_market_ticker_arrays_and_configured_kline_intervals

echo "BFF/market-data conformance matrix passed."
