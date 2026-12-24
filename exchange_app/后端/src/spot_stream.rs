// Subscribe before seeding from REST. Every update contains the exchange's absolute totals.
use crate::{
    candle_stream::Book,
    candles::{self, History, Page},
    core::*,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::{Instant, sleep, timeout};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        handshake::{client::generate_key, derive_accept_key},
        protocol::{Message, Role, WebSocketConfig},
    },
};

type Feed = WebSocketStream<reqwest::Upgraded>;

fn origin() -> Option<String> {
    // A custom REST data provider must explicitly opt in to a compatible stream.
    std::env::var("SPOT_STREAM_ORIGIN").ok().or_else(|| {
        std::env::var_os("INDEX_ORIGIN")
            .is_none()
            .then(|| "wss://data-stream.binance.vision".to_owned())
    })
}
async fn connect(app: &App, q: &History, origin: &str) -> Result<Feed> {
    let mut url = reqwest::Url::parse(origin).map_err(|_| bad("现货行情推送地址无效"))?;
    let scheme = match url.scheme() {
        "wss" => "https",
        "ws" => "http",
        _ => return Err(bad("现货行情推送地址无效")),
    };
    url.set_scheme(scheme)
        .map_err(|_| bad("现货行情推送地址无效"))?;
    url.set_path(&format!(
        "{}/ws/{}@kline_{}",
        url.path().trim_end_matches('/'),
        q.symbol.to_ascii_lowercase(),
        q.interval
    ));
    let key = generate_key();
    let reply = app
        .upstream(url.as_str())
        .get(url)
        .version(reqwest::Version::HTTP_11)
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", &key)
        .send()
        .await
        .map_err(|_| unavailable("现货行情推送连接失败"))?;
    let status = reply.status();
    if matches!(status.as_u16(), 418 | 429 | 451) {
        return Err(Error(status, "现货行情推送接口暂不可用".into()));
    }
    let header = |name: &str| {
        reply
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
    };
    if status.as_u16() != 101
        || !header("Upgrade").eq_ignore_ascii_case("websocket")
        || !header("Connection")
            .split(',')
            .any(|token| token.trim().eq_ignore_ascii_case("upgrade"))
        || header("Sec-WebSocket-Accept") != derive_accept_key(key.as_bytes())
    {
        return Err(unavailable("现货行情推送握手失败"));
    }
    let io = reply
        .upgrade()
        .await
        .map_err(|_| unavailable("现货行情推送连接中断"))?;
    let cfg = WebSocketConfig::default()
        .max_frame_size(Some(16384))
        .max_message_size(Some(16384));
    Ok(WebSocketStream::from_raw_socket(io, Role::Client, Some(cfg)).await)
}
struct Tick {
    page: Page,
    open: i64,
    close: i64,
    event: i64,
    final_bar: bool,
}
fn tick(q: &History, text: &str) -> Result<Tick> {
    let invalid = || unavailable("现货推送 K 线格式错误");
    let data: Value = serde_json::from_str(text).map_err(|_| invalid())?;
    let k = &data["k"];
    let event = data["E"].as_i64().ok_or_else(invalid)?;
    let open = k["t"].as_i64().ok_or_else(invalid)?;
    let close = k["T"].as_i64().ok_or_else(invalid)?;
    let final_bar = k["x"].as_bool().ok_or_else(invalid)?;
    if data["e"] != "kline"
        || data["s"] != q.symbol
        || k["s"] != q.symbol
        || k["i"] != q.interval
        || event < open
        || event > now_ms() + 5000
        || (final_bar && event < close)
    {
        return Err(invalid());
    }
    let row = vec![
        json!(open),
        k["o"].clone(),
        k["h"].clone(),
        k["l"].clone(),
        k["c"].clone(),
        k["v"].clone(),
        json!(close),
        k["q"].clone(),
        k["n"].clone(),
        k["V"].clone(),
        k["Q"].clone(),
    ];
    let mut page = candles::public_rows(q, vec![row], event)?;
    if !page.activity.contains_key(&open) {
        return Err(invalid());
    }
    page.as_of = Some(event.min(close));
    Ok(Tick {
        page,
        open,
        close,
        event,
        final_bar,
    })
}
async fn refresh(app: &App, book: &mut Book, transport: &'static str, full: bool) -> Result<()> {
    let (q, reset) = if full {
        ((*book.query).clone(), true)
    } else {
        book.tail_query()
    };
    let mut page = candles::public(app, &q).await?;
    let mut replace = reset;
    if !reset && page.rows.len() == q.limit {
        page = candles::public(app, &book.query).await?;
        replace = true;
    }
    // REST may trail a tick during a transport change. Keep the last confirmed totals.
    let latest = page.rows.last().and_then(|r| r[0].as_i64());
    if book.last().is_some_and(|last| {
        latest.is_none_or(|t| t < last || (t == last && !book.accepts_spot_tick(&page)))
    }) {
        book.apply(&Page::default(), false, transport);
    } else {
        book.apply(&page, replace, transport);
    }
    Ok(())
}
async fn consume(app: &App, book: &mut Book, feed: &mut Feed) -> Result<()> {
    refresh(app, book, "exchange-ws", true).await?;
    let mut final_close = None;
    let mut last_event = 0;
    loop {
        let msg = timeout(Duration::from_secs(18), feed.next())
            .await
            .ok()
            .flatten()
            .and_then(|r| r.ok())
            .ok_or_else(|| unavailable("现货行情推送中断"))?;
        let text = match msg {
            Message::Text(text) => text,
            Message::Ping(_) => {
                feed.flush()
                    .await
                    .map_err(|_| unavailable("现货行情推送中断"))?;
                continue;
            }
            Message::Pong(_) => continue,
            _ => return Err(unavailable("现货行情推送中断")),
        };
        let update = tick(&book.query, &text)?;
        if update.event < last_event || book.last().is_some_and(|last| update.open < last) {
            continue;
        }
        if let Some(last) = book.last() {
            if update.open == last && book.as_of().is_some_and(|stamp| update.event < stamp) {
                continue;
            }
            if update.open > last && final_close != Some(update.open - 1) {
                // An unobserved final candle, skipped interval, or interrupted upstream requires reconciliation.
                refresh(app, book, "exchange-ws", false).await?;
                if book.last().is_some_and(|open| open < update.open)
                    && book.as_of() != Some(update.open - 1)
                {
                    return Err(unavailable("现货 K 线正在等待缺失时段"));
                }
                if book.last().is_some_and(|open| open > update.open)
                    || (book.last() == Some(update.open)
                        && book.as_of().is_some_and(|s| update.event < s))
                {
                    continue;
                }
            }
        }
        if !book.accepts_spot_tick(&update.page) {
            continue;
        }
        last_event = update.event;
        final_close = update.final_bar.then_some(update.close);
        book.apply(&update.page, false, "exchange-ws");
    }
}
pub async fn run(app: &App, book: &mut Book) -> Result<()> {
    let stream_origin = origin();
    let mut next_attempt = Instant::now();
    let mut backoff = 30u64;
    let mut full = true;
    loop {
        if let Some(origin) = &stream_origin
            && Instant::now() >= next_attempt
        {
            let result = connect(app, &book.query, origin).await;
            match result {
                Ok(mut feed) => {
                    let since = Instant::now();
                    if let Err(e) = consume(app, book, &mut feed).await
                        && matches!(e.0.as_u16(), 418 | 429 | 451)
                    {
                        return Err(e);
                    }
                    if since.elapsed() >= Duration::from_secs(60) {
                        backoff = 30;
                    }
                    full = true;
                }
                Err(e) if matches!(e.0.as_u16(), 418 | 429 | 451) => return Err(e),
                Err(_) => {}
            }
            next_attempt = Instant::now() + Duration::from_secs(backoff);
            backoff = (backoff * 2).min(300);
        }
        refresh(app, book, "upstream-http", full).await?;
        full = false;
        sleep(Duration::from_secs(if book.query.interval == "1s" {
            1
        } else {
            8
        }))
        .await;
    }
}
