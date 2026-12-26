use crate::{candle_stream, candles, core::*};
use axum::{
    Json,
    extract::{
        Query, State, WebSocketUpgrade,
        ws::{Message, Utf8Bytes, WebSocket},
    },
    http::StatusCode,
    response::Response,
};
use moka::{Expiry, future::Cache};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::SqliteConnection;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    sync::{Semaphore, watch},
    time::{MissedTickBehavior, interval},
};
mod grouped;

const LIMIT: usize = 100;
#[derive(Clone, Hash, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Topic {
    source: String,
    symbol: String,
    step: Option<grouped::Step>,
}
impl Topic {
    fn venue(&self) -> Option<&str> {
        self.source.strip_prefix("venue-")
    }
    fn validate(&self) -> Result<()> {
        candles::valid_symbol(&self.symbol)?;
        if let Some(venue) = self.venue() {
            ensure(matches!(venue, "spot" | "perp"), "盘口来源无效")?;
            candles::local_base(&self.source, &self.symbol)?;
        } else {
            ensure(self.step.is_none(), "公开盘口使用行情源原始档位")?;
            ensure(
                matches!(self.source.as_str(), "spot" | "perp"),
                "盘口来源无效",
            )?;
        }
        Ok(())
    }
}

type Level = [String; 2];
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    event: &'static str,
    source: String,
    symbol: String,
    revision: String,
    as_of: Option<i64>,
    checked_at: i64,
    bids: Vec<Level>,
    asks: Vec<Level>,
    bid_limit_reached: bool,
    ask_limit_reached: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    step: Option<grouped::Step>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bands: Option<grouped::Details>,
}
pub async fn levels(
    c: &mut SqliteConnection,
    venue: &str,
    base: &str,
    side: &str,
    limit: i64,
) -> Result<Vec<Level>> {
    let order = if side == "buy" { "DESC" } else { "ASC" };
    let sql = format!(
        "SELECT price,units,atoms FROM depth_levels WHERE venue=? AND symbol=? AND side=? ORDER BY price {order} LIMIT ?"
    );
    let rows: Vec<(i64, i64, i64)> = sqlx::query_as(&sql)
        .bind(venue)
        .bind(base)
        .bind(side)
        .bind(limit)
        .fetch_all(c)
        .await?;
    Ok(rows
        .into_iter()
        .map(|(p, u, a)| {
            [
                fmt(p),
                fmt_wide(i128::from(u) * i128::from(SCALE) + i128::from(a)),
            ]
        })
        .collect())
}
async fn local(app: &App, t: &Topic, previous: Option<&str>) -> Result<Option<Snapshot>> {
    let base = candles::local_base(&t.source, &t.symbol)?;
    let venue = t.venue().ok_or_else(|| bad("盘口来源无效"))?;
    let mut tx = app.db.begin().await?;
    let stamp: Option<(i64, i64)> =
        sqlx::query_as("SELECT revision,changed_ms FROM depth_books WHERE venue=? AND symbol=?")
            .bind(venue)
            .bind(base)
            .fetch_optional(&mut *tx)
            .await?;
    let revision = stamp.map_or(0, |r| r.0).to_string();
    if Some(revision.as_str()) == previous {
        tx.commit().await?;
        return Ok(None);
    }
    let mut bids = levels(&mut tx, venue, base, "buy", LIMIT as i64 + 1).await?;
    let mut asks = levels(&mut tx, venue, base, "sell", LIMIT as i64 + 1).await?;
    tx.commit().await?;
    let bid_limit_reached = bids.len() > LIMIT;
    let ask_limit_reached = asks.len() > LIMIT;
    bids.truncate(LIMIT);
    asks.truncate(LIMIT);
    Ok(Some(Snapshot {
        event: "snapshot",
        source: t.source.clone(),
        symbol: t.symbol.clone(),
        revision,
        as_of: stamp.map(|r| r.1),
        checked_at: now_ms(),
        bids,
        asks,
        bid_limit_reached,
        ask_limit_reached,
        step: None,
        bands: None,
    }))
}

#[derive(Deserialize)]
struct WireBook {
    #[serde(rename = "lastUpdateId")]
    id: u64,
    #[serde(rename = "T")]
    transaction_time: Option<i64>,
    bids: Vec<Level>,
    asks: Vec<Level>,
}
// Compare public exchange prices including sub-satoshi ticks without converting to floating point.
fn decimal(value: &str) -> Option<u128> {
    let (whole, frac) = value.split_once('.').unwrap_or((value, ""));
    if whole.is_empty()
        || value.ends_with('.')
        || whole.len() > 20
        || frac.len() > 16
        || !whole
            .bytes()
            .chain(frac.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let units = whole.parse::<u128>().ok()?;
    let atoms = if frac.is_empty() {
        0
    } else {
        frac.parse::<u128>().ok()? * 10u128.pow(16 - frac.len() as u32)
    };
    let n = units * 10_000_000_000_000_000 + atoms;
    (n > 0).then_some(n)
}
fn valid_levels(levels: &[Level], bids: bool) -> bool {
    let mut last = None;
    levels.len() <= LIMIT
        && levels.iter().all(|[p, q]| {
            let Some(px) = decimal(p) else { return false };
            let ok = decimal(q).is_some()
                && last.is_none_or(|prev| if bids { px < prev } else { px > prev });
            last = Some(px);
            ok
        })
}
async fn public(app: &App, t: &Topic) -> Result<Arc<Snapshot>> {
    let _permit = tokio::time::timeout(Duration::from_secs(2), app.depth.upstream.acquire())
        .await
        .map_err(|_| unavailable("公开盘口繁忙，请稍后重试"))?
        .map_err(|_| unavailable("盘口服务已关闭"))?;
    let (env, default, path) = if t.source == "spot" {
        (
            "INDEX_ORIGIN",
            "https://data-api.binance.vision",
            "api/v3/depth",
        )
    } else {
        (
            "FUTURES_MARKET_ORIGIN",
            "https://fapi.binance.com",
            "fapi/v1/depth",
        )
    };
    let origin = std::env::var(env).unwrap_or_else(|_| default.into());
    let response = app
        .upstream(&origin)
        .get(format!("{}/{path}", origin.trim_end_matches('/')))
        .query(&[("symbol", t.symbol.as_str()), ("limit", "100")])
        .send()
        .await
        .map_err(|_| unavailable("公开盘口连接失败"))?;
    match response.status().as_u16() {
        200 => {}
        451 => {
            return Err(Error(
                StatusCode::UNAVAILABLE_FOR_LEGAL_REASONS,
                "当前地区无法访问该公开盘口".into(),
            ));
        }
        429 | 418 => {
            return Err(Error(
                StatusCode::TOO_MANY_REQUESTS,
                "公开盘口限流，稍后重试".into(),
            ));
        }
        _ => return Err(unavailable("公开盘口暂不可用")),
    }
    let raw: WireBook = serde_json::from_slice(&limited_body(response, 64 * 1024).await?)
        .map_err(|_| unavailable("公开盘口格式错误"))?;
    let checked_at = now_ms();
    if !valid_levels(&raw.bids, true)
        || !valid_levels(&raw.asks, false)
        || raw
            .transaction_time
            .is_some_and(|n| n <= 0 || n > checked_at + 10000)
        || raw
            .bids
            .first()
            .zip(raw.asks.first())
            .is_some_and(|(b, a)| decimal(&b[0]) >= decimal(&a[0]))
    {
        return Err(unavailable("公开盘口档位或时间无效"));
    }
    Ok(Arc::new(Snapshot {
        event: "snapshot",
        source: t.source.clone(),
        symbol: t.symbol.clone(),
        revision: raw.id.to_string(),
        as_of: raw.transaction_time,
        checked_at,
        bid_limit_reached: raw.bids.len() == LIMIT,
        ask_limit_reached: raw.asks.len() == LIMIT,
        step: None,
        bands: None,
        bids: raw.bids,
        asks: raw.asks,
    }))
}
type Cached = Result<Arc<Snapshot>>;
struct PublicExpiry;
impl Expiry<Topic, Cached> for PublicExpiry {
    fn expire_after_create(
        &self,
        _: &Topic,
        v: &Cached,
        _: std::time::Instant,
    ) -> Option<Duration> {
        Some(Duration::from_secs(match v {
            Err(e) if matches!(e.0.as_u16(), 418 | 429 | 451) => 60,
            Err(_) => 3,
            Ok(_) => 5,
        }))
    }
}
#[derive(Clone)]
struct Frame {
    revision: String,
    full: Utf8Bytes,
    heartbeat: Utf8Bytes,
}
impl Frame {
    fn from(snapshot: &Snapshot) -> Self {
        let mut heartbeat = json!({
            "source": snapshot.source, "symbol": snapshot.symbol,
            "event": "heartbeat", "revision": snapshot.revision
        });
        if let Some(step) = snapshot.step {
            heartbeat["step"] = json!(step);
        }
        Self {
            revision: snapshot.revision.clone(),
            full: json!(snapshot).to_string().into(),
            heartbeat: heartbeat.to_string().into(),
        }
    }
}
// A heartbeat confirms a successful book read at an unchanged revision.
type Signal = Option<Result<(Arc<Frame>, Instant)>>;
pub struct Hub {
    topics: Mutex<HashMap<Topic, watch::Sender<Signal>>>,
    cache: Cache<Topic, Cached>,
    upstream: Semaphore,
    grouped: grouped::Markets,
}
impl Default for Hub {
    fn default() -> Self {
        Self {
            topics: Mutex::default(),
            cache: Cache::builder()
                .max_capacity(128)
                .expire_after(PublicExpiry)
                .build(),
            upstream: Semaphore::new(6),
            grouped: grouped::Markets::default(),
        }
    }
}
async fn local_snapshot(
    app: &App,
    t: &Topic,
    previous: Option<&str>,
) -> Result<Option<Arc<Snapshot>>> {
    if let Some(step) = t.step {
        return app.depth.grouped.read(app, t, step, previous).await;
    }
    Ok(local(app, t, previous).await?.map(Arc::new))
}
async fn snapshot_for(app: &App, t: &Topic) -> Result<Arc<Snapshot>> {
    if t.venue().is_some() {
        return local_snapshot(app, t, None)
            .await?
            .ok_or_else(|| unavailable("盘口尚未就绪"));
    }
    app.depth.cache.get_with(t.clone(), public(app, t)).await
}
type TopicQuery = std::result::Result<Query<Topic>, axum::extract::rejection::QueryRejection>;
fn checked_topic(query: TopicQuery) -> Result<Topic> {
    let Query(t) =
        query.map_err(|_| Error(StatusCode::BAD_REQUEST, "盘口查询参数或价格档距无效".into()))?;
    t.validate()?;
    Ok(t)
}
pub async fn snapshot(State(app): State<App>, query: TopicQuery) -> Result<Json<Snapshot>> {
    let t = checked_topic(query)?;
    let mut book = (*snapshot_for(&app, &t).await?).clone();
    if t.step.is_some() {
        book.checked_at = now_ms();
    }
    Ok(Json(book))
}
async fn publish(app: &App, t: &Topic, tx: &watch::Sender<Signal>) -> Result<()> {
    let mut clock = interval(if t.venue().is_some() {
        Duration::from_millis(250)
    } else {
        Duration::from_secs(6)
    });
    clock.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut revision: Option<String> = None;
    let mut last_notice = Instant::now();
    loop {
        clock.tick().await;
        let s = if t.venue().is_some() {
            local_snapshot(app, t, revision.as_deref()).await?
        } else {
            Some(snapshot_for(app, t).await?)
        };
        if let Some(s) = s {
            if t.venue().is_none()
                && revision
                    .as_ref()
                    .is_some_and(|old| old.parse::<u64>().ok() > s.revision.parse::<u64>().ok())
            {
                return Err(unavailable("公开盘口更新序号倒退，正在重新同步"));
            }
            if revision.as_deref() != Some(&s.revision) {
                revision = Some(s.revision.clone());
                last_notice = Instant::now();
                tx.send_replace(Some(Ok((Arc::new(Frame::from(&s)), last_notice))));
                continue;
            }
        }
        if t.venue().is_none() || last_notice.elapsed() >= Duration::from_secs(8) {
            last_notice = Instant::now();
            tx.send_if_modified(|signal| {
                if let Some(Ok((_, confirmed))) = signal {
                    *confirmed = last_notice;
                    true
                } else {
                    false
                }
            });
        }
    }
}
fn subscribe(app: App, t: Topic) -> Result<watch::Receiver<Signal>> {
    let mut topics = app.depth.topics.lock().unwrap();
    topics.retain(|_, s| s.receiver_count() > 0);
    if let Some(tx) = topics.get(&t) {
        return Ok(tx.subscribe());
    }
    // Four pairs, two local venues and nine precision settings can all be live.
    if topics.len() >= 128
        || (t.venue().is_none()
            && topics
                .keys()
                .filter(|market| market.venue().is_none())
                .count()
                >= 56)
    {
        return Err(unavailable("盘口订阅繁忙，请稍后重试"));
    }
    let (tx, rx) = watch::channel(None);
    topics.insert(t.clone(), tx.clone());
    drop(topics);
    tokio::spawn(async move {
        tokio::select! {
            result = publish(&app, &t, &tx) => {
                if let Err(error) = result { tx.send_replace(Some(Err(error))); }
            }
            _ = tx.closed() => {}
        }
        let mut topics = app.depth.topics.lock().unwrap();
        if topics.get(&t).is_some_and(|s| s.same_channel(&tx)) {
            topics.remove(&t);
        }
    });
    Ok(rx)
}
async fn serve(socket: &mut WebSocket, mut rx: watch::Receiver<Signal>) {
    let mut sent = None;
    loop {
        let signal = rx.borrow_and_update().clone();
        match signal {
            Some(Ok((frame, confirmed))) => {
                if confirmed.elapsed() > Duration::from_secs(16) {
                    let error = unavailable("盘口尚待重新核对");
                    candle_stream::send(socket, candle_stream::failure(&error)).await;
                    return;
                }
                let payload = if sent.as_ref() == Some(&frame.revision) {
                    frame.heartbeat.clone()
                } else {
                    sent = Some(frame.revision.clone());
                    frame.full.clone()
                };
                if !candle_stream::send(socket, payload).await {
                    return;
                }
            }
            Some(Err(e)) => {
                candle_stream::send(socket, candle_stream::failure(&e)).await;
                return;
            }
            None => {}
        }
        loop {
            tokio::select! {
                result = rx.changed() => if result.is_ok() { break } else { return },
                message = socket.recv() => match message {
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => {},
                    _ => return,
                }
            }
        }
    }
}
pub async fn connect(
    State(app): State<App>,
    query: TopicQuery,
    ws: WebSocketUpgrade,
) -> Result<Response> {
    let t = checked_topic(query)?;
    let permit = app.streams.client()?;
    let rx = subscribe(app, t)?;
    Ok(ws
        .max_message_size(1024)
        .max_frame_size(1024)
        .on_upgrade(move |mut sock| async move {
            let _permit = permit;
            serve(&mut sock, rx).await
        }))
}
