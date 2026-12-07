//! Durable public mark/index tick history.
//!
//! The mark feed is an off-ledger risk observation, so it is not replicated by
//! the engine. The market-data service records each healthy second of the
//! public mark/index as a raw tick in TDengine; `GET /fapi/v1/indexPriceKlines`
//! and `/fapi/v1/markPriceKlines` aggregate those ticks at read time. This keeps
//! price history independent of the trade-bar writer and its spool/fencing
//! state.
//!
//! Writes are best-effort: a TDengine outage must never stall the mark
//! fan-out, funding worker or liquidation decisions.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;
use tracing::warn;

use matchengine_raft::order_book::Fixed;

use super::MarkObservation;
use super::tdengine::HistoryStore;

/// Bounded queue between the mark source and the history writer. A full queue
/// drops observations; the next tick supersedes them anyway.
const CHANNEL_CAPACITY: usize = 1_024;

/// Starts the mark-history writer and returns its observation sender.
///
/// The task exits when the service stop watch fires or every sender is
/// dropped. It is intentionally absent from `TaskHealth`: losing mark history
/// degrades a read-only API, while losing the mark fan-out would halt risk.
pub fn start(
    store: Arc<HistoryStore>,
    stop: watch::Receiver<bool>,
) -> mpsc::Sender<MarkObservation> {
    let (tx, rx) = mpsc::channel(CHANNEL_CAPACITY);
    tokio::spawn(run(store, rx, stop));
    tx
}

async fn run(
    store: Arc<HistoryStore>,
    mut rx: mpsc::Receiver<MarkObservation>,
    mut stop: watch::Receiver<bool>,
) {
    let mut pending: HashMap<String, MarkObservation> = HashMap::new();
    let mut written: HashMap<String, u64> = HashMap::new();
    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            changed = stop.changed() => {
                if changed.is_err() || *stop.borrow() {
                    break;
                }
            }
            observation = rx.recv() => {
                let Some(observation) = observation else {
                    break;
                };
                if observation.ts_ms == 0
                    || observation.mark <= Fixed::ZERO
                    || observation.index <= Fixed::ZERO
                {
                    continue;
                }
                // Keep at most one write per observed millisecond and never
                // rewrite a second that is already durable.
                if written
                    .get(&observation.symbol)
                    .is_some_and(|ts_ms| *ts_ms >= observation.ts_ms)
                {
                    continue;
                }
                pending.insert(observation.symbol.clone(), observation);
            }
            _ = ticker.tick() => {
                flush(&store, &mut pending, &mut written).await;
            }
        }
    }
    flush(&store, &mut pending, &mut written).await;
}

async fn flush(
    store: &HistoryStore,
    pending: &mut HashMap<String, MarkObservation>,
    written: &mut HashMap<String, u64>,
) {
    for (symbol, observation) in pending.drain() {
        match store
            .upsert_price_tick(
                &symbol,
                observation.ts_ms,
                observation.mark,
                observation.index,
            )
            .await
        {
            Ok(()) => {
                written.insert(symbol, observation.ts_ms);
            }
            Err(error) => {
                // Keep `written` unchanged so the next observation retries.
                warn!(%error, %symbol, "mark history write failed");
            }
        }
    }
}
