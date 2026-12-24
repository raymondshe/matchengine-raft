use super::{LIMIT, Level, Snapshot, Topic};
use crate::{candles, core::*};
use futures_util::TryStreamExt;
use num_bigint::BigUint;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
};
use tokio::sync::Mutex as AsyncMutex;

#[derive(Clone, Copy, Hash, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Step {
    #[serde(rename = "0.05")]
    FiveCents,
    #[serde(rename = "0.1")]
    Dime,
    #[serde(rename = "0.5")]
    Half,
    #[serde(rename = "1")]
    One,
    #[serde(rename = "5")]
    Five,
    #[serde(rename = "10")]
    Ten,
    #[serde(rename = "50")]
    Fifty,
    #[serde(rename = "100")]
    Hundred,
}
impl Step {
    fn atoms(self) -> u64 {
        match self {
            Self::FiveCents => 5_000_000,
            Self::Dime => 10_000_000,
            Self::Half => 50_000_000,
            Self::One => 100_000_000,
            Self::Five => 500_000_000,
            Self::Ten => 1_000_000_000,
            Self::Fifty => 5_000_000_000,
            Self::Hundred => 10_000_000_000,
        }
    }
    fn boundary(self, price: u64, bid: bool) -> u64 {
        let step = self.atoms();
        if bid {
            price / step * step
        } else {
            price.div_ceil(step) * step
        }
    }
}

#[derive(Clone, Serialize)]
struct Band {
    first: String,
    last: String,
    count: usize,
    quote: String,
}
#[derive(Clone, Serialize)]
pub(super) struct Details {
    bids: Vec<Band>,
    asks: Vec<Band>,
}
#[derive(Default)]
struct Total {
    quantity: u128,
    quote: BigUint,
    count: usize,
}
type Bands = BTreeMap<u64, Total>;

fn update_band(bands: &mut Bands, key: u64, price: u64, before: u128, after: u128) {
    let total = bands.entry(key).or_default();
    let value = BigUint::from(after.abs_diff(before)) * price;
    if after > before {
        total.quantity += after - before;
        total.quote += value;
    } else {
        total.quantity -= before - after;
        total.quote -= value;
    }
    if before == 0 {
        total.count += 1;
    }
    if after == 0 {
        total.count -= 1;
        if total.count == 0 {
            bands.remove(&key);
        }
    }
}
fn quote_string(n: &BigUint) -> String {
    let digits = n.to_str_radix(10);
    let padded = format!("{digits:0>17}");
    let (whole, fraction) = padded.split_at(padded.len() - 16);
    let fraction = fraction.trim_end_matches('0');
    if fraction.is_empty() {
        whole.to_owned()
    } else {
        format!("{whole}.{fraction}")
    }
}

#[derive(Default)]
struct Side {
    prices: BTreeMap<u64, u128>,
    groups: HashMap<Step, Bands>,
}
impl Side {
    fn set(&mut self, bid: bool, price: u64, quantity: u128) {
        let before = if quantity == 0 {
            self.prices.remove(&price)
        } else {
            self.prices.insert(price, quantity)
        }
        .unwrap_or(0);
        if before != quantity {
            for (step, bands) in &mut self.groups {
                update_band(bands, step.boundary(price, bid), price, before, quantity);
            }
        }
    }
    fn snapshot(&mut self, step: Step, bid: bool) -> (Vec<Level>, Vec<Band>, bool) {
        let bands = self.groups.entry(step).or_insert_with(|| {
            let mut bands = Bands::new();
            for (&price, &quantity) in &self.prices {
                update_band(&mut bands, step.boundary(price, bid), price, 0, quantity);
            }
            bands
        });
        let limited = bands.len() > LIMIT;
        let mut entries = bands.iter();
        let count = bands.len().min(LIMIT);
        let mut levels = Vec::with_capacity(count);
        let mut details = Vec::with_capacity(count);
        for _ in 0..count {
            let Some((&boundary, total)) = (if bid {
                entries.next_back()
            } else {
                entries.next()
            }) else {
                break;
            };
            let width = step.atoms() - 1;
            let range = if bid {
                boundary..=boundary + width
            } else {
                boundary.saturating_sub(width)..=boundary
            };
            let actual = self.prices.range(range);
            // Each nonempty band is built from the same committed raw price map.
            let low = *actual.clone().next().unwrap().0;
            let high = *actual.clone().next_back().unwrap().0;
            let (first, last) = if bid { (high, low) } else { (low, high) };
            levels.push([
                fmt_wide(i128::from(boundary)),
                fmt_wide(total.quantity as i128),
            ]);
            details.push(Band {
                first: fmt_wide(i128::from(first)),
                last: fmt_wide(i128::from(last)),
                count: total.count,
                quote: quote_string(&total.quote),
            });
        }
        (levels, details, limited)
    }
}

#[derive(Default)]
struct Book {
    bids: Side,
    asks: Side,
    revision: Option<i64>,
    snapshots: HashMap<Step, Arc<Snapshot>>,
}
type Change = (String, i64, i64, i64);
impl Book {
    fn set(&mut self, (side, price, units, atoms): Change) {
        let bid = side == "buy";
        let side = if bid { &mut self.bids } else { &mut self.asks };
        side.set(
            bid,
            price as u64,
            units as u128 * SCALE as u128 + atoms as u128,
        );
    }
}

type MarketBook = Arc<AsyncMutex<Book>>;
#[derive(Default)]
pub(super) struct Markets(Mutex<HashMap<(String, String), MarketBook>>);
impl Markets {
    pub(super) async fn read(
        &self,
        app: &App,
        t: &Topic,
        step: Step,
        previous: Option<&str>,
    ) -> Result<Option<Arc<Snapshot>>> {
        let venue = t.venue().ok_or_else(|| bad("盘口来源无效"))?;
        let base = candles::local_base(&t.source, &t.symbol)?;
        let cache = self
            .0
            .lock()
            .unwrap()
            .entry((venue.into(), base.into()))
            .or_default()
            .clone();
        let mut book = cache.lock().await;
        let mut tx = app.db.begin().await?;
        let stamp: Option<(i64, i64)> = sqlx::query_as(
            "SELECT revision,changed_ms FROM depth_books WHERE venue=? AND symbol=?",
        )
        .bind(venue)
        .bind(base)
        .fetch_optional(&mut *tx)
        .await?;
        let revision = stamp.map_or(0, |s| s.0);
        let version = revision.to_string();
        if previous == Some(&version) {
            tx.commit().await?;
            return Ok(None);
        }
        if book.revision != Some(revision) {
            let mut changes = None;
            if let Some(last) = book
                .revision
                .filter(|&last| (1..=4096).contains(&(revision - last)))
            {
                let rows: Vec<Change> = sqlx::query_as(
                    "SELECT j.side,j.price,COALESCE(d.units,0),COALESCE(d.atoms,0) FROM depth_level_changes j
                     LEFT JOIN depth_levels d USING (venue,symbol,side,price)
                     WHERE j.venue=? AND j.symbol=? AND j.revision>? AND j.revision<=?")
                    .bind(venue).bind(base).bind(last).bind(revision).fetch_all(&mut *tx).await?;
                if rows.len() as i64 == revision - last {
                    changes = Some(rows);
                }
            }
            if let Some(changes) = changes {
                tx.commit().await?;
                for row in changes {
                    book.set(row);
                }
            } else {
                let mut rebuilt = Book::default();
                let mut rows = sqlx::query_as::<_, Change>(
                    "SELECT side,price,units,atoms FROM depth_levels WHERE venue=? AND symbol=?",
                )
                .bind(venue)
                .bind(base)
                .fetch(&mut *tx);
                while let Some(row) = rows.try_next().await? {
                    rebuilt.set(row);
                }
                drop(rows);
                tx.commit().await?;
                *book = rebuilt;
            }
            book.revision = Some(revision);
            book.snapshots.clear();
        } else {
            tx.commit().await?;
        }
        if let Some(snapshot) = book.snapshots.get(&step) {
            return Ok(Some(snapshot.clone()));
        }
        let (bids, bid_details, bid_limit_reached) = book.bids.snapshot(step, true);
        let (asks, ask_details, ask_limit_reached) = book.asks.snapshot(step, false);
        let snapshot = Arc::new(Snapshot {
            event: "snapshot",
            source: t.source.clone(),
            symbol: t.symbol.clone(),
            revision: version,
            as_of: stamp.map(|s| s.1),
            checked_at: now_ms(),
            bids,
            asks,
            bid_limit_reached,
            ask_limit_reached,
            step: Some(step),
            bands: Some(Details {
                bids: bid_details,
                asks: ask_details,
            }),
        });
        book.snapshots.insert(step, snapshot.clone());
        Ok(Some(snapshot))
    }
}
