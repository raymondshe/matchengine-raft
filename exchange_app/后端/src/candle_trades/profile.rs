use super::*;
use std::{collections::BTreeMap, time::Duration};

const PAGE: usize = 2048;
const TICK: i64 = SCALE / 100;
static READS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(3);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Range {
    source: String,
    symbol: String,
    from: i64,
    to: i64,
    rows: usize,
    cursor: Option<String>,
}

#[derive(Default)]
struct Band {
    quantity: [i128; 3],
    turnover: [i128; 3],
    count: usize,
    low: i64,
    high: i64,
    latest: Option<Print>,
}
struct Print {
    seq: i64,
    price: i64,
    time: i64,
    milliseconds: bool,
}

pub async fn profile(State(app): State<App>, Query(range): Query<Range>) -> Result<Json<Value>> {
    let venue = match range.source.as_str() {
        "venue-spot" => "spot",
        "venue-perp" => "perp",
        _ => return Err(bad("成交量分布只适用于本站现货或合约的实际成交")),
    };
    let symbol = range
        .symbol
        .strip_suffix("USDT")
        .filter(|s| BASES.contains(s))
        .ok_or_else(|| bad("请选择有效的本站交易对"))?;
    ensure(
        (0..=4_102_444_800_000).contains(&range.from)
            && (range.from..=4_102_444_800_000).contains(&range.to),
        "成交分布起止时间无效",
    )?;
    ensure(
        [12, 24, 48, 96].contains(&range.rows),
        "不支持的成交价档数量",
    )?;
    let start = range.from / 1000;
    let end = range.to / 1000;
    let prefix = format!(
        "profile1/{venue}/{symbol}/{}/{}/{}/",
        range.from, range.to, range.rows
    );
    let key = &app.market_cursor_key;
    let requested = range
        .cursor
        .as_deref()
        .map(|v| Cursor::parse(v, &prefix, start, end + 1, key))
        .transpose()?;
    let _permit = tokio::time::timeout(Duration::from_secs(2), READS.acquire())
        .await
        .map_err(|_| unavailable("成交分布查询较多，请稍后重试"))?
        .map_err(|_| unavailable("成交分布查询暂停"))?;
    let mut tx = app.db.begin().await?;
    let watermark: i64 = sqlx::query_scalar("SELECT coalesce(max(seq),0) FROM fills")
        .fetch_one(&mut *tx)
        .await?;
    let current = requested.unwrap_or(Cursor {
        watermark,
        time: end,
        seq: watermark,
    });
    ensure(current.watermark <= watermark, "成交快照已变化，请重新读取")?;
    // Keep the market/time index seekable. Only the two boundary seconds need subsecond filtering.
    let data=sqlx::query("SELECT t.seq,t.created,t.price,t.quantity,t.aggressor,f.subsecond_ms
        FROM fill_bar_ticks t JOIN fills f ON f.seq=t.seq
        WHERE t.venue=?1 AND t.symbol=?2 AND t.created>=?3 AND (t.created,t.seq)<=(?4,?5) AND t.seq<=?6
        AND (t.created>?3 OR coalesce(f.subsecond_ms,0)>=?7)
        AND (t.created<?8 OR coalesce(f.subsecond_ms,0)<=?9)
        ORDER BY t.created DESC,t.seq DESC LIMIT ?10")
        .bind(venue).bind(symbol).bind(start).bind(current.time).bind(current.seq).bind(current.watermark)
        .bind(range.from%1000).bind(end).bind(range.to%1000).bind((PAGE+1) as i64)
        .fetch_all(&mut *tx).await?;
    tx.commit().await?;
    let next = data.get(PAGE).map(|r| {
        Cursor {
            watermark: current.watermark,
            time: r.get("created"),
            seq: r.get("seq"),
        }
        .encode(&prefix, key)
    });
    let rows = &data[..data.len().min(PAGE)];
    let (min, max) = rows.iter().fold((i64::MAX, 0_i64), |(low, high), r| {
        let price: i64 = r.get("price");
        (low.min(price), high.max(price))
    });
    // Power-of-two multiples of the quote tick let clients merge pages exactly, independent of page boundaries.
    let mut width = TICK;
    while !rows.is_empty() && max / width - min / width + 1 > range.rows as i64 {
        width *= 2;
    }
    let mut bands = BTreeMap::<i64, Band>::new();
    for row in rows {
        let seq: i64 = row.get("seq");
        let price: i64 = row.get("price");
        let amount = i128::from(row.get::<i64, _>("quantity"));
        let millis: Option<i64> = row.get("subsecond_ms");
        let time = row.get::<i64, _>("created") * 1000 + millis.unwrap_or(0);
        let side = match row.get::<i64, _>("aggressor") {
            1 => 0,
            -1 => 1,
            _ => 2,
        };
        let band = bands.entry(price / width * width).or_default();
        band.low = if band.count == 0 {
            price
        } else {
            band.low.min(price)
        };
        band.high = band.high.max(price);
        band.count += 1;
        band.quantity[side] += amount;
        band.turnover[side] += amount * i128::from(price) / i128::from(SCALE);
        if band
            .latest
            .as_ref()
            .is_none_or(|p| (time, seq) > (p.time, p.seq))
        {
            band.latest = Some(Print {
                seq,
                price,
                time,
                milliseconds: millis.is_some(),
            });
        }
    }
    let items:Vec<_>=bands.into_iter().map(|(floor,b)|{
        let last=b.latest.expect("nonempty price band");
        json!({"floor":fmt(floor),"low":fmt(b.low),"high":fmt(b.high),"trades":b.count,
            "base":b.quantity.map(fmt_wide),"quote":b.turnover.map(fmt_wide),
            "last":{"seq":last.seq.to_string(),"atMs":last.time,"precision":if last.milliseconds{"ms"}else{"s"},"price":fmt(last.price)}})
    }).collect();
    Ok(Json(
        json!({"source":range.source,"symbol":range.symbol,"from":range.from,"to":range.to,
        "rows":range.rows,"width":fmt(width),"watermark":current.watermark.to_string(),"trades":rows.len(),
        "bands":items,"cursor":range.cursor,"next":next}),
    ))
}
