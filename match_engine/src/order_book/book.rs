//! Core order-book operations.

use super::validation::{validate_order, validate_order_for_symbol};
use super::*;

impl OrderBook {
    /// Creates a new, empty order book.
    ///
    /// The order book starts with no bids or asks, no parked stops, and the
    /// sequence counter initialized to 0.
    pub fn new() -> Self {
        Self {
            bids: BTreeMap::new(),
            asks: BTreeMap::new(),
            sequence: 0,
            stops: BTreeMap::new(),
            stop_index: StopIndex::default(),
            expiries: ExpiryIndex::default(),
            pegs: PegIndex::default(),
            live_sequences: HashSet::new(),
            peg_references: None,
            peg_references_stale: true,
            trailing_scratch: Vec::new(),
            last_trade_price: None,
            depth_journal: Vec::new(),
            record_depth: false,
        }
    }

    /// Takes the next replicated market/mutation sequence.
    ///
    /// Every mutating request consumes exactly one: `Place` uses it as the
    /// order sequence, `Cancel`/`PurgeExpired` as the event anchor, and `Amend`
    /// as the event anchor (and the re-inserted order's sequence when priority
    /// is lost). The counter is part of the replicated state and snapshots.
    pub fn next_market_sequence(&mut self) -> u64 {
        let sequence = self.sequence;
        self.sequence += 1;
        sequence
    }

    /// Records a trade print and advances every parked trailing stop.
    ///
    /// The reference is a high-water mark for a sell stop and a low-water mark
    /// for a buy stop. Updates are internal state (no event); only a later
    /// election publishes a trigger. Prices are positive, so zero is an
    /// unambiguous "not initialised" sentinel.
    ///
    /// Only the trailing index is walked, and the trigger index and elected set
    /// are updated in place: a print never rescans fixed stops or the book.
    fn observe_trade(&mut self, price: Fixed) {
        let previous = self.last_trade_price;
        self.last_trade_price = Some(price);
        self.peg_references_stale = true;
        if self.stop_index.has_trailing() {
            // Visit only stops whose high/low-water reference this print
            // improves. Reuse the scratch buffer across prints instead of
            // allocating a fresh sequence list for every trade.
            let mut trailing = std::mem::take(&mut self.trailing_scratch);
            trailing.clear();
            self.stop_index
                .collect_trailing_updates(price, &mut trailing);
            trailing.sort_unstable();
            for sequence in trailing.iter().copied() {
                let Some(stop) = self.stops.get(&sequence).copied() else {
                    continue;
                };
                let old_trigger = indexes::indexed_trigger(&stop);
                let old_reference = stop.trail_reference;
                let mut updated = stop;
                if updated.trail_reference <= Fixed::ZERO {
                    updated.trail_reference = price;
                } else {
                    match updated.side {
                        OrderSide::Buy => {
                            if price < updated.trail_reference {
                                updated.trail_reference = price;
                            }
                        }
                        OrderSide::Sell => {
                            if price > updated.trail_reference {
                                updated.trail_reference = price;
                            }
                        }
                    }
                }
                updated.stop_price = updated.trailing_trigger().unwrap_or(Fixed::ZERO);
                if updated.trail_reference == old_reference && updated.stop_price == stop.stop_price
                {
                    continue;
                }
                self.stop_index.retrigger_trailing(
                    &updated,
                    old_trigger,
                    old_reference,
                    self.last_trade_price,
                );
                self.stops.insert(sequence, updated);
            }
            self.trailing_scratch = trailing;
        }
        // Move election membership for the price change itself. The range walk
        // only touches triggers between the two prints.
        self.stop_index.on_last_trade(previous, price);
    }

    /// Notes that one resting order left the book, removing it from the peg
    /// index as well.
    fn note_peg_removed(&mut self, order: &Order) {
        self.pegs.remove(order);
    }

    /// Appends one depth change when the journal is enabled.
    fn record_depth_change(
        &mut self,
        side: OrderSide,
        price: Fixed,
        delta_volume: Fixed,
        delta_orders: i32,
    ) {
        if self.record_depth {
            self.depth_journal.push(DepthChange {
                side,
                price,
                delta_volume,
                delta_orders,
            });
        }
    }

    /// Returns the current best (highest) bid price order.
    ///
    /// The best bid is the highest price any buyer is willing to pay.
    /// Returns `None` if there are no bid orders in the book.
    pub fn best_bid(&self) -> Option<&Order> {
        self.bids.first_key_value().map(|(_key, value)| value)
    }

    /// Returns the current best (lowest) ask price order.
    ///
    /// The best ask is the lowest price any seller is willing to accept.
    /// Returns `None` if there are no ask orders in the book.
    pub fn best_ask(&self) -> Option<&Order> {
        self.asks.first_key_value().map(|(_key, value)| value)
    }

    /// Best bid excluding pegged orders.
    fn best_non_pegged_bid(&self) -> Option<&Order> {
        self.bids.values().find(|order| !order.is_pegged())
    }

    /// Best ask excluding pegged orders.
    fn best_non_pegged_ask(&self) -> Option<&Order> {
        self.asks.values().find(|order| !order.is_pegged())
    }

    /// Captures the prices a peg pass needs, scanning each ladder at most once.
    fn peg_references(&self) -> PegReferences {
        PegReferences {
            non_pegged_bid: self.best_non_pegged_bid().map(|order| order.price),
            non_pegged_ask: self.best_non_pegged_ask().map(|order| order.price),
            last_trade: self.last_trade_price,
        }
    }

    /// Whether the reference this peg uses moved since the previous pass.
    fn peg_reference_changed(
        peg: PegReference,
        side: OrderSide,
        previous: Option<&PegReferences>,
        current: &PegReferences,
    ) -> bool {
        let Some(previous) = previous else {
            return true;
        };
        match peg {
            PegReference::Primary => match side {
                OrderSide::Buy => previous.non_pegged_bid != current.non_pegged_bid,
                OrderSide::Sell => previous.non_pegged_ask != current.non_pegged_ask,
            },
            PegReference::Midpoint => {
                previous.non_pegged_bid != current.non_pegged_bid
                    || previous.non_pegged_ask != current.non_pegged_ask
            }
            PegReference::LastTrade => previous.last_trade != current.last_trade,
        }
    }

    /// Computes a peg's target price from the pass's captured references.
    fn peg_target(
        &self,
        peg: PegReference,
        offset: Fixed,
        side: OrderSide,
        references: &PegReferences,
    ) -> Result<Fixed, RejectReason> {
        // Compute only the reference this peg type actually needs: LastTrade
        // needs neither BBO, and Primary needs one side. Both were previously
        // walked on every peg, which is expensive when pegs cluster at the top
        // of the ladder.
        let reference = match peg {
            PegReference::Primary => match side {
                OrderSide::Buy => references.non_pegged_bid,
                OrderSide::Sell => references.non_pegged_ask,
            },
            PegReference::Midpoint => {
                match (references.non_pegged_bid, references.non_pegged_ask) {
                    (Some(bid), Some(ask)) => bid.midpoint(ask),
                    _ => None,
                }
            }
            PegReference::LastTrade => references.last_trade,
        };
        let Some(reference) = reference else {
            return Err(RejectReason::PegReferenceUnavailable);
        };
        let target = reference.saturating_add(offset);
        if target <= Fixed::ZERO {
            return Err(RejectReason::InvalidOrder);
        }
        let crosses = match side {
            OrderSide::Buy => self.best_ask().is_some_and(|ask| target >= ask.price),
            OrderSide::Sell => self.best_bid().is_some_and(|bid| target <= bid.price),
        };
        if crosses {
            return Err(RejectReason::PegWouldCross);
        }
        Ok(target)
    }

    /// Reprices every resting pegged order once against the current non-pegged
    /// liquidity, in deterministic side/sequence order.
    ///
    /// The pass returns the amendments and cancellations for the caller to
    /// publish. `StateMachineStore::apply` calls it after every mutating
    /// request; direct `OrderBook` callers can invoke it explicitly.
    pub fn reprice_pegged(&mut self) -> Vec<PegUpdate> {
        // The common book has no pegs. Skip the two full-ladder scans instead
        // of collecting empty key lists on every mutating request.
        if self.pegs.is_empty() || !self.peg_references_stale {
            return Vec::new();
        }
        let current = self.peg_references();
        let previous = self.peg_references;
        let bid_keys: Vec<BidKey> = self.pegs.bids.iter().copied().collect();
        let ask_keys: Vec<AskKey> = self.pegs.asks.iter().copied().collect();

        let mut updates = Vec::new();
        for key in bid_keys {
            let Some(order) = self.bids.get(&key).copied() else {
                continue;
            };
            let Some(peg) = order.peg else {
                continue;
            };
            if !Self::peg_reference_changed(peg, OrderSide::Buy, previous.as_ref(), &current) {
                continue;
            }
            self.reprice_one_peg(
                OrderSide::Buy,
                key.price,
                key.sequence,
                &current,
                &mut updates,
            );
        }
        for key in ask_keys {
            let Some(order) = self.asks.get(&key).copied() else {
                continue;
            };
            let Some(peg) = order.peg else {
                continue;
            };
            if !Self::peg_reference_changed(peg, OrderSide::Sell, previous.as_ref(), &current) {
                continue;
            }
            self.reprice_one_peg(
                OrderSide::Sell,
                key.price,
                key.sequence,
                &current,
                &mut updates,
            );
        }
        self.peg_references = Some(current);
        self.peg_references_stale = false;
        updates
    }

    fn reprice_one_peg(
        &mut self,
        side: OrderSide,
        price: Fixed,
        sequence: u64,
        references: &PegReferences,
        updates: &mut Vec<PegUpdate>,
    ) {
        let order = match side {
            OrderSide::Buy => self.bids.get(&BidKey { price, sequence }).copied(),
            OrderSide::Sell => self.asks.get(&AskKey { price, sequence }).copied(),
        };
        let Some(order) = order else {
            return;
        };
        let Some(peg) = order.peg else {
            return;
        };

        let target = match self.peg_target(peg, order.peg_offset, side, references) {
            Ok(target) => target,
            Err(reason) => {
                match side {
                    OrderSide::Buy => self.bids.remove(&BidKey { price, sequence }),
                    OrderSide::Sell => self.asks.remove(&AskKey { price, sequence }),
                };
                self.expiries.remove(&order);
                self.note_peg_removed(&order);
                self.live_sequences.remove(&order.sequence);
                self.record_depth_change(side, order.price, -order.volume, -1);
                updates.push(PegUpdate::Cancelled { order, reason });
                return;
            }
        };
        if target == order.price {
            return;
        }

        match side {
            OrderSide::Buy => {
                self.bids.remove(&BidKey { price, sequence });
            }
            OrderSide::Sell => {
                self.asks.remove(&AskKey { price, sequence });
            }
        }
        self.record_depth_change(side, order.price, -order.volume, -1);
        self.expiries.remove(&order);

        let market_seq = self.next_market_sequence();
        let mut updated = order;
        updated.price = target;
        updated.sequence = market_seq;
        self.live_sequences.remove(&order.sequence);
        self.live_sequences.insert(market_seq);
        match side {
            OrderSide::Buy => {
                self.bids.insert(
                    BidKey {
                        price: target,
                        sequence: market_seq,
                    },
                    updated,
                );
            }
            OrderSide::Sell => {
                self.asks.insert(
                    AskKey {
                        price: target,
                        sequence: market_seq,
                    },
                    updated,
                );
            }
        }
        self.expiries.insert(&updated, false);
        self.pegs.reinsert(&order, &updated);
        self.record_depth_change(side, target, updated.volume, 1);
        updates.push(PegUpdate::Amended(Amendment {
            market_seq,
            order: updated,
            previous_sequence: sequence,
            previous_price: price,
            previous_volume: order.open_volume(),
        }));
    }

    /// Inserts an order directly into the book without attempting to match it.
    ///
    /// This is a low-level operation used primarily when rebuilding the
    /// order book from a snapshot. For normal order processing, use
    /// `place_order` instead which will attempt to match the order first.
    ///
    /// # Arguments
    ///
    /// * `order` - The order to insert into the book
    pub fn insert_order(&mut self, order: &Order) {
        match order.side {
            OrderSide::Buy => {
                self.bids.insert(
                    BidKey {
                        price: order.price,
                        sequence: order.sequence,
                    },
                    *order,
                );
            }
            OrderSide::Sell => {
                self.asks.insert(
                    AskKey {
                        price: order.price,
                        sequence: order.sequence,
                    },
                    *order,
                );
            }
        }
        self.expiries.insert(order, false);
        self.live_sequences.insert(order.sequence);
        self.peg_references_stale = true;
        if order.is_pegged() {
            self.pegs.insert(order);
        }
    }

    /// Places an order into the book, attempting to match it with existing orders first.
    ///
    /// This is the main entry point for order processing. The order is assigned
    /// the next sequence number and then:
    /// 1. For buy orders: matches against asks starting from the best price
    /// 2. For sell orders: matches against bids starting from the best price
    /// 3. Any remaining quantity is added to the book
    ///
    /// Only the trades are returned; see [`OrderBook::execute_order`] for the
    /// rest of the outcome (rested volume, cancellations, stop elections and
    /// rejections), which is what the state machine needs to emit events.
    ///
    /// # Arguments
    ///
    /// * `order` - The order to place (will have its sequence number set)
    ///
    /// # Returns
    ///
    /// A vector of `MatchResult` representing all trades that occurred,
    /// or an empty vector if no matches were made.
    pub fn place_order(&mut self, order: &mut Order) -> Vec<MatchResult> {
        self.execute_order(order).fills
    }

    /// Runs one submitted order through its whole lifecycle: validation, stop
    /// parking, the sweep, the rest or cancellation of the remainder, and the
    /// stop cascade the trades may elect.
    ///
    /// This is the deterministic core `apply` runs: everything it decides comes
    /// from the order (as recorded in the log) and the book itself. No clock is
    /// read — the order's intake timestamp drives the automatic GTD purge, `Day`
    /// waits for an explicit `PurgeExpired`, and stop elections follow the last
    /// trade price, part of the replicated state.
    ///
    /// # Arguments
    ///
    /// * `order` - The order to process (will have its sequence number set)
    pub fn execute_order(&mut self, order: &mut Order) -> Outcome {
        self.execute_order_inner(order, &SymbolConfig::default())
    }

    /// Executes an order with the configured symbol's precision configuration.
    ///
    /// Accepts either an owned config or a borrow, so the replicated state
    /// machine can pass its immutable `SymbolConfig` without cloning the two
    /// owned `AssetId.code` strings on every applied order.
    ///
    /// The configuration is authoritative at apply time: it rejects an
    /// unsupported `symbol_id` and any price/quantity with more fractional
    /// digits than the symbol declares. [`OrderBook::execute_order`] keeps the
    /// legacy unchecked path for unit tests and callers that already validated.
    pub fn execute_order_with_symbol(
        &mut self,
        order: &mut Order,
        config: impl std::borrow::Borrow<SymbolConfig>,
    ) -> Outcome {
        self.execute_order_inner(order, config.borrow())
    }

    /// Consumes the next sequence and returns a rejected outcome without
    /// touching the book. Used when the symbol is unknown or differs from this
    /// process's configured symbol.
    pub fn reject_order(&mut self, order: &mut Order, reason: RejectReason) -> Outcome {
        order.sequence = self.next_market_sequence();
        Outcome {
            market_seq: order.sequence,
            rejected: Some(reason),
            ..Outcome::default()
        }
    }

    fn execute_order_inner(&mut self, order: &mut Order, config: &SymbolConfig) -> Outcome {
        order.sequence = self.next_market_sequence();

        let mut outcome = Outcome {
            market_seq: order.sequence,
            ..Outcome::default()
        };
        Self::take_requested_volume(order);

        if let Err(reason) = Self::normalize_quote_order(order, config) {
            outcome.rejected = Some(reason);
            return outcome;
        }

        if let Some(reason) =
            validate_order(order).or_else(|| validate_order_for_symbol(order, config))
        {
            outcome.rejected = Some(reason);
            return outcome;
        }

        if let Err(reason) = self.resolve_peg_price(order) {
            outcome.rejected = Some(reason);
            return outcome;
        }

        self.purge_gtd_for_request(order, &mut outcome);

        // A stop order parks off the book; it is only ever elected by a *new*
        // trade, so one the last trade already crosses is refused on entry.
        if order.is_stop() {
            self.park_stop(order, &mut outcome);
            return outcome;
        }

        // Post-only never takes liquidity: rest it whole or refuse it.
        if order.post_only {
            self.execute_post_only(order, &mut outcome);
            return outcome;
        }

        // Fill-or-kill: the whole quantity must be there, or nothing happens.
        if order.tif == TimeInForce::Fok && self.fillable_volume(order, config.stp) < order.volume {
            outcome.rejected = Some(RejectReason::FokUnfillable);
            return outcome;
        }

        self.execute_sweep(order, config, &mut outcome);
        outcome
    }

    /// Preserves the client's original gross amount when it was omitted.
    fn take_requested_volume(order: &mut Order) {
        if order.requested_volume == Fixed::ZERO {
            order.requested_volume = order.volume;
            order.requested_volume_unit = order.volume_unit;
        }
    }

    /// Validates quote-denominated orders and normalizes a quote limit into a
    /// base-denominated resting order at its limit price.
    fn normalize_quote_order(order: &mut Order, config: &SymbolConfig) -> Result<(), RejectReason> {
        if order.volume_unit != VolumeUnit::Quote {
            return Ok(());
        }
        // Quote volume currently supports plain limit/market orders. Mixed
        // unit normalization for iceberg tranches/FOK is not defined yet.
        if order.display_volume > Fixed::ZERO
            || order.hidden_volume > Fixed::ZERO
            || order.tif == TimeInForce::Fok
            || !order
                .volume
                .has_at_most_decimals(config.quote_asset.decimals)
            || !order
                .requested_volume
                .has_at_most_decimals(config.quote_asset.decimals)
        {
            return Err(RejectReason::InvalidOrder);
        }
        if order.live != OrderType::Limit {
            return Ok(());
        }

        // A quote limit order becomes a base-denominated resting order at its
        // limit price. The original quote amount stays on the order.
        // `checked_div` rejects a zero price and a result that does not fit
        // the fixed-point range before any book state changes.
        let Some(base) = order.volume.checked_div(order.price) else {
            return Err(RejectReason::InvalidOrder);
        };
        let base = base.floor_to_multiple(config.base_lot);
        if base <= Fixed::ZERO {
            return Err(RejectReason::InvalidOrder);
        }
        order.volume = base;
        order.volume_unit = VolumeUnit::Base;
        Ok(())
    }

    /// Resolves a pegged order's engine-computed price before shape validation
    /// and matching.
    fn resolve_peg_price(&self, order: &mut Order) -> Result<(), RejectReason> {
        if !order.is_pegged() {
            return Ok(());
        }
        let peg = order.peg.ok_or(RejectReason::InvalidOrder)?;
        let references = self.peg_references();
        order.price = self.peg_target(peg, order.peg_offset, order.side, &references)?;
        Ok(())
    }

    /// Purges due GTD orders at the taker's intake timestamp.
    fn purge_gtd_for_request(&mut self, order: &Order, outcome: &mut Outcome) {
        // Every admissible mutating request advances the GTD clock: the
        // taker's intake timestamp is the trigger time and its sequence anchors
        // the expiry events. `Day` needs a market close, so only the explicit
        // `PurgeExpired` request evicts it.
        if self.has_gtd_deadlines() {
            outcome.expired = self.purge_due_gtd(order.timestamp);
        }
    }

    /// Parks a stop order, or rejects one the last trade already elected.
    fn park_stop(&mut self, order: &mut Order, outcome: &mut Outcome) {
        if order.is_trailing_stop() {
            // The client's reference is ignored; it is engine state.
            order.trail_reference = self.last_trade_price.unwrap_or(Fixed::ZERO);
            order.stop_price = order.trailing_trigger().unwrap_or(Fixed::ZERO);
        }
        if self
            .last_trade_price
            .is_some_and(|last| order.stop_elected(last))
        {
            outcome.rejected = Some(RejectReason::StopWouldTrigger);
        } else {
            self.stops.insert(order.sequence, *order);
            self.stop_index.insert(order, self.last_trade_price);
            self.expiries.insert(order, true);
            self.live_sequences.insert(order.sequence);
            outcome.parked = true;
        }
    }

    /// Rests a post-only order whole, or rejects it when it would cross.
    fn execute_post_only(&mut self, order: &mut Order, outcome: &mut Outcome) {
        if self.would_cross(order) {
            outcome.rejected = Some(RejectReason::PostOnlyWouldCross);
        } else {
            outcome.resting = Some(self.rest(order, order.volume));
        }
    }

    /// Sweeps the opposite side, applies a market-to-limit residual, and either
    /// rests or cancels the remainder.
    fn execute_sweep(&mut self, order: &mut Order, config: &SymbolConfig, outcome: &mut Outcome) {
        // A market order sweeps every level; a limit order stops at its price.
        let limit = match order.live {
            OrderType::Market => None,
            OrderType::Limit => Some(order.price),
        };
        let (fills, remainder, stp_prevented) =
            self.sweep(order, limit, config, &mut outcome.stp_cancelled);
        outcome.fills = fills;
        if stp_prevented {
            outcome.cancel_reason = Some(RejectReason::SelfTradePrevented);
        }
        if order.market_to_limit
            && remainder > Fixed::ZERO
            && let Some(print) = outcome.fills.last()
        {
            // The market part has consumed every better level. The residual is
            // now an ordinary limit at the final execution price.
            order.price = print.maker.price;
            order.live = OrderType::Limit;
            order.market_to_limit = false;
        }

        if remainder > Fixed::ZERO {
            if stp_prevented
                || order.volume_unit == VolumeUnit::Quote
                || order.tif.is_immediate()
                || order.live == OrderType::Market
            {
                // Quote-market leftovers, IOC/FOK remainders, STP-stopped
                // takers and market remainders are cancelled; they never rest.
                outcome.cancelled = Some(remainder);
            } else {
                outcome.resting = Some(self.rest(order, remainder));
            }
        }

        // Every print advances the last trade price and any trailing stops.
        for print in &outcome.fills {
            self.observe_trade(print.maker.price);
        }
        self.run_stops(outcome, config);
    }

    /// Cancels an existing order from the book or from the parked stops.
    ///
    /// # Arguments
    ///
    /// * `order` - The order to cancel (must have the correct price and sequence;
    ///   a parked stop is matched by side and sequence, since its price is a
    ///   trigger rather than a book key)
    ///
    /// # Returns
    ///
    /// The cancelled order if found, or `None` if no matching order was in the book.
    pub fn cancel(&mut self, order: &Order) -> Option<Order> {
        // A parked stop is off the book: side + sequence identifies it.
        if let Some(stop) = self
            .stops
            .get(&order.sequence)
            .copied()
            .filter(|stop| stop.side == order.side)
        {
            self.stops.remove(&stop.sequence);
            self.stop_index.remove(&stop);
            self.expiries.remove(&stop);
            self.live_sequences.remove(&stop.sequence);
            return Some(stop);
        }

        let removed = match order.side {
            OrderSide::Buy => self.bids.remove(&BidKey {
                price: order.price,
                sequence: order.sequence,
            }),
            OrderSide::Sell => self.asks.remove(&AskKey {
                price: order.price,
                sequence: order.sequence,
            }),
        };
        if let Some(cancelled) = removed {
            self.expiries.remove(&cancelled);
            self.note_peg_removed(&cancelled);
            self.live_sequences.remove(&cancelled.sequence);
            self.peg_references_stale = true;
            self.record_depth_change(cancelled.side, cancelled.price, -cancelled.volume, -1);
        }
        removed
    }

    /// Amends the price, open volume and/or stop trigger of a resting order.
    ///
    /// The key identifies the order exactly like [`OrderBook::cancel`]: side +
    /// current price + sequence for a book order, or side + sequence for a
    /// parked stop. `price`, `volume` and the key's `stop_price` are the new
    /// values; `None` (and `stop_price == 0`) leaves a field unchanged.
    ///
    /// Priority follows the usual exchange rule for book orders:
    ///
    /// - same price and an open volume that does not grow: the order keeps its
    ///   sequence, so it keeps time priority and is updated in place;
    /// - a new price or a larger open volume: the order is re-inserted with a
    ///   new sequence, so it loses time priority. The returned [`Amendment`]
    ///   carries the identity to use from now on.
    ///
    /// Icebergs keep their display tranche: the amended volume is the new
    /// **open** volume, split into `min(display_volume, volume)` visible and
    /// the rest hidden. A parked stop keeps its sequence and remains parked;
    /// changing its trigger to one the last trade already crosses is refused
    /// ([`AmendError::StopWouldTrigger`]).
    ///
    /// An amendment whose new price would cross the opposite side is refused
    /// ([`AmendError::WouldCross`]): a resting book must never cross, so taking
    /// liquidity is cancel + place.
    pub fn amend(
        &mut self,
        key: &Order,
        price: Option<Fixed>,
        volume: Option<Fixed>,
    ) -> Result<Amendment, AmendError> {
        let market_seq = self.next_market_sequence();
        self.amend_with_sequence(key, price, volume, market_seq)
    }

    /// [`OrderBook::amend`] with the request's market sequence already assigned.
    ///
    /// The caller (`apply`) takes the sequence and runs the automatic purge
    /// before calling this, so the amendment and the expiries it may trigger
    /// share one anchor.
    pub fn amend_with_sequence(
        &mut self,
        key: &Order,
        price: Option<Fixed>,
        volume: Option<Fixed>,
        market_seq: u64,
    ) -> Result<Amendment, AmendError> {
        validate_amend_inputs(key, price, volume)?;

        if let Some(amendment) = self.amend_parked_stop(key, price, volume, market_seq)? {
            return Ok(amendment);
        }

        // A stop trigger on a key that did not match a parked stop would
        // silently turn a book order into a stop; refuse it.
        if key.stop_price > Fixed::ZERO || key.trail_offset > Fixed::ZERO {
            return Err(AmendError::UnsupportedType);
        }

        let stored = self.resting_order(key)?;
        if stored.live != OrderType::Limit {
            return Err(AmendError::NotResting);
        }
        if !stored.is_pegged() && (key.peg.is_some() || key.peg_offset != Fixed::ZERO) {
            return Err(AmendError::UnsupportedType);
        }

        let values = self.resolve_amend_values(&stored, key, price, volume)?;
        if !stored.is_pegged()
            && values.price != stored.price
            && self.amend_would_cross(key.side, values.price)
        {
            return Err(AmendError::WouldCross);
        }
        Ok(self.apply_book_amendment(key, stored, values, market_seq))
    }

    /// Applies an amendment to a parked stop, if `key` names one.
    ///
    /// Parked stops keep their identity (side + sequence) and trigger index;
    /// a trailing stop derives its trigger from the new offset. `Ok(None)`
    /// means no parked stop matched and the caller should look in the book.
    fn amend_parked_stop(
        &mut self,
        key: &Order,
        price: Option<Fixed>,
        volume: Option<Fixed>,
        market_seq: u64,
    ) -> Result<Option<Amendment>, AmendError> {
        let Some(stop) = self
            .stops
            .get(&key.sequence)
            .copied()
            .filter(|stop| stop.side == key.side)
        else {
            return Ok(None);
        };

        if stop.live == OrderType::Market && price.is_some() {
            return Err(AmendError::UnsupportedType);
        }

        let (new_stop_price, new_trail_offset) = amended_stop_trigger(&stop, key)?;
        if new_stop_price > Fixed::ZERO
            && let Some(last) = self.last_trade_price
            && stop_is_elected(stop.side, last, new_stop_price)
        {
            return Err(AmendError::StopWouldTrigger);
        }

        let old_trigger = indexes::indexed_trigger(&stop);
        let mut updated = stop;
        updated.stop_price = new_stop_price;
        updated.trail_offset = new_trail_offset;
        if stop.live == OrderType::Limit {
            updated.price = price.unwrap_or(stop.price);
        }
        updated.volume = volume.unwrap_or(stop.volume);
        self.stop_index
            .retrigger(&updated, old_trigger, self.last_trade_price);
        self.stops.insert(updated.sequence, updated);

        Ok(Some(Amendment {
            market_seq,
            order: updated,
            previous_sequence: stop.sequence,
            previous_price: stop.price,
            previous_volume: stop.open_volume(),
        }))
    }

    /// Looks up a resting book order by the caller's side, price and sequence.
    fn resting_order(&self, key: &Order) -> Result<Order, AmendError> {
        match key.side {
            OrderSide::Buy => self
                .bids
                .get(&BidKey {
                    price: key.price,
                    sequence: key.sequence,
                })
                .copied()
                .ok_or(AmendError::NotFound),
            OrderSide::Sell => self
                .asks
                .get(&AskKey {
                    price: key.price,
                    sequence: key.sequence,
                })
                .copied()
                .ok_or(AmendError::NotFound),
        }
    }

    /// Resolves the post-amendment price, open volume and peg offset.
    fn resolve_amend_values(
        &self,
        stored: &Order,
        key: &Order,
        price: Option<Fixed>,
        volume: Option<Fixed>,
    ) -> Result<AmendValues, AmendError> {
        if !stored.is_pegged() {
            return Ok(AmendValues {
                price: price.unwrap_or(stored.price),
                open_volume: volume.unwrap_or(stored.open_volume()),
                peg_offset: None,
            });
        }

        if price.is_some() {
            return Err(AmendError::UnsupportedType);
        }
        if key.peg.is_some() && key.peg != stored.peg {
            return Err(AmendError::UnsupportedType);
        }
        let new_offset = if key.peg_offset != Fixed::ZERO {
            key.peg_offset
        } else {
            stored.peg_offset
        };
        let peg = stored.peg.ok_or(AmendError::UnsupportedType)?;
        let references = self.peg_references();
        let target = self
            .peg_target(peg, new_offset, key.side, &references)
            .map_err(peg_amend_error)?;
        let new_open_volume = volume.unwrap_or(stored.open_volume());
        if new_open_volume <= Fixed::ZERO {
            return Err(AmendError::InvalidVolume);
        }
        Ok(AmendValues {
            price: target,
            open_volume: new_open_volume,
            peg_offset: Some(new_offset),
        })
    }

    /// `true` when a non-pegged amendment price would cross the opposite side.
    fn amend_would_cross(&self, side: OrderSide, price: Fixed) -> bool {
        match side {
            OrderSide::Buy => self.best_ask().is_some_and(|ask| ask.price <= price),
            OrderSide::Sell => self.best_bid().is_some_and(|bid| bid.price >= price),
        }
    }

    /// Applies a resolved amendment to the book and keeps the side indexes and
    /// depth journal in sync.
    fn apply_book_amendment(
        &mut self,
        key: &Order,
        stored: Order,
        values: AmendValues,
        market_seq: u64,
    ) -> Amendment {
        let previous_visible = stored.volume;
        let (amendment, reinserted) = match key.side {
            OrderSide::Buy => amend_in_map(
                &mut self.bids,
                BidKey {
                    price: key.price,
                    sequence: key.sequence,
                },
                stored,
                values,
                market_seq,
                |price, sequence| BidKey { price, sequence },
            ),
            OrderSide::Sell => amend_in_map(
                &mut self.asks,
                AskKey {
                    price: key.price,
                    sequence: key.sequence,
                },
                stored,
                values,
                market_seq,
                |price, sequence| AskKey { price, sequence },
            ),
        };
        if reinserted {
            self.expiries.reinsert(&stored, &amendment.order, false);
            self.pegs.reinsert(&stored, &amendment.order);
            self.live_sequences.remove(&stored.sequence);
            self.live_sequences.insert(amendment.order.sequence);
            self.record_depth_change(key.side, amendment.previous_price, -previous_visible, -1);
            self.record_depth_change(key.side, amendment.order.price, amendment.order.volume, 1);
        } else if amendment.order.volume != previous_visible {
            self.record_depth_change(
                key.side,
                amendment.order.price,
                amendment.order.volume - previous_visible,
                0,
            );
        }
        self.peg_references_stale = true;
        amendment
    }

    /// Volume of `order` that is still resting after [`OrderBook::place_order`], if any.
    ///
    /// `place_order` does not write the unfilled remainder back into the caller's order, so this
    /// looks the order up by the key it would have been stored under. `None` means the order was
    /// either fully filled or never rested. The value is exactly the volume in the book, which
    /// matters when emitting events: deriving it as `submitted - filled` can differ in the last
    /// floating-point bit.
    pub fn resting_volume(&self, order: &Order) -> Option<Fixed> {
        match order.side {
            OrderSide::Buy => self
                .bids
                .get(&BidKey {
                    price: order.price,
                    sequence: order.sequence,
                })
                .map(|resting| resting.volume),
            OrderSide::Sell => self
                .asks
                .get(&AskKey {
                    price: order.price,
                    sequence: order.sequence,
                })
                .map(|resting| resting.volume),
        }
    }

    /// Rests `total` of unfilled volume for `order` on its own side of the book.
    ///
    /// A plain order rests whole; an iceberg rests one display tranche and moves
    /// the remainder into its hidden reserve, which is invisible to depth and
    /// to [`OrderBook::resting_volume`] until the sweep consumes the tranche and
    /// draws the next one out of it.
    /// Returns the visible tranche that went into the book (all of `total`
    /// for a plain order), so callers do not have to look it up again.
    fn rest(&mut self, order: &Order, total: Fixed) -> Fixed {
        let visible = if order.display_volume > Fixed::ZERO {
            order.display_volume.min(total)
        } else {
            total
        };
        let mut resting = *order;
        resting.volume = visible;
        resting.hidden_volume = total - visible;

        match order.side {
            OrderSide::Buy => {
                self.bids.insert(
                    BidKey {
                        price: order.price,
                        sequence: order.sequence,
                    },
                    resting,
                );
            }
            OrderSide::Sell => {
                self.asks.insert(
                    AskKey {
                        price: order.price,
                        sequence: order.sequence,
                    },
                    resting,
                );
            }
        }
        self.expiries.insert(order, false);
        self.live_sequences.insert(order.sequence);
        self.peg_references_stale = true;
        if order.is_pegged() {
            self.pegs.insert(order);
        }
        self.record_depth_change(order.side, order.price, visible, 1);

        visible
    }

    /// Sweeps the opposite side of the book, returning the trades it executed
    /// and the volume that could not execute.
    ///
    /// `limit` bounds the execution price: `None` (a market order) sweeps every
    /// resting level, `Some(price)` stops as soon as the best level is away from
    /// it. Only the resting side is touched; resting or cancelling the remainder
    /// is the caller's decision.
    ///
    /// A fully consumed iceberg draws its next tranche out of its hidden reserve
    /// instead of leaving the book and the taker keeps matching it, exactly as
    /// OrderBook-rs replenishes an iceberg tranche: to the taker it looks like
    /// several orders queued at that price.
    fn sweep(
        &mut self,
        order: &Order,
        limit: Option<Fixed>,
        config: &SymbolConfig,
        stp_cancelled: &mut Vec<StpCancel>,
    ) -> (Vec<MatchResult>, Fixed, bool) {
        // The journal and the expiry index are separate fields, so the resting
        // side and both can be borrowed together without a second pass.
        let record = self.record_depth;
        // Books without expiring orders skip the per-fill index maintenance.
        let track_expiry = self.expiries.has_any();
        self.peg_references_stale = true;
        match order.side {
            OrderSide::Buy => Self::sweep_side(
                &mut self.asks,
                order,
                limit,
                SweepContext {
                    config,
                    record,
                    journal: &mut self.depth_journal,
                    expiries: &mut self.expiries,
                    pegs: &mut self.pegs,
                    live: &mut self.live_sequences,
                    track_expiry,
                    stp_cancelled,
                },
            ),
            OrderSide::Sell => Self::sweep_side(
                &mut self.bids,
                order,
                limit,
                SweepContext {
                    config,
                    record,
                    journal: &mut self.depth_journal,
                    expiries: &mut self.expiries,
                    pegs: &mut self.pegs,
                    live: &mut self.live_sequences,
                    track_expiry,
                    stp_cancelled,
                },
            ),
        }
    }

    /// Shared sweep loop for one resting side; see [`OrderBook::sweep`].
    ///
    /// Generic over the key type so bids and asks run the same loop: a sweep
    /// never rebuilds a key, it only walks `first_entry`.
    fn sweep_side<K: Ord>(
        resting: &mut BTreeMap<K, Order>,
        order: &Order,
        limit: Option<Fixed>,
        mut context: SweepContext<'_>,
    ) -> (Vec<MatchResult>, Fixed, bool) {
        let mut results = Vec::new();
        let mut remaining = order.volume;
        let mut taker_prevented = false;
        let mode = Self::sweep_mode(order);

        // Stop as soon as the taker is exhausted: a zero-volume taker must not
        // "match" the next maker and rewrite it.
        while remaining > Fixed::ZERO {
            // `first_entry` walks the tree once and keeps the position, so
            // removing a fully filled maker, shrinking a partially filled one
            // or refilling an iceberg below does not descend a second time.
            let Some(best) = resting.first_entry() else {
                break;
            };

            let maker = *best.get();
            if !Self::sweep_crosses(limit, order.side, maker.price) {
                // The best level is away from the taker's limit: it cannot
                // trade any further.
                break;
            }

            let same_owner = same_owner(order, &maker);
            if same_owner && context.config.stp != StpMode::Off {
                match context.config.stp {
                    StpMode::Off => {}
                    StpMode::CancelResting => {
                        best.remove();
                        Self::record_stp_removal(&mut context, &maker, results.len());
                        continue;
                    }
                    StpMode::CancelAggressor => {
                        taker_prevented = true;
                        break;
                    }
                    StpMode::CancelBoth => {
                        best.remove();
                        Self::record_stp_removal(&mut context, &maker, results.len());
                        taker_prevented = true;
                        break;
                    }
                }
            }

            let match_volume =
                Self::sweep_match_volume(mode, remaining, &maker, context.config.base_lot);
            if match_volume <= Fixed::ZERO {
                break;
            }
            let notional = Fixed::notional(maker.price, match_volume);
            if mode != SweepMode::Base && notional.is_none() {
                // The quote budget cannot be represented; stop rather than
                // spend an amount we cannot track.
                break;
            }
            let notional = notional.unwrap_or(Fixed::ZERO);
            let taker = Order {
                volume: if mode == SweepMode::Base {
                    remaining
                } else {
                    match_volume
                },
                ..*order
            };
            results.push(MatchResult::new_with_policy(
                &taker,
                &maker,
                match_volume,
                context.config.fee_asset_policy,
            ));

            let maker_remaining = maker.volume - match_volume;
            if maker_remaining > Fixed::ZERO {
                // Partially filled: shrink in place so the maker keeps its
                // identity (id, side, live and sequence).
                Self::apply_partial_fill(
                    best,
                    &maker,
                    match_volume,
                    mode,
                    &mut context,
                    notional,
                    &mut remaining,
                );
                break;
            }

            // The maker is fully consumed. Update the taker remainder before
            // the iceberg refill so the loop can continue on the same order.
            Self::apply_full_fill(
                best,
                &maker,
                match_volume,
                mode,
                &mut context,
                notional,
                &mut remaining,
            );
            if remaining <= Fixed::ZERO {
                break;
            }
        }

        (results, remaining, taker_prevented)
    }

    fn record_stp_removal(context: &mut SweepContext<'_>, maker: &Order, after_fills: usize) {
        if context.track_expiry {
            context.expiries.remove(maker);
        }
        context.pegs.remove(maker);
        context.live.remove(&maker.sequence);
        record_depth_change(
            context.journal,
            context.record,
            maker.side,
            maker.price,
            -maker.volume,
            -1,
        );
        context.stp_cancelled.push(StpCancel {
            order: *maker,
            after_fills,
        });
    }

    fn apply_partial_fill<K: Ord>(
        mut best: OccupiedEntry<'_, K, Order>,
        maker: &Order,
        match_volume: Fixed,
        mode: SweepMode,
        context: &mut SweepContext<'_>,
        notional: Fixed,
        remaining: &mut Fixed,
    ) {
        best.get_mut().volume = maker.volume - match_volume;
        record_depth_change(
            context.journal,
            context.record,
            maker.side,
            maker.price,
            -match_volume,
            0,
        );
        if mode == SweepMode::Base {
            *remaining = Fixed::ZERO;
        } else {
            *remaining = remaining.saturating_sub(notional);
        }
    }

    fn apply_full_fill<K: Ord>(
        mut best: OccupiedEntry<'_, K, Order>,
        maker: &Order,
        match_volume: Fixed,
        mode: SweepMode,
        context: &mut SweepContext<'_>,
        notional: Fixed,
        remaining: &mut Fixed,
    ) {
        match mode {
            SweepMode::Base => *remaining -= match_volume,
            SweepMode::BuyQuote | SweepMode::SellQuote => {
                *remaining = remaining.saturating_sub(notional);
            }
        }

        if maker.hidden_volume > Fixed::ZERO {
            // Iceberg: refill one tranche from the hidden reserve and keep
            // matching this same order.
            let draw = if maker.display_volume > Fixed::ZERO {
                maker.display_volume.min(maker.hidden_volume)
            } else {
                maker.hidden_volume
            };
            let maker_slot = best.get_mut();
            maker_slot.volume = draw;
            maker_slot.hidden_volume = maker.hidden_volume - draw;
            record_depth_change(
                context.journal,
                context.record,
                maker.side,
                maker.price,
                draw - match_volume,
                0,
            );
        } else {
            best.remove();
            if context.track_expiry {
                context.expiries.remove(maker);
            }
            context.pegs.remove(maker);
            context.live.remove(&maker.sequence);
            record_depth_change(
                context.journal,
                context.record,
                maker.side,
                maker.price,
                -match_volume,
                -1,
            );
        }
    }

    /// The sweep mode implied by the taker's gross volume unit.
    fn sweep_mode(order: &Order) -> SweepMode {
        if order.volume_unit != VolumeUnit::Quote {
            return SweepMode::Base;
        }
        match order.side {
            OrderSide::Buy => SweepMode::BuyQuote,
            OrderSide::Sell => SweepMode::SellQuote,
        }
    }

    /// Whether the best maker at `price` is inside the taker's limit.
    fn sweep_crosses(limit: Option<Fixed>, side: OrderSide, price: Fixed) -> bool {
        match (limit, side) {
            (Some(limit), OrderSide::Buy) => price <= limit,
            (Some(limit), OrderSide::Sell) => price >= limit,
            (None, _) => true,
        }
    }

    /// Volume to match at this maker, rounded to the base lot for quote orders.
    fn sweep_match_volume(
        mode: SweepMode,
        remaining: Fixed,
        maker: &Order,
        base_lot: Fixed,
    ) -> Fixed {
        match mode {
            SweepMode::Base => remaining.min(maker.volume),
            SweepMode::BuyQuote => (remaining / maker.price)
                .floor_to_multiple(base_lot)
                .min(maker.volume),
            SweepMode::SellQuote => (remaining / maker.price)
                .ceil_to_multiple(base_lot)
                .min(maker.volume),
        }
    }

    /// Volume the opposite side could execute for `order` right now: every
    /// visible tranche plus every iceberg reserve at or inside its limit.
    ///
    /// Read-only. A fill-or-kill preflight compares this with the order's
    /// volume before anything moves; the sweep then allocates greedily per
    /// level, so an accepted FOK executes its whole quantity and rests nothing.
    fn fillable_volume(&self, order: &Order, stp: StpMode) -> Fixed {
        let limit = match order.live {
            OrderType::Market => None,
            OrderType::Limit => Some(order.price),
        };
        match order.side {
            OrderSide::Buy => fillable_side(self.asks.values(), limit, order.side, order, stp),
            OrderSide::Sell => fillable_side(self.bids.values(), limit, order.side, order, stp),
        }
    }

    /// Whether `order` at its own price would trade against the book right now.
    fn would_cross(&self, order: &Order) -> bool {
        match order.side {
            OrderSide::Buy => self.best_ask().is_some_and(|ask| ask.price <= order.price),
            OrderSide::Sell => self.best_bid().is_some_and(|bid| bid.price >= order.price),
        }
    }

    /// Elects and executes parked stops while the last trade price crosses one.
    ///
    /// Stops are considered in admission (sequence) order. An elected stop runs
    /// immediately — a market stop sweeps every level, a limit stop keeps to its
    /// limit price — and whatever its child cannot execute is cancelled, never
    /// rested. Each child's prints move the last trade price again, so one trade
    /// can cascade through several stops; every turn removes a stop, so the
    /// cascade terminates.
    fn run_stops(&mut self, outcome: &mut Outcome, config: &SymbolConfig) {
        loop {
            let Some(last_trade_price) = self.last_trade_price else {
                return;
            };
            // The elected set is ordered by sequence, which is admission order,
            // so the first sequence is the same stop the Vec scan used to find.
            let Some(sequence) = self.stop_index.first_elected() else {
                return;
            };
            let stop = self
                .stops
                .remove(&sequence)
                .expect("elected stop is parked");
            self.stop_index.remove(&stop);
            self.expiries.remove(&stop);
            self.live_sequences.remove(&stop.sequence);
            let trigger_price = last_trade_price;
            let limit = match stop.live {
                OrderType::Market => None,
                OrderType::Limit => Some(stop.price),
            };

            let mut stp_cancelled = Vec::new();
            let (fills, remainder, stp_prevented) =
                self.sweep(&stop, limit, config, &mut stp_cancelled);
            for print in &fills {
                self.observe_trade(print.maker.price);
            }

            outcome.triggers.push(StopExecution {
                stop,
                trigger_price,
                fills,
                cancelled: (remainder > Fixed::ZERO).then_some(remainder),
                cancel_reason: stp_prevented.then_some(RejectReason::SelfTradePrevented),
                stp_cancelled,
            });
        }
    }

    /// Removes every resting and parked order whose time in force has expired,
    /// returning them in a deterministic order: bids by book key, then asks by
    /// book key, then parked stops by admission.
    ///
    /// `now_ms` and `day_close_ms` travel in the request and therefore through
    /// the Raft log, so every replica evicts exactly the same orders while the
    /// state machine itself never reads a clock. A `Day` order only expires when
    /// a close is supplied; `GTD` expires at or after its deadline.
    ///
    /// The deadline index yields only the orders that are actually due, so a
    /// book with far-future deadlines pays two map lookups rather than a full
    /// scan of both sides and the parked stops.
    pub fn purge_expired(&mut self, now_ms: u64, day_close_ms: Option<u64>) -> Vec<Order> {
        let due = self.expiries.take_due(now_ms, day_close_ms);
        if due.is_empty() {
            return Vec::new();
        }
        self.peg_references_stale = true;

        let mut bids = Vec::new();
        let mut asks = Vec::new();
        let mut stops = Vec::new();
        for (sequence, location) in due {
            if location.parked {
                if let Some(stop) = self.stops.remove(&sequence) {
                    self.stop_index.remove(&stop);
                    self.live_sequences.remove(&stop.sequence);
                    stops.push(stop);
                }
            } else {
                let removed = match location.side {
                    OrderSide::Buy => self.bids.remove(&BidKey {
                        price: location.price,
                        sequence,
                    }),
                    OrderSide::Sell => self.asks.remove(&AskKey {
                        price: location.price,
                        sequence,
                    }),
                };
                if let Some(order) = removed {
                    self.note_peg_removed(&order);
                    self.live_sequences.remove(&order.sequence);
                    self.record_depth_change(order.side, order.price, -order.volume, -1);
                    if location.side == OrderSide::Buy {
                        bids.push(order);
                    } else {
                        asks.push(order);
                    }
                }
            }
        }

        bids.sort_by_key(|order| BidKey {
            price: order.price,
            sequence: order.sequence,
        });
        asks.sort_by_key(|order| AskKey {
            price: order.price,
            sequence: order.sequence,
        });
        stops.sort_by_key(|order| order.sequence);
        bids.append(&mut asks);
        bids.append(&mut stops);
        bids
    }
}

/// Sums the volume a taker could execute on one side, with STP screening.
fn fillable_side<'a>(
    makers: impl Iterator<Item = &'a Order>,
    limit: Option<Fixed>,
    side: OrderSide,
    order: &Order,
    stp: StpMode,
) -> Fixed {
    let mut total = Fixed::ZERO;
    for maker in makers {
        let crosses = match (limit, side) {
            (Some(limit), OrderSide::Buy) => maker.price <= limit,
            (Some(limit), OrderSide::Sell) => maker.price >= limit,
            (None, _) => true,
        };
        if !crosses {
            break;
        }
        if same_owner(order, maker) {
            match stp {
                StpMode::Off => {}
                StpMode::CancelResting => continue,
                StpMode::CancelAggressor | StpMode::CancelBoth => break,
            }
        }
        total = total.saturating_add(maker.open_volume());
    }
    total
}

/// Appends a depth change to the sweep journal when recording is enabled.
fn record_depth_change(
    journal: &mut Vec<DepthChange>,
    record: bool,
    side: OrderSide,
    price: Fixed,
    delta_volume: Fixed,
    delta_orders: i32,
) {
    if record {
        journal.push(DepthChange {
            side,
            price,
            delta_volume,
            delta_orders,
        });
    }
}
