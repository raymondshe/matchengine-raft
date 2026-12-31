//! Snapshot rebuild and depth-journal maintenance.

use super::*;

impl OrderBook {
    /// Rebuilds the derived indexes after a snapshot restore.
    pub fn rebuild_derived_indexes(&mut self) {
        self.stop_index.clear();
        self.expiries.clear();
        self.live_sequences.clear();
        let last = self.last_trade_price;
        for stop in self.stops.values() {
            self.stop_index.insert(stop, last);
            self.live_sequences.insert(stop.sequence);
        }
        for order in self.bids.values().chain(self.asks.values()) {
            self.expiries.insert(order, false);
            self.live_sequences.insert(order.sequence);
        }
        for stop in self.stops.values() {
            self.expiries.insert(stop, true);
        }
        self.pegs = PegIndex::default();
        for order in self.bids.values().chain(self.asks.values()) {
            self.pegs.insert(order);
        }
        self.peg_references = None;
        self.peg_references_stale = true;
    }

    /// Whether an order with this sequence is currently resting or parked.
    ///
    /// Backed by an incrementally maintained index, so idempotency cleanup can
    /// test a submission's liveness without scanning the book.
    pub(crate) fn has_live_sequence(&self, sequence: u64) -> bool {
        self.live_sequences.contains(&sequence)
    }

    /// Enables the transient depth journal (a market-data tap was installed).
    ///
    /// Idempotent; the journal keeps whatever it already holds so a caller can
    /// drain it with [`OrderBook::take_depth_journal`].
    pub fn enable_depth_journal(&mut self) {
        self.record_depth = true;
    }

    /// Drains the depth journal, leaving it empty.
    ///
    /// Returns an empty vector when the journal is disabled: the tap is the only
    /// consumer and it is either installed at start-up or not at all.
    pub fn take_depth_journal(&mut self) -> Vec<DepthChange> {
        std::mem::take(&mut self.depth_journal)
    }
    /// Checks the derived indexes against a full recomputation. Test-only.
    #[cfg(test)]
    pub(super) fn assert_indexes_consistent(&self) {
        self.stop_index
            .assert_matches(&self.stops, self.last_trade_price);
        self.expiries.assert_matches(
            self.bids.values().chain(self.asks.values()).copied(),
            &self.stops,
        );
        self.pegs.assert_matches(&self.bids, &self.asks);
        let expected_sequences: HashSet<u64> = self
            .bids
            .values()
            .chain(self.asks.values())
            .chain(self.stops.values())
            .map(|order| order.sequence)
            .collect();
        assert_eq!(
            self.live_sequences, expected_sequences,
            "live sequence index diverged"
        );
    }

    /// Whether any order could be evicted by the automatic GTD purge.
    ///
    /// The hot path checks this before calling [`OrderBook::purge_due_gtd`], so
    /// a book without GTD orders pays one predictable branch per mutation.
    #[inline]
    pub fn has_gtd_deadlines(&self) -> bool {
        self.expiries.has_gtd()
    }

    /// Purges GTD orders due at `now_ms`, doing no book scan when the earliest
    /// deadline is still in the future.
    #[inline]
    pub fn purge_due_gtd(&mut self, now_ms: u64) -> Vec<Order> {
        if self
            .expiries
            .earliest_gtd()
            .is_some_and(|expiry| now_ms >= expiry)
        {
            self.purge_expired(now_ms, None)
        } else {
            Vec::new()
        }
    }

    /// Best ask minus best bid, if both sides of the book are populated.
    ///
    /// A crossed book never exists after a successful submission, so the
    /// spread is non-negative for a live book. Returns `None` if the
    /// subtraction overflows the fixed-point range.
    pub fn spread(&self) -> Option<Fixed> {
        match (self.best_bid(), self.best_ask()) {
            (Some(bid), Some(ask)) => ask.price.checked_sub(bid.price),
            _ => None,
        }
    }

    /// Midpoint between the best bid and the best ask, if both exist.
    ///
    /// Returns `None` if either side is empty or the integer sum overflows.
    pub fn mid_price(&self) -> Option<Fixed> {
        match (self.best_bid(), self.best_ask()) {
            (Some(bid), Some(ask)) => bid.price.midpoint(ask.price),
            _ => None,
        }
    }

    /// Aggregated visible depth for one side, best price first, up to `levels`
    /// distinct prices.
    ///
    /// Volume counts the visible tranche of each order; an iceberg's hidden
    /// reserve is invisible to the book, so it is invisible here too. The
    /// returned levels are a snapshot: later mutations are not reflected.
    pub fn depth(&self, side: OrderSide, levels: usize) -> Vec<DepthLevel> {
        let mut depth: Vec<DepthLevel> = Vec::with_capacity(levels.min(64));
        if levels == 0 {
            return depth;
        }

        match side {
            OrderSide::Buy => depth_side(self.bids.values(), levels, &mut depth),
            OrderSide::Sell => depth_side(self.asks.values(), levels, &mut depth),
        }
        depth
    }
}

/// Accumulates visible depth from one side's orders, best price first.
fn depth_side<'a>(
    orders: impl Iterator<Item = &'a Order>,
    levels: usize,
    depth: &mut Vec<DepthLevel>,
) {
    for order in orders {
        let same_level = depth.last().is_some_and(|level| level.price == order.price);
        if same_level {
            let level = depth.last_mut().expect("checked above");
            level.volume += order.volume;
            level.orders += 1;
        } else if depth.len() < levels {
            depth.push(DepthLevel {
                price: order.price,
                volume: order.volume,
                orders: 1,
            });
        } else {
            // A new price level beyond the requested depth ends the walk.
            break;
        }
    }
}
