//! Densification and Binance-shaped kline assembly.
//!
//! Storage is sparse: only traded windows exist. The wire stays dense, exactly
//! like the reference: an empty window carries the previous close forward with
//! zero volume. This is the only place that distinction is resolved, so REST,
//! WS replay and export cannot drift apart.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::io;

pub use super::rollup_source_interval;

use matchengine_raft::order_book::Fixed;
use serde_json::Value;
use serde_json::json;

use super::BarRow;
use super::FIVE_MIN_MS;
use super::MIN_MS;
use super::decimal;
use super::tdengine::HistoryStore;

#[derive(Clone, Debug)]
pub struct KlineWindow {
    pub start_ms: u64,
    pub end_ms: u64,
    pub limit: usize,
    /// Event-time watermark minus the seal lag. A window ending after this is
    /// still open (`x=false`).
    pub sealed_through_ms: u64,
    /// Close of the last stored bar before the requested range, used to carry
    /// the correct price into the first synthetic window.
    pub initial_close: Option<Fixed>,
}

/// Selects a rollup source using only rows inside the requested half-open
/// range. Query failures are propagated; they are never interpreted as an
/// empty 5m table.
///
/// A 5m source is used only when it has data in the range and its newest
/// `market_seq` is at least the newest 1m child's sequence. This catches a
/// partially migrated/lagging 5m frontier without relying on table-global data.
/// The result selects an available source; it does not certify gap-free
/// coverage. Callers must separately reject known open gaps and wholly expired
/// ranges before densifying missing windows.
pub async fn rollup_source_for_range(
    slots: &std::sync::Arc<tokio::sync::Semaphore>,
    store: &HistoryStore,
    interval_ms: u64,
    symbol: &str,
    from_us: u64,
    to_us: u64,
) -> io::Result<u64> {
    if super::is_materialized(interval_ms) {
        return Ok(interval_ms);
    }
    if super::tdengine::tdengine_interval(interval_ms).is_none() {
        return Err(io::Error::other(format!(
            "unsupported historical interval {interval_ms}ms"
        )));
    }
    let preferred = rollup_source_interval(interval_ms);
    if preferred != FIVE_MIN_MS {
        return Ok(MIN_MS);
    }
    // One probe per source is enough: an empty 5m range also means "no 5m
    // rows", and the two newest-row reads can run concurrently. This replaces
    // a has_bars_in_range query followed by two serial latest-bar queries.
    let (preferred, fallback) = tokio::join!(
        super::with_query_slot(
            slots,
            store.latest_bar_in_range(FIVE_MIN_MS, symbol, from_us, to_us)
        ),
        super::with_query_slot(
            slots,
            store.latest_bar_in_range(MIN_MS, symbol, from_us, to_us)
        ),
    );
    Ok(choose_range_rollup_source(
        preferred?.as_ref(),
        fallback?.as_ref(),
    ))
}

fn choose_range_rollup_source(preferred: Option<&BarRow>, fallback: Option<&BarRow>) -> u64 {
    match (preferred, fallback) {
        (Some(preferred), Some(fallback)) if fallback.seq > preferred.seq => MIN_MS,
        (None, _) => MIN_MS,
        _ => FIVE_MIN_MS,
    }
}

/// Reference rollup of materialized rows into a coarser interval.
///
/// This is the algorithm TDengine's `INTERVAL` query implements, kept in Rust
/// so the 1m → 5m → 30m chain can be asserted field by field without a DB.
/// Only traded children are folded in: sparse windows never invent a trade.
pub fn rollup_bars(rows: &[BarRow], target_ms: u64) -> Vec<BarRow> {
    let width_us = target_ms.saturating_mul(1_000);
    let mut books: BTreeMap<u64, BarRow> = BTreeMap::new();
    for row in rows {
        if row.trades == 0 {
            continue;
        }
        let window = row.ts_us / width_us * width_us;
        let bar = books.entry(window).or_insert_with(|| {
            let mut bar = BarRow::new(window);
            bar.sealed = true;
            bar
        });
        if bar.trades == 0 {
            bar.open = row.open;
            bar.high = row.high;
            bar.low = row.low;
            bar.close = row.close;
        } else {
            bar.high = bar.high.max(row.high);
            bar.low = bar.low.min(row.low);
            bar.close = row.close;
        }
        // Match the SQL rollup's row coherence but choose the lexicographic
        // extreme pair. A late trade can make the latest child by time carry a
        // lower log position, so time order alone is not provenance.
        if let (Some(log), Some(ord)) = (row.first_log, row.first_ord) {
            let replace =
                bar.first_log.is_none() || (Some(log), Some(ord)) < (bar.first_log, bar.first_ord);
            if replace {
                bar.first_log = Some(log);
                bar.first_ord = Some(ord);
            }
        }
        if let (Some(log), Some(ord)) = (row.last_log, row.last_ord) {
            let replace =
                bar.last_log.is_none() || (Some(log), Some(ord)) > (bar.last_log, bar.last_ord);
            if replace {
                bar.last_log = Some(log);
                bar.last_ord = Some(ord);
            }
        }
        bar.volume = bar.volume.saturating_add(row.volume);
        bar.quote_volume = bar.quote_volume.saturating_add(row.quote_volume);
        bar.taker_base = bar.taker_base.saturating_add(row.taker_base);
        bar.taker_quote = bar.taker_quote.saturating_add(row.taker_quote);
        bar.trades += row.trades;
        bar.last_ts_us = bar.last_ts_us.max(row.last_ts_us);
        bar.seq = bar.seq.max(row.seq);
        bar.sealed &= row.sealed;
    }
    books.into_values().collect()
}

/// Builds dense `[openTime, o, h, l, c, v, closeTime, q, n, ...]` arrays.
pub fn klines(rows: Vec<BarRow>, interval_ms: u64, window: &KlineWindow) -> Vec<Value> {
    let width_ms = interval_ms.max(1);
    let by_open: HashMap<u64, BarRow> = rows
        .into_iter()
        .map(|row| (row.ts_us / 1_000, row))
        .collect();
    let mut previous_close = window.initial_close;
    let mut result = Vec::new();
    let mut open_ms = window.start_ms;
    while open_ms <= window.end_ms && result.len() < window.limit {
        let close_ms = open_ms.saturating_add(width_ms).saturating_sub(1);
        let row = by_open.get(&open_ms);
        let bar = match row {
            Some(row) => {
                previous_close = Some(row.close);
                row.clone()
            }
            None => {
                // Never invent a zero-priced bar before the first known close:
                // pre-listing windows are absent in Binance klines, not flat
                // candles at zero. Quiet windows after the first print carry
                // the previous close forward.
                let Some(close) = previous_close else {
                    open_ms = open_ms.saturating_add(width_ms);
                    continue;
                };
                let mut flat = BarRow::new(open_ms.saturating_mul(1_000));
                flat.open = close;
                flat.high = close;
                flat.low = close;
                flat.close = close;
                flat.sealed = true;
                flat
            }
        };
        // Finality is a property of the *window*, not of its children: a
        // sealed 5m child inside the still-open 30m window must not mark the
        // 30m bar closed. The event-time watermark is the only authority.
        let sealed = close_ms <= window.sealed_through_ms;
        result.push(json!([
            open_ms,
            decimal::to_wire(bar.open),
            decimal::to_wire(bar.high),
            decimal::to_wire(bar.low),
            decimal::to_wire(bar.close),
            decimal::to_wire(bar.volume),
            close_ms,
            decimal::to_wire(bar.quote_volume),
            bar.trades,
            decimal::to_wire(bar.taker_base),
            decimal::to_wire(bar.taker_quote),
            if sealed { "1" } else { "0" },
        ]));
        open_ms = open_ms.saturating_add(width_ms);
    }
    result
}

/// Dense native-shape window used by `GET /bars`.
#[derive(Clone, Debug)]
pub struct BarsWindow {
    pub start_us: u64,
    pub end_us: u64,
    pub limit: usize,
    pub sealed_through_us: u64,
    pub initial_close: Option<Fixed>,
}

fn trade_id(log: Option<u64>, ord: Option<u32>) -> Value {
    match (log, ord) {
        (Some(log), Some(ord)) => json!([log, ord]),
        _ => Value::Null,
    }
}

/// One native-shape object for a stored or synthetic bar.
pub fn native_row(bar: &BarRow, interval_ms: u64, synthetic: bool, sealed: bool) -> Value {
    let width_us = interval_ms.saturating_mul(1_000).max(1);
    let open_us = bar.ts_us;
    let close_us = open_us.saturating_add(width_us).saturating_sub(1);
    let event_us = bar
        .last_ts_us
        .unwrap_or(if sealed { close_us } else { open_us });
    json!({
        "t": open_us / 1_000,
        "T": close_us / 1_000,
        "t_us": open_us,
        "T_us": close_us,
        "o": decimal::to_wire(bar.open),
        "h": decimal::to_wire(bar.high),
        "l": decimal::to_wire(bar.low),
        "c": decimal::to_wire(bar.close),
        "v": decimal::to_wire(bar.volume),
        "q": decimal::to_wire(bar.quote_volume),
        "n": bar.trades,
        "V": decimal::to_wire(bar.taker_base),
        "Q": decimal::to_wire(bar.taker_quote),
        "f": trade_id(bar.first_log, bar.first_ord),
        "L": trade_id(bar.last_log, bar.last_ord),
        "E": event_us / 1_000,
        "last_ts_us": bar.last_ts_us,
        "x": sealed,
        "rev": bar.rev,
        "source": bar.source,
        "synthetic": synthetic,
        "seq": if synthetic { 0 } else { bar.seq },
    })
}

/// Native (non-Binance) bar objects. Unlike `klines`, this shape exposes exact
/// microsecond boundaries, trade ids, revision, source and `seq` so clients can
/// verify provenance and repair missed frames.
pub fn native_bars(rows: Vec<BarRow>, interval_ms: u64, window: &BarsWindow) -> Vec<Value> {
    let width_us = interval_ms.saturating_mul(1_000).max(1);
    let by_open: HashMap<u64, BarRow> = rows.into_iter().map(|row| (row.ts_us, row)).collect();
    let mut previous_close = window.initial_close;
    let mut result = Vec::new();
    let mut open_us = window.start_us;
    while open_us <= window.end_us && result.len() < window.limit {
        let close_us = open_us.saturating_add(width_us).saturating_sub(1);
        let (bar, synthetic) = match by_open.get(&open_us) {
            Some(row) => {
                previous_close = Some(row.close);
                (row.clone(), false)
            }
            None => {
                let Some(close) = previous_close else {
                    open_us = open_us.saturating_add(width_us);
                    continue;
                };
                let mut flat = BarRow::new(open_us);
                flat.open = close;
                flat.high = close;
                flat.low = close;
                flat.close = close;
                (flat, true)
            }
        };
        // Finality follows the event-time watermark, never the child bar's own
        // `sealed` flag (a sealed 5m child inside an open 30m window).
        let sealed = close_us <= window.sealed_through_us;
        result.push(native_row(&bar, interval_ms, synthetic, sealed));
        open_us = open_us.saturating_add(width_us);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::FIVE_MIN_MS;
    use crate::history::MIN_MS;
    use crate::history::MIN_US;
    use crate::history::decimal;
    use matchengine_raft::order_book::Fixed;

    #[test]
    fn range_rollup_source_detects_a_lagging_five_minute_frontier() {
        let mut five = BarRow::new(1_735_689_600_000_000);
        five.seq = 10;
        let mut one = BarRow::new(1_735_689_600_000_000 + MIN_US);
        one.seq = 11;
        assert_eq!(choose_range_rollup_source(Some(&five), Some(&one)), MIN_MS);

        one.seq = 10;
        assert_eq!(
            choose_range_rollup_source(Some(&five), Some(&one)),
            FIVE_MIN_MS
        );
        assert_eq!(choose_range_rollup_source(None, Some(&one)), MIN_MS);
    }

    #[test]
    fn native_bars_keep_microseconds_and_trade_ids() {
        let mut bar = row(1_000, "1.25");
        bar.first_log = Some(7);
        bar.first_ord = Some(2);
        bar.last_log = Some(9);
        bar.last_ord = Some(4);
        bar.rev = 3;
        bar.seq = 884_422;
        bar.last_ts_us = Some(1_500_000);
        let window = BarsWindow {
            start_us: bar.ts_us,
            end_us: bar.ts_us,
            limit: 10,
            sealed_through_us: 1_999_999,
            initial_close: None,
        };
        let values = native_bars(vec![bar], 1_000, &window);
        assert_eq!(values.len(), 1);
        let value = &values[0];
        assert_eq!(value["t_us"], 1_000_000u64);
        assert_eq!(value["T_us"], 1_999_999u64);
        assert_eq!(value["o"], "1.000000000000000000");
        assert_eq!(value["f"], json!([7, 2]));
        assert_eq!(value["L"], json!([9, 4]));
        assert_eq!(value["rev"], 3);
        assert_eq!(value["source"], 0);
        assert_eq!(value["seq"], 884_422u64);
        assert_eq!(value["x"], true);
        assert_eq!(value["synthetic"], false);
    }

    fn row(open_ms: u64, close: &str) -> BarRow {
        let mut bar = BarRow::new(open_ms * 1_000);
        bar.open = decimal::parse("1.0").unwrap();
        bar.high = decimal::parse("1.2").unwrap();
        bar.low = decimal::parse("0.9").unwrap();
        bar.close = decimal::parse(close).unwrap();
        bar.volume = decimal::parse("2").unwrap();
        bar.quote_volume = decimal::parse("2.2").unwrap();
        bar.trades = 3;
        bar.sealed = true;
        bar
    }

    #[test]
    fn fills_empty_windows_with_previous_close() {
        let start = 1_735_689_600_000u64;
        let rows = vec![row(start, "1.1")];
        let window = KlineWindow {
            start_ms: start,
            end_ms: start + 2_000,
            limit: 10,
            sealed_through_ms: start + 10_000,
            initial_close: None,
        };
        let bars = klines(rows, 1_000, &window);
        assert_eq!(bars.len(), 3);
        assert_eq!(bars[1][1], "1.100000000000000000");
        assert_eq!(bars[1][5], decimal::zero_wire());
        assert_eq!(bars[1][8], 0);
        assert_eq!(bars[0][11], "1");
        assert_eq!(bars[2][6], start + 2_999);
    }

    #[test]
    fn open_window_is_not_final() {
        let start = 1_735_689_600_000u64;
        let mut bar = row(start, "1.1");
        bar.sealed = true; // even a sealed child cannot close a future window
        let rows = vec![bar];
        let window = KlineWindow {
            start_ms: start,
            end_ms: start,
            limit: 10,
            sealed_through_ms: start - 1,
            initial_close: None,
        };
        let bars = klines(rows, 1_000, &window);
        assert_eq!(bars[0][11], "0");
    }

    #[test]
    fn limit_bounds_the_grid() {
        let start = 1_735_689_600_000u64;
        let window = KlineWindow {
            start_ms: start,
            end_ms: start + 100_000,
            limit: 3,
            sealed_through_ms: start + 200_000,
            initial_close: Some(decimal::parse("1.0").unwrap()),
        };
        assert_eq!(klines(Vec::new(), 1_000, &window).len(), 3);
        let empty = KlineWindow {
            initial_close: None,
            ..window
        };
        assert!(
            klines(Vec::new(), 1_000, &empty).is_empty(),
            "pre-listing windows must not become zero-priced candles"
        );
    }

    #[test]
    fn skips_windows_before_the_first_known_close() {
        let start = 1_735_689_600_000u64;
        let first = start + 3_000;
        let rows = vec![row(first, "1.1")];
        let window = KlineWindow {
            start_ms: start,
            end_ms: start + 5_000,
            limit: 10,
            sealed_through_ms: start + 10_000,
            initial_close: None,
        };
        let bars = klines(rows, 1_000, &window);
        assert_eq!(bars.len(), 3);
        assert_eq!(bars[0][0], first);
        assert_eq!(bars[0][1], "1.000000000000000000");
        assert_eq!(bars[2][0], first + 2_000);
        assert_eq!(bars[2][1], "1.100000000000000000");
        assert_eq!(bars[2][11], "1");
    }

    #[test]
    fn canonical_strings_carry_all_eighteen_digits() {
        let mut bar = row(1_735_689_600_000, "1.1");
        bar.close = Fixed::from_raw(1_000_000_000_000_000_001);
        let window = KlineWindow {
            start_ms: bar.ts_us / 1_000,
            end_ms: bar.ts_us / 1_000,
            limit: 1,
            sealed_through_ms: u64::MAX,
            initial_close: None,
        };
        let bars = klines(vec![bar], 1_000, &window);
        assert_eq!(bars[0][4], "1.000000000000000001");
    }

    #[test]
    fn thirty_minutes_from_five_matches_direct_rollup() {
        // 2025-01-01T00:00:00Z is aligned to a 30-minute epoch window.
        let base = 1_735_689_600_000u64;
        let minutes: Vec<BarRow> = (0..6)
            .map(|i| {
                let mut bar = row(base + i * MIN_MS, "1");
                let price = Fixed::from_raw(
                    1_000_000_000_000_000_000i128 + i as i128 * 10_000_000_000_000_000,
                );
                bar.open = price;
                bar.high = price.saturating_add(Fixed::from_raw(5_000_000_000_000_000));
                bar.low = price.saturating_sub(Fixed::from_raw(2_000_000_000_000_000));
                bar.close = price.saturating_add(Fixed::from_raw(1_000_000_000_000_000));
                bar.last_ts_us = Some((base + i * MIN_MS) * 1_000 + 900_000);
                bar.first_log = Some(i);
                bar.last_log = Some(i);
                bar.seq = i;
                bar
            })
            .collect();

        let fives = rollup_bars(&minutes, FIVE_MIN_MS);
        assert_eq!(fives.len(), 2, "six traded minutes make two 5m windows");
        assert_eq!(
            fives[0].trades, 15,
            "five minutes land in the first 5m window"
        );

        let direct = rollup_bars(&minutes, 30 * MIN_MS);
        let via_fives = rollup_bars(&fives, 30 * MIN_MS);
        assert_eq!(direct.len(), 1);
        assert_eq!(via_fives, direct, "1m→5m→30m must equal 1m→30m");
        let bar = &via_fives[0];
        assert_eq!(bar.ts_us, base * 1_000);
        assert_eq!(bar.open, minutes[0].open);
        assert_eq!(bar.close, minutes[5].close);
        assert_eq!(bar.high, minutes.iter().map(|m| m.high).max().unwrap());
        assert_eq!(bar.low, minutes.iter().map(|m| m.low).min().unwrap());
        assert_eq!(bar.trades, 18);
        assert_eq!(
            bar.volume,
            minutes
                .iter()
                .fold(Fixed::ZERO, |a, m| a.saturating_add(m.volume))
        );
        assert_eq!(bar.last_ts_us, minutes[5].last_ts_us);
    }

    #[test]
    fn sparse_minutes_do_not_become_flat_children() {
        let base = 1_735_689_600_000u64;
        let one = row(base, "1.1");
        let rolled = rollup_bars(std::slice::from_ref(&one), 30 * MIN_MS);
        assert_eq!(rolled.len(), 1, "only the traded window exists");
        assert_eq!(rolled[0].trades, one.trades);
        assert_eq!(rolled[0].open, one.open);
    }

    #[test]
    fn rollup_keeps_trade_pairs_row_coherent() {
        let base = 1_735_689_600_000u64;
        let mut first = row(base, "1.1");
        first.first_log = Some(8);
        first.first_ord = Some(9);
        first.last_log = Some(9);
        first.last_ord = Some(7);
        let mut second = row(base + MIN_MS, "1.2");
        second.first_log = Some(7);
        second.first_ord = Some(1);
        second.last_log = Some(10);
        second.last_ord = Some(1);

        let rolled = rollup_bars(&[first, second], FIVE_MIN_MS);
        assert_eq!(1, rolled.len());
        assert_eq!(
            (Some(7), Some(1)),
            (rolled[0].first_log, rolled[0].first_ord)
        );
        assert_eq!(
            (Some(10), Some(1)),
            (rolled[0].last_log, rolled[0].last_ord)
        );
    }
}
