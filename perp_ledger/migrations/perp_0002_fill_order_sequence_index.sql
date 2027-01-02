-- Per-order trade history (`userTrades?orderId=`) filters one engine order
-- sequence inside a user's fills. The existing user/time index can order the
-- page but cannot bound that equality, so it scans the user's complete fill
-- history before returning a handful of rows. This index bounds the lookup
-- while still supplying the time/trade ordering for the returned legs.
CREATE INDEX IF NOT EXISTS perp_fills_user_order_idx
    ON perp_fills (
        stream,
        instrument_id,
        user_id,
        order_sequence,
        time_ms DESC,
        trade_id DESC
    );
