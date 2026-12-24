// Public chart subscriptions share one producer per source, market and interval.
use crate::{
    candles::{self, History, Page},
    core::*,
};
use axum::{
    extract::{
        Query, State, WebSocketUpgrade,
        ws::{Message, Utf8Bytes, WebSocket},
    },
    response::Response,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::sync::{Semaphore, watch};
use tokio::time::{Instant, MissedTickBehavior, interval, sleep, timeout};

#[derive(Deserialize, Clone, Hash, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Topic {
    source: String,
    symbol: String,
    interval: String,
}
#[derive(Clone, Default)]
enum Signal {
    #[default]
    Starting,
    Ready(Arc<Publication>),
    Unavailable(Error),
}
type Sender = watch::Sender<Signal>;
pub struct Hub {
    topics: Mutex<HashMap<Topic, Sender>>,
    // Only local, validated markets can create entries here.
    markets: Mutex<HashMap<String, watch::Sender<u64>>>,
    clients: Arc<Semaphore>,
}
impl Default for Hub {
    fn default() -> Self {
        Self {
            topics: Mutex::default(),
            markets: Mutex::default(),
            clients: Arc::new(Semaphore::new(2048)),
        }
    }
}
impl Hub {
    pub fn client(&self) -> Result<tokio::sync::OwnedSemaphorePermit> {
        self.clients
            .clone()
            .try_acquire_owned()
            .map_err(|_| unavailable("行情连接已满，请稍后重试"))
    }
    pub fn wake(&self, venue: &str, base: &str) {
        if let Some(tx) = self.markets.lock().unwrap().get(&format!("{venue}/{base}")) {
            tx.send_modify(|revision| *revision = revision.wrapping_add(1));
        }
    }
    pub(crate) fn market(&self, venue: &str, base: &str) -> watch::Receiver<u64> {
        self.markets
            .lock()
            .unwrap()
            .entry(format!("{venue}/{base}"))
            .or_insert_with(|| watch::channel(0).0)
            .subscribe()
    }
    fn subscribe(
        &self,
        app: App,
        topic: Topic,
        query: Arc<History>,
    ) -> Result<watch::Receiver<Signal>> {
        let mut topics = self.topics.lock().unwrap();
        if let Some(sender) = topics.get(&topic)
            && sender.receiver_count() > 0
        {
            return Ok(sender.subscribe());
        }
        topics.retain(|_, sender| sender.receiver_count() > 0);
        if topics.len() >= 192
            || (topic.source == "spot"
                && topics.keys().filter(|t| t.source == "spot").count() >= 96)
        {
            return Err(unavailable("行情订阅繁忙，请稍后重试"));
        }
        let (tx, rx) = watch::channel(Signal::Starting);
        topics.insert(topic.clone(), tx.clone());
        tokio::spawn(async move {
            let mut book = Book::new(query, tx.clone());
            let run = async {
                if topic.source == "spot" {
                    crate::spot_stream::run(&app, &mut book).await
                } else {
                    local_feed(&app, &mut book).await
                }
            };
            tokio::select! {
                result = run => if let Err(error) = result { tx.send_replace(Signal::Unavailable(error)); },
                _ = tx.closed() => {}
            }
            let mut topics = app.streams.topics.lock().unwrap();
            if topics
                .get(&topic)
                .is_some_and(|current| current.same_channel(&tx))
            {
                topics.remove(&topic);
            }
        });
        Ok(rx)
    }
}
#[derive(PartialEq)]
struct Bar {
    time: i64,
    row: Value,
    activity: Option<Value>,
}
struct Publication {
    query: Arc<History>,
    reference: Option<Arc<Value>>,
    revision: u64,
    as_of: Option<i64>,
    as_of_precision: Option<&'static str>,
    transport: &'static str,
    rows: Vec<Arc<Bar>>,
    changes: Option<Vec<Arc<Bar>>>,
    snapshot: OnceLock<Utf8Bytes>,
    update: OnceLock<Utf8Bytes>,
}
impl Publication {
    fn envelope(&self, event: &str) -> Value {
        let mut body = json!({"event":event,"source":self.query.source,"symbol":self.query.symbol,"interval":self.query.interval,
            "revision":self.revision,"asOf":self.as_of,"status":candles::status(&self.query,self.rows.is_empty(),self.as_of),"transport":self.transport});
        if let Some(unit) = self.as_of_precision {
            body["asOfPrecision"] = json!(unit);
        }
        if let Some(reference) = &self.reference {
            body["reference"] = (**reference).clone();
        }
        body
    }
    fn encode(&self, event: &str, bars: &[Arc<Bar>]) -> Utf8Bytes {
        let mut message = self.envelope(event);
        message["rows"] = json!(bars.iter().map(|b| &b.row).collect::<Vec<_>>());
        message["activity"] = json!(
            bars.iter()
                .filter_map(|b| b.activity.as_ref().map(|a| (b.time, a)))
                .collect::<BTreeMap<_, _>>()
        );
        message.to_string().into()
    }
    fn message(&self, previous: u64) -> Utf8Bytes {
        if previous != 0
            && previous + 1 == self.revision
            && let Some(rows) = &self.changes
        {
            return self
                .update
                .get_or_init(|| self.encode("update", rows))
                .clone();
        }
        self.snapshot
            .get_or_init(|| self.encode("snapshot", &self.rows))
            .clone()
    }
}
pub(super) struct Book {
    reference: Option<Arc<Value>>,
    pub query: Arc<History>,
    bars: BTreeMap<i64, Arc<Bar>>,
    as_of: Option<i64>,
    as_of_precision: Option<&'static str>,
    revision: u64,
    transport: &'static str,
    output: Sender,
}
impl Book {
    fn new(query: Arc<History>, output: Sender) -> Self {
        Self {
            query,
            reference: None,
            bars: BTreeMap::new(),
            as_of: None,
            as_of_precision: None,
            revision: 0,
            transport: "",
            output,
        }
    }
    pub fn last(&self) -> Option<i64> {
        self.bars.last_key_value().map(|(t, _)| *t)
    }
    pub fn as_of(&self) -> Option<i64> {
        self.as_of
    }
    pub fn accepts_spot_tick(&self, page: &Page) -> bool {
        let Some((&time, old)) = self.bars.last_key_value() else {
            return true;
        };
        let Some(activity) = page.activity.get(&time) else {
            return true;
        };
        let old_count = old
            .activity
            .as_ref()
            .and_then(|v| v["trades"].as_str())
            .and_then(|v| v.parse::<u64>().ok());
        old_count.is_none_or(|count| activity.trade_count().is_some_and(|n| n >= count))
    }
    pub fn tail_query(&self) -> (History, bool) {
        let mut q = (*self.query).clone();
        let span = candles::period(&q.interval).expect("validated interval") * 1000;
        q.start_time = self
            .last()
            .filter(|last| now_ms().saturating_sub(*last) < (q.limit as i64 - 1) * span);
        let reset = q.start_time.is_none();
        (q, reset)
    }
    pub fn apply(&mut self, page: &Page, reset: bool, transport: &'static str) {
        let mut next = if reset {
            BTreeMap::new()
        } else {
            self.bars.clone()
        };
        let mut changes = Vec::new();
        for row in &page.rows {
            let t = row[0].as_i64().expect("validated candle");
            let bar = Arc::new(Bar {
                time: t,
                row: row.clone(),
                activity: page.activity.get(&t).map(|a| json!(a)),
            });
            if self.bars.get(&t) != Some(&bar) {
                changes.push(bar.clone());
            }
            next.insert(t, bar);
        }
        while next.len() > self.query.limit {
            next.pop_first();
        }
        let stamp = if reset || (transport == "ledger" && page.as_of.is_some()) {
            page.as_of
        } else {
            self.as_of.max(page.as_of)
        };
        let precision = if reset || page.as_of.is_some() {
            page.as_of_precision
        } else {
            self.as_of_precision
        };
        if self.revision > 0
            && changes.is_empty()
            && next.len() == self.bars.len()
            && precision == self.as_of_precision
            && stamp == self.as_of
            && self.transport == transport
        {
            return;
        }
        self.bars = next;
        self.revision += 1;
        self.as_of = stamp;
        self.as_of_precision = precision;
        self.transport = transport;
        let pubn = Publication {
            query: self.query.clone(),
            reference: self.reference.clone(),
            revision: self.revision,
            as_of: stamp,
            as_of_precision: precision,
            transport,
            rows: self.bars.values().cloned().collect(),
            changes: (!reset).then_some(changes),
            snapshot: OnceLock::new(),
            update: OnceLock::new(),
        };
        self.output.send_replace(Signal::Ready(Arc::new(pubn)));
    }
}
async fn local_revision(app: &App, source: &str, base: &str) -> Result<(i64, i64)> {
    if let Some(table) = crate::trade::references::series_table(source) {
        let stamp = sqlx::query_scalar::<_, i64>(&format!(
            "SELECT observed_ms FROM {table} WHERE symbol=? ORDER BY observed_ms DESC LIMIT 1"
        ))
        .bind(base)
        .fetch_optional(&app.db)
        .await?;
        return Ok((stamp.unwrap_or(0), 0));
    }
    let venue = source.trim_start_matches("venue-");
    Ok(sqlx::query_as("SELECT COALESCE((SELECT seq FROM fills WHERE venue=?1 AND symbol=?2 ORDER BY seq DESC LIMIT 1),0),
        COALESCE((SELECT generation FROM candle_corrections WHERE venue=?1 AND symbol=?2),0)")
        .bind(venue).bind(base).fetch_one(&app.db).await?)
}
async fn local_feed(app: &App, book: &mut Book) -> Result<()> {
    let q = book.query.clone();
    book.reference = candles::reference_info(app, &q).await?.map(Arc::new);
    let base = candles::local_base(&q.source, &q.symbol)?;
    let venue = q.source.trim_start_matches("venue-");
    let mut wake = app.streams.market(venue, base);
    let mut revision = local_revision(app, &q.source, base).await?;
    let seconds = candles::period(&q.interval)?;
    book.apply(
        &candles::local(app, &q, seconds, true).await?,
        true,
        "ledger",
    );
    loop {
        // The indexed fallback also observes liquidations and commits from another process.
        tokio::select! { _ = wake.changed() => {}, _ = sleep(Duration::from_secs(2)) => {} }
        let next = local_revision(app, &q.source, base).await?;
        if revision == next {
            continue;
        }
        let mut query = (*q).clone();
        query.start_time = if next.1 == revision.1 {
            book.last()
        } else {
            None
        };
        if crate::trade::references::series_table(&q.source).is_none()
            && let Some(last) = query.start_time
        {
            let oldest: Option<i64> = sqlx::query_scalar(
                "SELECT MIN(created) FROM fills WHERE venue=? AND symbol=? AND seq>? AND seq<=?",
            )
            .bind(venue)
            .bind(base)
            .bind(revision.0)
            .bind(next.0)
            .fetch_one(&app.db)
            .await?;
            if oldest.is_none_or(|at| at * 1000 < last) {
                query.start_time = None;
            }
        }
        if crate::trade::references::series_table(&q.source).is_some()
            && let Some(last) = book.bars.last_key_value().map(|(_, bar)| &bar.row)
            && let Some(stamp) = book.as_of()
            && let Some(page) =
                candles::mark_tail(app, &query, seconds, stamp, next.0, last).await?
        {
            book.apply(&page, false, "ledger");
            revision = next;
            continue;
        }
        let mut page = candles::local(app, &query, seconds, true).await?;
        let mut reset = query.start_time.is_none() && book.last().is_some();
        if !reset && page.rows.len() == q.limit {
            page = candles::local(app, &q, seconds, true).await?;
            reset = true;
        }
        book.apply(&page, reset, "ledger");
        revision = next;
        // Coalesce committed bursts without delaying the first trade after an idle period.
        sleep(Duration::from_millis(100)).await;
    }
}
pub async fn connect(
    State(app): State<App>,
    Query(topic): Query<Topic>,
    ws: WebSocketUpgrade,
) -> Result<Response> {
    let query = Arc::new(History::latest(
        topic.source.clone(),
        topic.symbol.clone(),
        topic.interval.clone(),
    ));
    candles::valid_symbol(&query.symbol)?;
    candles::period(&query.interval)?;
    if query.source != "spot" {
        candles::local_base(&query.source, &query.symbol)?;
    }
    let permit = app.streams.client()?;
    Ok(ws
        .max_message_size(1024)
        .max_frame_size(1024)
        .on_upgrade(move |mut socket| async move {
            let _permit = permit;
            match app.streams.subscribe(app.clone(), topic, query) {
                Ok(receiver) => serve(&mut socket, receiver).await,
                Err(error) => {
                    send(&mut socket, failure(&error)).await;
                }
            }
        }))
}
pub(super) fn failure(e: &Error) -> Utf8Bytes {
    json!({"event":"unavailable","code":e.0.as_u16(),"error":e.1})
        .to_string()
        .into()
}
pub(super) async fn send(socket: &mut WebSocket, text: Utf8Bytes) -> bool {
    matches!(
        timeout(Duration::from_secs(5), socket.send(Message::Text(text))).await,
        Ok(Ok(()))
    )
}
async fn serve(socket: &mut WebSocket, mut rx: watch::Receiver<Signal>) {
    let mut previous = 0;
    let mut heartbeat = interval(Duration::from_secs(10));
    heartbeat.set_missed_tick_behavior(MissedTickBehavior::Skip);
    heartbeat.reset_at(Instant::now() + Duration::from_secs(10));
    loop {
        let signal = rx.borrow_and_update().clone();
        match signal {
            Signal::Ready(p) if p.revision != previous => {
                if !send(socket, p.message(previous)).await {
                    return;
                }
                previous = p.revision;
            }
            Signal::Unavailable(e) => {
                send(socket, failure(&e)).await;
                return;
            }
            _ => {}
        }
        tokio::select! {
            result = rx.changed() => if result.is_err() { return; },
            _ = heartbeat.tick() => {
                let signal = rx.borrow().clone();
                if let Signal::Ready(p) = signal && p.revision == previous
                    && !send(socket,p.envelope("heartbeat").to_string().into()).await { return; }
            },
            msg = socket.recv() => match msg {
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {},
                _ => return,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn skipped_revisions_receive_the_complete_window() {
        let (tx, rx) = watch::channel(Signal::Starting);
        let q = Arc::new(History::latest(
            "venue-spot".into(),
            "ETHUSDT".into(),
            "1s".into(),
        ));
        let mut book = Book::new(q, tx);
        for i in 1..=4 {
            let page = Page {
                rows: vec![json!([i * 1000, "1", "1", "1", "1", "1"])],
                as_of: Some(i * 1000),
                ..Default::default()
            };
            book.apply(&page, i == 1, "ledger");
        }
        let signal = rx.borrow();
        let Signal::Ready(p) = &*signal else {
            panic!("missing window")
        };
        for previous in [0, 1, 2, 3] {
            let body: Value = serde_json::from_str(&p.message(previous)).unwrap();
            assert_eq!(body["revision"], 4);
            if previous == 3 {
                assert_eq!(body["event"], "update");
                assert_eq!(body["rows"].as_array().unwrap().len(), 1);
            } else {
                assert_eq!(body["event"], "snapshot");
                assert_eq!(body["rows"].as_array().unwrap().len(), 4);
            }
        }
    }
}
