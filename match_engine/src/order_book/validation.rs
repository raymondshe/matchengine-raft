//! Order admission and amendment validation rules.

use super::*;

/// Checks an order against a symbol's declared decimal precision.
///
/// The order must belong to the configured symbol; otherwise it is refused as
/// an unsupported order. Price fields use `price_decimals`, quantity fields
/// use `quantity_decimals`.
pub(super) fn validate_order_for_symbol(
    order: &Order,
    config: &SymbolConfig,
) -> Option<RejectReason> {
    if order.symbol_id != config.symbol_id {
        return Some(RejectReason::UnsupportedOrder);
    }
    let price_ok = order.price.has_at_most_decimals(config.price_decimals)
        && order.stop_price.has_at_most_decimals(config.price_decimals)
        && order
            .trail_offset
            .has_at_most_decimals(config.price_decimals)
        && order.peg_offset.has_at_most_decimals(config.price_decimals)
        && order.price.is_multiple_of(config.price_tick)
        && order.stop_price.is_multiple_of(config.price_tick)
        && order.trail_offset.is_multiple_of(config.price_tick)
        && order.peg_offset.is_multiple_of(config.price_tick);
    if !price_ok {
        return Some(RejectReason::InvalidOrder);
    }
    match order.volume_unit {
        VolumeUnit::Base => {
            let quantity_ok = order
                .volume
                .has_at_most_decimals(config.base_asset.decimals)
                && order
                    .display_volume
                    .has_at_most_decimals(config.base_asset.decimals)
                && order
                    .hidden_volume
                    .has_at_most_decimals(config.base_asset.decimals)
                && order.volume.is_multiple_of(config.base_lot)
                && order.display_volume.is_multiple_of(config.base_lot)
                && order.hidden_volume.is_multiple_of(config.base_lot);
            if !quantity_ok {
                return Some(RejectReason::InvalidOrder);
            }
        }
        VolumeUnit::Quote => {
            // Quote volume is only supported for plain market orders. Iceberg
            // tranches and FOK semantics need base normalization that is not
            // defined yet.
            if order.display_volume > Fixed::ZERO
                || order.hidden_volume > Fixed::ZERO
                || order.tif == TimeInForce::Fok
            {
                return Some(RejectReason::InvalidOrder);
            }
            if !order
                .volume
                .has_at_most_decimals(config.quote_asset.decimals)
            {
                return Some(RejectReason::InvalidOrder);
            }
        }
    }
    None
}

/// Checks an order's shape and whether its type combination is supported;
/// `None` means the order is admissible.
///
/// The checks are split by concern so each rule stays reviewable and the
/// admission path reads as a short sequence rather than one long boolean
/// expression. Every helper returns `true` for an admissible value; the
/// caller maps any failure to [`RejectReason::InvalidOrder`].
pub(super) fn validate_order(order: &Order) -> Option<RejectReason> {
    if !has_valid_core_fields(order)
        || !has_valid_fee_rates(order)
        || !has_valid_price_fields(order)
        || !has_valid_type_combination(order)
    {
        return Some(RejectReason::InvalidOrder);
    }

    // A GTD deadline at or before the order's own timestamp is already dead.
    if let TimeInForce::Gtd(expiry) = order.tif
        && expiry <= order.timestamp
    {
        return Some(RejectReason::GtdAlreadyExpired);
    }

    None
}

/// The gross volume is positive and the displayed tranche is inside
/// `[0, volume]`.
fn has_valid_core_fields(order: &Order) -> bool {
    order.volume.is_finite()
        && order.volume > Fixed::ZERO
        && order.display_volume.is_finite()
        && order.display_volume >= Fixed::ZERO
        && order.display_volume <= order.volume
}

/// Maker and taker fee rates stay inside the engine's accepted fee range.
fn has_valid_fee_rates(order: &Order) -> bool {
    order.maker_fee_rate >= MIN_FEE_RATE
        && order.maker_fee_rate <= MAX_FEE_RATE
        && order.taker_fee_rate >= MIN_FEE_RATE
        && order.taker_fee_rate <= MAX_FEE_RATE
}

/// Price-bearing fields are finite and inside their allowed ranges.
///
/// A market order ignores its own price; a limit order (including a
/// stop-limit child) needs a positive one. A pegged order supplies `price`
/// through its reference instead. A stop price and a trailing offset are
/// non-negative (`0` means "not a stop").
fn has_valid_price_fields(order: &Order) -> bool {
    let limit_price_ok = order.live != OrderType::Limit
        || order.is_pegged()
        || (order.price.is_finite() && order.price > Fixed::ZERO);
    limit_price_ok
        && order.stop_price.is_finite()
        && order.stop_price >= Fixed::ZERO
        && order.trail_offset.is_finite()
        && order.trail_offset >= Fixed::ZERO
}

/// The order-type-specific shapes this engine defines are mutually compatible.
fn has_valid_type_combination(order: &Order) -> bool {
    has_valid_post_only_shape(order)
        && has_valid_stop_shape(order)
        && has_valid_market_to_limit_shape(order)
        && has_valid_trailing_shape(order)
        && has_valid_peg_shape(order)
}

/// Post-only is a resting limit path, never a stop or an iceberg.
fn has_valid_post_only_shape(order: &Order) -> bool {
    !order.post_only
        || (order.live == OrderType::Limit
            && !order.is_stop()
            && order.display_volume <= Fixed::ZERO)
}

/// Stops are their own admission path: no post-only, iceberg or immediate
/// execution.
fn has_valid_stop_shape(order: &Order) -> bool {
    !order.is_stop()
        || (!order.post_only && order.display_volume <= Fixed::ZERO && !order.tif.is_immediate())
}

/// Market-to-limit is a market sweep followed by a limit residual. The
/// immediate, iceberg, stop and quote combinations have no defined residual.
fn has_valid_market_to_limit_shape(order: &Order) -> bool {
    !order.market_to_limit
        || (order.live == OrderType::Market
            && !order.post_only
            && !order.is_stop()
            && !order.tif.is_immediate()
            && order.display_volume <= Fixed::ZERO
            && order.hidden_volume <= Fixed::ZERO
            && order.volume_unit != VolumeUnit::Quote)
}

/// A trailing stop uses a positive offset and derives its trigger; a fixed
/// trigger, iceberg, peg and quote volume are mutually exclusive with it.
fn has_valid_trailing_shape(order: &Order) -> bool {
    !order.is_trailing_stop()
        || (order.stop_price <= Fixed::ZERO
            && !order.post_only
            && !order.market_to_limit
            && order.display_volume <= Fixed::ZERO
            && order.hidden_volume <= Fixed::ZERO
            && order.peg.is_none()
            && order.volume_unit != VolumeUnit::Quote)
}

/// A pegged order is always a resting base-volume limit; its price is the
/// engine-computed target, never a client value.
fn has_valid_peg_shape(order: &Order) -> bool {
    if !order.is_pegged() {
        return true;
    }
    order.live == OrderType::Limit
        && order.price == Fixed::ZERO
        && !order.market_to_limit
        && !order.is_trailing_stop()
        && order.stop_price <= Fixed::ZERO
        && !order.post_only
        && order.display_volume <= Fixed::ZERO
        && order.hidden_volume <= Fixed::ZERO
        && !order.tif.is_immediate()
        && order.volume_unit != VolumeUnit::Quote
        && order.peg_offset.is_finite()
}
