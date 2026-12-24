use super::TTL;
use crate::core::*;
use axum::{Json, extract::State};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;

const PUBLIC: &str = "https://api.coingecko.com";
#[derive(Clone)]
pub struct Feed {
    last_attempt: Arc<Mutex<Option<Instant>>>,
    official: reqwest::Client,
}
impl Feed {
    pub fn new() -> Result<Self> {
        // The demo key is an origin-specific header. A redirect must never
        // forward it, including when the upstream changes its own URL.
        let official = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| bad("参考行情 HTTP 初始化失败"))?;
        Ok(Self {
            last_attempt: Default::default(),
            official,
        })
    }
}
#[derive(Deserialize)]
struct Response {
    tether: Ticker,
}
#[derive(Deserialize)]
struct Ticker {
    cny: serde_json::Number,
    last_updated_at: i64,
}
async fn fetch(app: &App) -> Result<(i64, i64, &'static str)> {
    let origin = std::env::var("C2C_REFERENCE_ORIGIN").unwrap_or_else(|_| PUBLIC.into());
    let origin = origin.trim_end_matches('/');
    let source = if origin == PUBLIC {
        "coingecko"
    } else {
        "configured"
    };
    let client = if source == "coingecko" {
        &app.c2c_reference.official
    } else {
        app.upstream(origin)
    };
    let mut req = client
        .get(format!("{origin}/api/v3/simple/price"))
        .header(
            reqwest::header::USER_AGENT,
            concat!(
                "Exchange-Reference/",
                env!("CARGO_PKG_VERSION"),
                " (USDT-CNY)"
            ),
        )
        .query(&[
            ("ids", "tether"),
            ("vs_currencies", "cny"),
            ("include_last_updated_at", "true"),
            ("precision", "8"),
        ]);
    if source == "coingecko"
        && let Ok(key) = std::env::var("C2C_REFERENCE_DEMO_KEY")
    {
        req = req.header("x-cg-demo-api-key", key);
    }
    let failed = || unavailable("暂时无法读取 USDT/CNY 参考行情");
    let mut response = req.send().await.map_err(|_| failed())?;
    if !response.status().is_success() {
        return Err(failed());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| failed())? {
        if body.len() + chunk.len() > 8192 {
            return Err(failed());
        }
        body.extend_from_slice(&chunk)
    }
    let ticker = serde_json::from_slice::<Response>(&body)
        .map_err(|_| failed())?
        .tether;
    let rate = fixed(&ticker.cny.to_string())?;
    let time = now();
    ensure(
        rate <= 10_000_000_000_000
            && ticker.last_updated_at > time - TTL
            && ticker.last_updated_at <= time,
        "参考价超时或数值无效",
    )?;
    Ok((ticker.last_updated_at, rate, source))
}
async fn refresh(app: &App) -> Result<()> {
    let mut attempt = app.c2c_reference.last_attempt.lock().await;
    if attempt.is_some_and(|at| at.elapsed() < Duration::from_secs(10)) {
        return Ok(());
    }
    let recent:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM c2c_latest_reference WHERE asof>unixepoch()-60 AND asof<=unixepoch())").fetch_one(&app.db).await?;
    if recent {
        return Ok(());
    }
    *attempt = Some(Instant::now());
    let (asof, rate, source) = fetch(app).await?;
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    sqlx::query("INSERT INTO c2c_price_samples(asof,rate,source,received) SELECT ?,?,?,unixepoch()
        WHERE NOT EXISTS(SELECT 1 FROM c2c_price_samples WHERE asof>=?/60*60) AND ? BETWEEN unixepoch()-179 AND unixepoch()")
        .bind(asof).bind(rate).bind(source).bind(asof).bind(asof).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}
pub async fn reference(State(app): State<App>) -> Result<Json<Value>> {
    let result = refresh(&app).await;
    let row = sqlx::query("SELECT * FROM c2c_latest_reference")
        .fetch_optional(&app.db)
        .await?;
    let time = now();
    let terms=row.map(|r|json!({"rate":fmt(r.get("rate")),"asOf":r.get::<i64,_>("asof"),"source":r.get::<&str,_>("source")}));
    let live = terms
        .as_ref()
        .and_then(|v| v["asOf"].as_i64())
        .is_some_and(|t| t <= time && t > time - TTL);
    Ok(Json(
        json!({"asset":"USDT","fiat":"CNY","available":live,"reference":terms,"serverTime":time,"validFor":TTL,
        "message":if live{""}else if result.is_err(){"参考行情暂不可用，请稍后刷新"}else{"暂无有效参考价，请稍后刷新"}}),
    ))
}
async fn batch(c: &mut SqliteConnection) -> Result<bool> {
    let job:Option<(i64,i64,i64)>=sqlx::query_as("SELECT j.sample,j.after_seq,s.rate FROM c2c_float_dispatch j JOIN c2c_price_samples s ON s.asof=j.sample WHERE j.singleton=1")
        .fetch_optional(&mut *c).await?;
    let Some((stamp, cursor, rate)) = job else {
        return Ok(false);
    };
    let rows=sqlx::query("SELECT f.seq,f.ad,(?*f.bps+5000000000)/10000000000*1000000 next_price,a.price,a.minimum,a.maximum
        FROM c2c_float_ads f CROSS JOIN ads a ON a.id=f.ad WHERE f.online=1 AND f.seq>? ORDER BY f.seq LIMIT 128")
        .bind(rate).bind(cursor).fetch_all(&mut *c).await?;
    let changed: Vec<i64> = rows
        .iter()
        .filter_map(|r| {
            let price: i64 = r.get("next_price");
            (price != r.get::<i64, _>("price")
                && price > 0
                && i128::from(r.get::<i64, _>("minimum")) * i128::from(price)
                    >= 100_000_000_000_000
                && crate::p2p::fiat_amount(r.get("maximum"), price).is_ok())
            .then(|| r.get("seq"))
        })
        .collect();
    if !changed.is_empty() {
        sqlx::query(
            "UPDATE c2c_float_ads SET applied=? WHERE seq IN (SELECT value FROM json_each(?))",
        )
        .bind(stamp)
        .bind(json!(changed).to_string())
        .execute(&mut *c)
        .await?;
    }
    if rows.len() < 128 {
        sqlx::query("DELETE FROM c2c_float_dispatch WHERE singleton=1")
            .execute(c)
            .await?;
        return Ok(false);
    }
    sqlx::query("UPDATE c2c_float_dispatch SET after_seq=? WHERE singleton=1")
        .bind(rows.last().unwrap().get::<i64, _>("seq"))
        .execute(c)
        .await?;
    Ok(true)
}
async fn service(app: &App) -> Result<Duration> {
    let poll = Duration::from_secs(2);
    let (active,pending):(bool,bool)=sqlx::query_as("SELECT EXISTS(SELECT 1 FROM c2c_float_ads WHERE online=1),EXISTS(SELECT 1 FROM c2c_float_dispatch)").fetch_one(&app.db).await?;
    if active {
        let _ = refresh(app).await;
    }
    if !active && !pending {
        return Ok(poll);
    }
    if !sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM c2c_float_dispatch)")
        .fetch_one(&app.db)
        .await?
    {
        return Ok(poll);
    }
    loop {
        if app.wal.bulk_write_should_wait().await {
            return Ok(Duration::from_millis(80));
        }
        let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
        let more = batch(&mut tx).await?;
        tx.commit().await?;
        if !more {
            break;
        }
        // SQLite contenders in other server processes also need a writer turn.
        tokio::time::sleep(Duration::from_millis(3)).await;
    }
    Ok(poll)
}
pub async fn worker(app: App) {
    loop {
        let delay = service(&app).await.unwrap_or_else(|e| {
            eprintln!("C2C reference: {}", e.1);
            Duration::from_secs(2)
        });
        tokio::time::sleep(delay).await;
    }
}
