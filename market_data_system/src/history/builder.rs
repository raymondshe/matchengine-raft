//! Builds the materialized bar series from the trade tape.
//!
//! It reads no clock: a trade's window is derived from the taker's engine
//! intake stamp, so a replay or a restarted writer produces the same rows.
//! Each interval folds the same fills; the `1m` row is therefore identical to
//! a rollup of the traded `1s` children, and `5m` to a rollup of `1m` children.

use std::collections::HashMap;
use std::collections::HashSet;

use super::BarRow;
use super::FIVE_MIN_MS;
use super::HistoryTrade;
use super::MIN_MS;
use super::MIN_US;
use super::SEC_MS;
use super::SEC_US;

const FIVE_MIN_US: u64 = 5 * MIN_US;

pub struct Builder {
    symbol: String,
    #[allow(dead_code)] // retained for the P1 spool/cursor work
    symbol_id: u64,
    seal_lag_us: u64,
    open_1s: BarRow,
    open_1m: BarRow,
    open_5m: BarRow,
    last_ts_us: u64,
    /// Highest replicated event time observed on the deterministic feed path.
    /// This is independent of wall time and idle-heartbeat freshness.
    event_watermark_us: u64,
    /// Closed windows waiting for the configured event-time seal lag.
    unsealed: HashMap<(u64, u64), BarRow>,
    sealed_1s_emitted: bool,
    sealed_1m_emitted: bool,
    sealed_5m_emitted: bool,
    /// Windows touched out of order. Their aggregate cannot be updated by
    /// appending the late fill; the runtime re-derives them from exact inputs.
    dirty: HashSet<(u64, u64)>,
}

impl Builder {
    pub fn new(symbol: String, symbol_id: u64, seal_lag_ms: u64) -> Self {
        Self {
            symbol,
            symbol_id,
            seal_lag_us: seal_lag_ms.saturating_mul(1_000),
            open_1s: BarRow::new(0),
            open_1m: BarRow::new(0),
            open_5m: BarRow::new(0),
            last_ts_us: 0,
            event_watermark_us: 0,
            unsealed: HashMap::new(),
            sealed_1s_emitted: false,
            sealed_1m_emitted: false,
            sealed_5m_emitted: false,
            dirty: HashSet::new(),
        }
    }

    pub fn symbol(&self) -> &str {
        &self.symbol
    }

    pub fn last_ts_us(&self) -> u64 {
        self.last_ts_us
    }

    pub fn event_watermark_us(&self) -> u64 {
        self.event_watermark_us
    }

    /// Restores only the durable boundary known at startup. It never invents a
    /// newer watermark from the wall clock.
    pub fn restore_watermark_us(&mut self, watermark_us: u64) {
        self.event_watermark_us = self.event_watermark_us.max(watermark_us);
    }

    pub fn advance_watermark_ms(&mut self, ts_ms: u64) {
        self.event_watermark_us = self.event_watermark_us.max(ts_ms.saturating_mul(1_000));
    }

    pub fn knows_window(&self, interval_ms: u64, window_us: u64) -> bool {
        let row = match interval_ms {
            SEC_MS => &self.open_1s,
            MIN_MS => &self.open_1m,
            FIVE_MIN_MS => &self.open_5m,
            _ => return false,
        };
        row.trades > 0 && row.ts_us == window_us
    }

    pub fn needs_revision(&self, interval_ms: u64, window_us: u64) -> bool {
        self.dirty.contains(&(interval_ms, window_us))
    }

    /// Whether replicated event time has passed the window plus seal lag.
    /// Heartbeat freshness and wall time are intentionally not consulted.
    pub fn window_closed(&self, interval_ms: u64, window_us: u64) -> bool {
        let width_us = match interval_ms {
            SEC_MS => SEC_US,
            MIN_MS => MIN_US,
            FIVE_MIN_MS => FIVE_MIN_US,
            _ => return false,
        };
        window_us
            .saturating_add(width_us)
            .saturating_add(self.seal_lag_us)
            <= self.event_watermark_us
    }

    pub fn is_late(&self, ts_ms: u64) -> bool {
        let ts_us = ts_ms.saturating_mul(1_000);
        (self.last_ts_us > 0 && ts_us < self.last_ts_us)
            || self.window_closed(SEC_MS, ts_us / SEC_US * SEC_US)
    }

    /// Replaces a current open aggregate after an exact spool-backed revision.
    /// Old windows only need their dirty marker cleared; a later out-of-order
    /// trade will take the revision path again.
    pub fn restore_row(&mut self, interval_ms: u64, row: &BarRow) {
        self.dirty.remove(&(interval_ms, row.ts_us));
        let key = (interval_ms, row.ts_us);
        let open = match interval_ms {
            SEC_MS => &mut self.open_1s,
            MIN_MS => &mut self.open_1m,
            FIVE_MIN_MS => &mut self.open_5m,
            _ => return,
        };
        if open.trades > 0 && open.ts_us == row.ts_us {
            *open = row.clone();
            self.unsealed.remove(&key);
        } else if row.sealed {
            self.unsealed.remove(&key);
        } else {
            self.unsealed.insert(key, row.clone());
        }
    }

    /// Folds an in-order trade and returns the rows to upsert, labelled by
    /// interval ms. An out-of-order trade deliberately returns no rows: doing
    /// so would close the future window and replace it with a partial late
    /// aggregate. The runtime re-derives all affected windows from the spool.
    pub fn on_trade(&mut self, trade: HistoryTrade) -> Vec<(u64, BarRow)> {
        let ts_us = trade.ts_ms.saturating_mul(1_000);
        let window_1s = ts_us / SEC_US * SEC_US;
        let window_1m = ts_us / MIN_US * MIN_US;
        let window_5m = ts_us / FIVE_MIN_US * FIVE_MIN_US;
        let out_of_order = self.is_late(trade.ts_ms);
        self.last_ts_us = self.last_ts_us.max(ts_us);
        self.advance_watermark_ms(trade.ts_ms);

        if out_of_order {
            for (interval_ms, window_us) in [
                (SEC_MS, window_1s),
                (MIN_MS, window_1m),
                (FIVE_MIN_MS, window_5m),
            ] {
                self.dirty.insert((interval_ms, window_us));
            }
            return Vec::new();
        }

        let mut rows = Vec::with_capacity(6);
        if self.open_1s.trades == 0 {
            self.open_1s = BarRow::new(window_1s);
        } else if self.open_1s.ts_us != window_1s {
            let mut previous = self.open_1s.clone();
            previous.sealed = self.window_closed(SEC_MS, previous.ts_us);
            if previous.sealed {
                rows.push((SEC_MS, previous));
            } else if !self.dirty.contains(&(SEC_MS, previous.ts_us)) {
                self.unsealed.insert((SEC_MS, previous.ts_us), previous);
            }
            self.open_1s = BarRow::new(window_1s);
        }
        if self.open_1m.trades == 0 {
            self.open_1m = BarRow::new(window_1m);
        } else if self.open_1m.ts_us != window_1m {
            let mut previous = self.open_1m.clone();
            previous.sealed = self.window_closed(MIN_MS, previous.ts_us);
            if previous.sealed {
                rows.push((MIN_MS, previous));
            } else if !self.dirty.contains(&(MIN_MS, previous.ts_us)) {
                self.unsealed.insert((MIN_MS, previous.ts_us), previous);
            }
            self.open_1m = BarRow::new(window_1m);
        }
        if self.open_5m.trades == 0 {
            self.open_5m = BarRow::new(window_5m);
        } else if self.open_5m.ts_us != window_5m {
            let mut previous = self.open_5m.clone();
            previous.sealed = self.window_closed(FIVE_MIN_MS, previous.ts_us);
            if previous.sealed {
                rows.push((FIVE_MIN_MS, previous));
            } else if !self.dirty.contains(&(FIVE_MIN_MS, previous.ts_us)) {
                self.unsealed
                    .insert((FIVE_MIN_MS, previous.ts_us), previous);
            }
            self.open_5m = BarRow::new(window_5m);
        }

        self.open_1s.apply_trade(&trade);
        self.open_1m.apply_trade(&trade);
        self.open_5m.apply_trade(&trade);
        self.sealed_1s_emitted = false;
        self.sealed_1m_emitted = false;
        self.sealed_5m_emitted = false;
        self.open_1s.sealed = false;
        self.open_1m.sealed = false;
        self.open_5m.sealed = false;
        rows.push((SEC_MS, self.open_1s.clone()));
        rows.push((MIN_MS, self.open_1m.clone()));
        rows.push((FIVE_MIN_MS, self.open_5m.clone()));
        rows
    }

    /// Seals windows only from the replicated event-time watermark. The
    /// writer's cadence decides when to call this, never which windows close.
    pub fn seal_due(&mut self) -> Vec<(u64, BarRow)> {
        let mut due: Vec<(u64, u64)> = self
            .unsealed
            .keys()
            .copied()
            .filter(|(interval_ms, window_us)| self.window_closed(*interval_ms, *window_us))
            .collect();
        due.sort_unstable();
        let mut rows = Vec::with_capacity(due.len() + 3);
        for (interval_ms, window_us) in due {
            if let Some(mut row) = self.unsealed.remove(&(interval_ms, window_us)) {
                row.sealed = true;
                rows.push((interval_ms, row));
            }
        }
        if self.open_1s.trades > 0
            && !self.sealed_1s_emitted
            && self.window_closed(SEC_MS, self.open_1s.ts_us)
        {
            let mut sealed = self.open_1s.clone();
            sealed.sealed = true;
            rows.push((SEC_MS, sealed));
            self.sealed_1s_emitted = true;
        }
        if self.open_1m.trades > 0
            && !self.sealed_1m_emitted
            && self.window_closed(MIN_MS, self.open_1m.ts_us)
        {
            let mut sealed = self.open_1m.clone();
            sealed.sealed = true;
            rows.push((MIN_MS, sealed));
            self.sealed_1m_emitted = true;
        }
        if self.open_5m.trades > 0
            && !self.sealed_5m_emitted
            && self.window_closed(FIVE_MIN_MS, self.open_5m.ts_us)
        {
            let mut sealed = self.open_5m.clone();
            sealed.sealed = true;
            rows.push((FIVE_MIN_MS, sealed));
            self.sealed_5m_emitted = true;
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::decimal;

    fn trade(ts_ms: u64, price: &str, volume: &str, seq: u64) -> HistoryTrade {
        HistoryTrade {
            symbol: "eurusd".to_string(),
            symbol_id: 0,
            ts_ms,
            price: decimal::parse(price).unwrap(),
            volume: decimal::parse(volume).unwrap(),
            quote_volume: decimal::parse(price).unwrap(),
            taker_buy: true,
            log_index: seq,
            ordinal: 1,
            market_seq: seq,
        }
    }

    #[test]
    fn separate_windows_seal_and_roll_up() {
        let mut builder = Builder::new("eurusd".to_string(), 0, 0);
        let t0 = 1_735_689_600_000; // aligned minute
        let mut rows = Vec::new();
        rows.extend(builder.on_trade(trade(t0, "1.1", "2", 1)));
        rows.extend(builder.on_trade(trade(t0 + 500, "1.2", "3", 2)));
        rows.extend(builder.on_trade(trade(t0 + 1_000, "1.3", "4", 3)));

        let sealed_1s: Vec<_> = rows
            .iter()
            .filter(|(interval, row)| *interval == SEC_MS && row.sealed)
            .collect();
        assert_eq!(sealed_1s.len(), 1, "the first one-second window closed");

        let minutes: Vec<_> = rows
            .iter()
            .filter(|(interval, _)| *interval == MIN_MS)
            .collect();
        let last = &minutes.last().expect("minute row").1;
        assert_eq!(last.open, decimal::parse("1.1").unwrap());
        assert_eq!(last.close, decimal::parse("1.3").unwrap());
        assert_eq!(last.high, decimal::parse("1.3").unwrap());
        assert_eq!(last.low, decimal::parse("1.1").unwrap());
        assert_eq!(last.trades, 3);
        assert_eq!(last.seq, 3);
        assert_eq!(last.last_log, Some(3));
    }

    #[test]
    fn seal_due_emits_once() {
        let mut builder = Builder::new("eurusd".to_string(), 0, 2_000);
        let t = 1_735_689_600_000;
        builder.on_trade(trade(t, "1.1", "2", 1));
        assert!(builder.seal_due().is_empty(), "wall time is not an input");
        builder.advance_watermark_ms(t + 3_000);
        let rows = builder.seal_due();
        assert_eq!(rows.len(), 1, "only the one-second window is due");
        assert_eq!(rows[0].0, SEC_MS);
        assert!(builder.seal_due().is_empty());
    }

    #[test]
    fn stopped_feed_does_not_seal_until_a_new_event_watermark_arrives() {
        let mut builder = Builder::new("eurusd".to_string(), 0, 2_000);
        let t = 1_735_689_600_000;
        builder.on_trade(trade(t, "1.1", "2", 1));

        // Simulate any number of wall-clock cadence ticks without advancing the
        // replicated event watermark.
        for _ in 0..100 {
            assert!(builder.seal_due().is_empty());
        }
        assert_eq!(builder.event_watermark_us(), t * 1_000);

        builder.advance_watermark_ms(t + 3_000);
        let rows = builder.seal_due();
        assert_eq!(rows.len(), 1, "only the one-second window is due");
        assert_eq!(rows[0].0, SEC_MS);
        assert!(rows.iter().all(|(_, row)| row.sealed));
    }

    #[test]
    fn taker_side_splits_volumes() {
        let mut trade = trade(1_735_689_600_000, "1.1", "2", 1);
        trade.taker_buy = false;
        let mut builder = Builder::new("eurusd".to_string(), 0, 2_000);
        let rows = builder.on_trade(trade);
        let row = &rows
            .iter()
            .find(|(interval, _)| *interval == SEC_MS)
            .unwrap()
            .1;
        assert_eq!(row.taker_base, matchengine_raft::order_book::Fixed::ZERO);
        assert_eq!(row.volume, decimal::parse("2").unwrap());
    }

    #[test]
    fn late_trade_does_not_close_the_future_window() {
        let mut builder = Builder::new("eurusd".to_string(), 0, 0);
        let base = 1_735_689_600_000;
        builder.on_trade(trade(base + 60_000, "1.1", "2", 1));

        let late = builder.on_trade(trade(base + 1_000, "9.9", "5", 2));
        assert!(late.is_empty(), "late rows require exact re-derivation");
        assert!(builder.needs_revision(SEC_MS, (base + 1_000) * 1_000));
        assert!(builder.knows_window(MIN_MS, (base + 60_000) * 1_000));

        let rows = builder.on_trade(trade(base + 61_000, "1.2", "3", 3));
        let minute = rows
            .iter()
            .find(|(interval, row)| *interval == MIN_MS && row.ts_us == (base + 60_000) * 1_000)
            .expect("future minute remains open");
        assert_eq!(minute.1.trades, 2);
        assert_eq!(minute.1.volume, decimal::parse("5").unwrap());
        assert_eq!(minute.1.open, decimal::parse("1.1").unwrap());
        assert_eq!(minute.1.close, decimal::parse("1.2").unwrap());
    }
}
