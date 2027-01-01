use crate::{core::*, sandbox};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use ring::hmac;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};
use std::collections::HashMap;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Market {
    personal: Option<u8>,
    tradable: Option<u8>,
    beginner: Option<u8>,
    side: Option<String>,
    channel: Option<String>,
    unit: Option<String>,
    amount: Option<String>,
    merchant: Option<String>,
    owner: Option<String>,
    #[serde(rename = "minBond")]
    min_bond: Option<String>,
    #[serde(rename = "minPositive")]
    min_positive: Option<u8>,
    cursor: Option<String>,
    limit: Option<usize>,
}
pub fn legacy_methods(method: &str) -> Vec<&'static str> {
    [("支付宝", "alipay"), ("微信", "wechat"), ("银行", "bank")]
        .into_iter()
        .filter_map(|(name, key)| method.contains(name).then_some(key))
        .collect()
}
pub fn public_methods(stored: Option<&str>) -> (Vec<&str>, String) {
    let codes: Vec<_> = stored
        .unwrap_or("")
        .split(',')
        .filter(|c| sandbox::name(c).is_ok())
        .collect();
    let labels = codes
        .iter()
        .filter_map(|c| sandbox::name(c).ok())
        .collect::<Vec<_>>();
    let label = if labels.is_empty() {
        "转账".into()
    } else {
        labels.join(" / ")
    };
    (codes, label)
}
pub fn order_method(raw: &str) -> String {
    let codes = legacy_methods(raw);
    if codes.is_empty() {
        return "转账".into();
    }
    codes
        .into_iter()
        .filter_map(|code| sandbox::name(code).ok())
        .collect::<Vec<_>>()
        .join(" / ")
}
pub fn redact_order_method(value: &mut Value) {
    if let Some(label) = value["method"].as_str() {
        let channel = crate::c2c_incoming::channel(label);
        value["method"] = json!(order_method(label));
        value["incomingChannel"] = json!(channel);
    }
}
fn seal(key: &hmac::Key, prefix: &str, watermark: i64, price: i64, seq: i64) -> String {
    let value = format!("{watermark}.{price}.{seq}");
    let msg = format!("c2c-market-v1\0{prefix}\0{value}");
    format!(
        "{value}.{}",
        hex::encode(hmac::sign(key, msg.as_bytes()).as_ref())
    )
}
fn open(key: &hmac::Key, prefix: &str, raw: &str) -> Result<(i64, i64, i64)> {
    let invalid = || bad("大厅翻页已失效，请刷新");
    ensure(raw.len() <= 140, "翻页凭据无效")?;
    let (value, mac) = raw.rsplit_once('.').ok_or_else(invalid)?;
    hmac::verify(
        key,
        format!("c2c-market-v1\0{prefix}\0{value}").as_bytes(),
        &hex::decode(mac).map_err(|_| invalid())?,
    )
    .map_err(|_| invalid())?;
    let parts = value
        .split('.')
        .map(|n| n.parse::<i64>())
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|_| invalid())?;
    match parts.as_slice() {
        [w, p, s] if *s > 0 && *s <= *w && *p > 0 => Ok((*w, *p, *s)),
        _ => Err(invalid()),
    }
}
async fn order_counts(
    c: &mut SqliteConnection,
    owner: &str,
    since: i64,
) -> Result<(i64, i64, i64)> {
    // Completed and closed counts remain gross. A cancellation attributed to the counterparty
    // does not lower this merchant's completion rate. Historical orders retain their original treatment.
    Ok(sqlx::query_as("WITH closed AS (
        SELECT p.id,p.state FROM p2p_orders p CROSS JOIN ads a ON a.id=p.ad WHERE p.buyer=?1 AND p.created>=?2
          AND p.state IN ('filled','cancelled','expired','refunded') AND a.owner=?1
        UNION ALL SELECT p.id,p.state FROM p2p_orders p CROSS JOIN ads a ON a.id=p.ad WHERE p.seller=?1 AND p.created>=?2
          AND p.state IN ('filled','cancelled','expired','refunded') AND a.owner=?1)
        SELECT count(*) FILTER(WHERE p.state='filled'),count(*),count(*) FILTER(WHERE r.seq IS NULL OR
           CASE WHEN r.state IN ('direct','expired') THEN r.buyer ELSE r.seller END=?1)
        FROM closed p LEFT JOIN c2c_cancellations r ON r.order_id=p.id AND r.state IN ('direct','accepted','automatic','unanswered','expired')")
        .bind(owner).bind(since).fetch_one(c).await?)
}
pub async fn browse(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<Market>,
) -> Result<Json<Value>> {
    let taker = q.side.as_deref().unwrap_or("buy");
    ensure(matches!(taker, "buy" | "sell"), "请选择买入或卖出")?;
    let ask = taker == "buy";
    let side = if ask { "sell" } else { "buy" };
    let channel = q.channel.as_deref().unwrap_or("");
    if !channel.is_empty() {
        sandbox::name(channel)?;
    }
    let unit = q.unit.as_deref().unwrap_or("CNY");
    ensure(matches!(unit, "CNY" | "USDT"), "请选择 CNY 或 USDT")?;
    let amount = q
        .amount
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|s| crate::c2c_pricing::input(unit, s))
        .transpose()?;
    let keyword = q.merchant.as_deref().unwrap_or("").trim();
    ensure(
        keyword.chars().count() <= 40 && !keyword.chars().any(char::is_control),
        "商家昵称无效",
    )?;
    let limit = q.limit.unwrap_or(20);
    ensure((1..=50).contains(&limit), "大厅每页可读取 1 至 50 条")?;
    let min_bond = match q.min_bond.as_deref() {
        None | Some("") | Some("0") => 0,
        Some(s) => fixed(s)?,
    };
    ensure(min_bond % 100 == 0, "USDT 担保金额最多六位小数")?;
    let owner = q.owner.as_deref();
    if let Some(id) = owner {
        ensure(
            !id.is_empty()
                && id.len() <= 64
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')),
            "商家编号无效",
        )?;
    }
    let mut filters = vec![
        json!(taker),
        json!(channel),
        json!(unit),
        json!(amount),
        json!(keyword),
    ];
    let minimum_rating = q.min_positive.unwrap_or(0);
    ensure(minimum_rating <= 100, "最低好评率须在 0% 至 100% 之间")?;
    if minimum_rating > 0 {
        filters.push(json!({"minPositive":minimum_rating}));
    }
    if min_bond > 0 {
        filters.push(json!(min_bond));
    }
    if let Some(id) = owner {
        filters.push(json!({"owner":id}));
    }
    let mut tx = app.db.begin().await?;
    ensure(
        [q.personal, q.tradable, q.beginner]
            .into_iter()
            .all(|x| x.is_none() || x == Some(1)),
        "个人报价筛选参数无效",
    )?;
    let tradable = q.tradable.is_some();
    let beginner = q.beginner.is_some();
    let mut viewer_completed = None;
    let mut capacity = MAX_FIXED;
    let viewer = if q.personal.is_some() || tradable || beginner {
        let user = crate::auth::user(&mut tx, &h).await?;
        ensure(user.role == "customer", "请使用顾客账户查看个人交易范围")?;
        viewer_completed = Some(crate::c2c_experience::completed(&mut tx, &user.id).await?);
        if tradable {
            filters.push(json!({"tradable":true}));
            if user.frozen
                || user.banned
                || crate::auth::protection::outbound_until(&mut tx, &user.id).await? > 0
                || crate::c2c_cancellations::restricted_for_taking(&mut tx, &user.id).await?
            {
                capacity = 0;
            } else if !ask {
                capacity = balance(&mut tx, &user.id, "funding", "USDT")
                    .await?
                    .0
                    .min(crate::outbound::sale_cap(&mut tx, &user.id).await?)
                    / 100
                    * 100;
            }
        }
        if beginner {
            filters.push(json!({"beginner":true}));
        }
        filters.push(json!({"viewer":user.id}));
        Some(user.id)
    } else {
        None
    };
    let pricing:Option<(i64,i64)>=sqlx::query_as("SELECT coalesce((SELECT asof FROM c2c_latest_reference WHERE unixepoch() BETWEEN asof AND asof+179),0),coalesce((SELECT after_seq FROM c2c_float_dispatch),-1) WHERE EXISTS(SELECT 1 FROM c2c_float_ads WHERE online=1)").fetch_optional(&mut *tx).await?;
    if let Some(stamp) = pricing {
        filters.push(json!({"floating":stamp}));
    }
    let prefix = json!(filters).to_string();
    let (watermark, anchor, seq) = if let Some(raw) = q.cursor {
        open(&app.market_cursor_key, &prefix, &raw)?
    } else {
        let w: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(rowid),0) FROM ads")
            .fetch_one(&mut *tx)
            .await?;
        (w, if ask { 0 } else { i64::MAX }, 0)
    };
    let relation = if ask { ">" } else { "<" };
    let order = if ask { "ASC" } else { "DESC" };
    let owner_pred = if owner.is_some() {
        "a.owner=?9"
    } else {
        "?9 IS NULL"
    };
    // ?11 is the requested amount and ?15 is the seller's executable capacity in this snapshot.
    let cap = "MIN(a.maximum,a.remaining,?15)";
    let amount_pred = if unit == "CNY" {
        crate::c2c_pricing::cash_predicate("?11", cap)
    } else {
        format!("?11 BETWEEN a.minimum AND {cap}")
    };
    let (source, price_column, sequence, rail) = if !channel.is_empty() && owner.is_none() {
        (
            "c2c_quote_book k CROSS JOIN outbound_ads a ON a.id=k.ad AND a.price=k.price AND a.side=k.side",
            "k.price",
            "k.queue_seq",
            "k.channel=?5 AND k.side=?1",
        )
    } else {
        (
            "outbound_ads a",
            "a.price",
            "a.rowid",
            "(?5='' OR EXISTS(SELECT 1 FROM c2c_ad_channels cm WHERE cm.ad=a.id AND cm.channel=?5))",
        )
    };
    let sql=format!("SELECT a.rowid AS seq,a.id,a.owner,u.nick,a.side,a.price,a.remaining,a.minimum,a.maximum,b.posted,e.minutes,NULLIF(n.remarks,'') remarks,l.min_completed,l.max_completed,{cap} AS viewer_cap,coalesce(g.positive,0) feedback_positive,coalesce(g.negative,0) feedback_negative,
      CASE WHEN mine.revision IS NOT NULL THEN 'mine' WHEN theirs.revision IS NOT NULL THEN 'unavailable' END trade_restriction,
      (SELECT group_concat(channel) FROM c2c_ad_channels cm WHERE cm.ad=a.id) AS channels
      FROM {source} JOIN c2c_ad_editions e ON e.ad=a.id AND e.state='online' JOIN users u ON u.id=a.owner JOIN c2c_available_merchants b ON b.id=a.owner
      LEFT JOIN c2c_ad_limits l ON l.ad=a.id LEFT JOIN c2c_ad_notes n ON n.ad=a.id
      LEFT JOIN c2c_feedback_totals g ON g.subject=a.owner
      LEFT JOIN c2c_block_heads mine ON mine.owner=?10 AND mine.peer=a.owner AND mine.blocked=1
      LEFT JOIN c2c_block_heads theirs ON theirs.owner=a.owner AND theirs.peer=?10 AND theirs.blocked=1
      WHERE a.active=1 AND a.side=?1 AND {sequence}<=?2 AND a.remaining>=a.minimum AND u.frozen=0 AND u.banned=0 AND u.merchant='approved'
      AND (?18=0 OR (g.positive+g.negative>0 AND g.positive*100>=?18*(g.positive+g.negative)))
      AND ({price_column}{relation}?3 OR ({price_column}=?3 AND {sequence}>?4))
      AND {rail}
      AND (?6='' OR instr(lower(u.nick),lower(?6))>0) AND b.posted>=?8 AND {owner_pred} AND (?11 IS NULL OR {amount_pred})
      AND (l.max_completed IS NOT 0 OR ?12=0 OR a.owner=?10)
      AND (?13=0 OR (l.max_completed=0 AND ?12=0))
      AND (?14=0 OR (a.owner<>?10 AND mine.revision IS NULL AND theirs.revision IS NULL AND a.minimum<={cap}
        AND a.price>=1000000 AND a.price%1000000=0
        AND COALESCE(l.min_completed,0)<=?12 AND (l.max_completed IS NULL OR l.max_completed>=?12)
        AND (?17=0 OR EXISTS(SELECT 1 FROM c2c_ad_channels rail WHERE rail.ad=a.id))
        AND NOT EXISTS(SELECT 1 FROM account_outbound_changes g WHERE g.uid=a.owner AND g.restored_ms>?16)))
      ORDER BY {price_column} {order},{sequence} ASC LIMIT ?7");
    let query = sqlx::query(&sql)
        .bind(side)
        .bind(watermark)
        .bind(anchor)
        .bind(seq)
        .bind(channel)
        .bind(keyword)
        .bind(limit as i64 + 1)
        .bind(min_bond)
        .bind(owner)
        .bind(viewer.as_deref())
        .bind(amount)
        .bind(viewer_completed)
        .bind(beginner)
        .bind(tradable)
        .bind(capacity)
        .bind(crate::auth::protection::outbound_cutoff_ms())
        .bind(app.sandbox)
        .bind(minimum_rating);
    let rows = query.fetch_all(&mut *tx).await?;
    let mut items = Vec::new();
    let mut stats = HashMap::new();
    let since = now() - 30 * 86400;
    let mut shop = Value::Null;
    if let Some(id) = owner {
        let public = sqlx::query(
            "SELECT u.nick,b.posted,count(*) FILTER(WHERE a.side='sell') asks,count(*) FILTER(WHERE a.side='buy') bids
             FROM c2c_available_merchants b JOIN users u ON u.id=b.id JOIN outbound_ads a ON a.owner=b.id AND a.active=1 AND a.remaining>=a.minimum
             LEFT JOIN c2c_ad_limits l ON l.ad=a.id WHERE b.id=?1 AND (l.max_completed IS NOT 0 OR ?2=0 OR a.owner=?3) GROUP BY b.id",
        )
        .bind(id).bind(viewer_completed).bind(viewer.as_deref())
        .fetch_optional(&mut *tx)
        .await?;
        let public=match public {
            Some(row)=>Some(row),
            None=>sqlx::query("SELECT u.nick,b.posted,0 asks,0 bids FROM c2c_shop_unavailable s JOIN bonded_merchants b ON b.id=s.owner JOIN users u ON u.id=s.owner
                WHERE s.owner=?1 AND u.frozen=0 AND u.banned=0 AND NOT EXISTS(SELECT 1 FROM c2c_ad_cleanup j WHERE j.owner=s.owner)
                AND EXISTS(SELECT 1 FROM c2c_ad_editions e LEFT JOIN c2c_ad_limits l ON l.ad=e.ad WHERE e.owner=s.owner AND e.state IN ('online','paused') AND (l.max_completed IS NOT 0 OR ?2=0 OR e.owner=?3))")
                .bind(id).bind(viewer_completed).bind(viewer.as_deref()).fetch_optional(&mut *tx).await?,
        };
        if let Some(r) = public {
            let counts = order_counts(&mut tx, id, since).await?;
            stats.insert(id.to_owned(), counts);
            shop = json!({"id":id,"nick":r.get::<&str,_>("nick"),"bondAsset":"USDT","bondPosted":fmt(r.get("posted")),
                "completed30d":counts.0,"closed30d":counts.1,"sellAds":r.get::<i64,_>("asks"),"buyAds":r.get::<i64,_>("bids")});
            if let Some(viewer) = viewer.as_deref() {
                let restriction = crate::c2c_blocks::market_status(&mut tx, viewer, id).await?;
                if let Some(status) = restriction {
                    shop["tradeRestriction"] = json!(status);
                }
            }
            if let Some(hours) = crate::c2c_business::public(&mut tx, id, now_ms()).await? {
                shop["business"] = hours;
            }
            shop["feedbackScore"] = crate::c2c_feedback::score(&mut tx, id).await?;
            if let Some(timings) = crate::c2c_release_wait::timings(&mut tx, id, now_ms()).await? {
                shop["timings30d"] = timings;
            }
            if counts.2 != counts.1 {
                shop["assessed30d"] = json!(counts.2);
            }
        }
    }
    for r in rows.iter().take(limit) {
        let owner = r.get::<&str, _>("owner");
        let (completed, closed, assessed) = if let Some(&numbers) = stats.get(owner) {
            numbers
        } else {
            let pair = order_counts(&mut tx, owner, since).await?;
            stats.insert(owner.to_owned(), pair);
            pair
        };
        let (methods, label) = public_methods(r.get("channels"));
        let mut item = json!({"id":r.get::<&str,_>("id"),"owner":owner,"nick":r.get::<&str,_>("nick"),"side":side,"method":label,"methods":methods,
        "price":fmt(r.get("price")),"remaining":fmt(r.get("remaining")),"minimum":fmt(r.get("minimum")),"maximum":fmt(r.get("maximum")),
        "paymentMinutes":r.get::<i64,_>("minutes"),"bond_posted":fmt(r.get("posted")),"bondAsset":"USDT","completed30d":completed,"closed30d":closed});
        if pricing.is_some()
            && let Some(p) =
                crate::c2c_floating::issue(&mut tx, r.get("id"), r.get("price")).await?
        {
            p.attach(&mut item);
        }
        item["feedbackScore"] = json!({"positive":r.get::<i64,_>("feedback_positive"),"negative":r.get::<i64,_>("feedback_negative")});
        if let Some(remarks) = r.get::<Option<&str>, _>("remarks") {
            item["remarks"] = json!(remarks);
        }
        let limits = crate::c2c_experience::Limits::from_row(r);
        limits.attach(&mut item);
        if let Some(n) = viewer_completed
            && limits.restricted().is_some()
        {
            item["experienceEligible"] = json!(limits.accepts(n));
        }
        if tradable {
            item["tradableQuantity"] = json!(fmt(r.get("viewer_cap")));
        }
        if assessed != closed {
            item["assessed30d"] = json!(assessed);
        }
        if let Some(status) = r.get::<Option<&str>, _>("trade_restriction") {
            item["tradeRestriction"] = json!(status);
        }
        items.push(item);
    }
    let next = (rows.len() > limit).then(|| {
        let r = &rows[limit - 1];
        seal(
            &app.market_cursor_key,
            &prefix,
            watermark,
            r.get("price"),
            r.get("seq"),
        )
    });
    tx.commit().await?;
    let mut result =
        json!({"side":taker,"asset":"USDT","fiat":"CNY","items":items,"next":next,"shop":shop});
    if minimum_rating > 0 {
        result["minPositive"] = json!(minimum_rating);
    }
    if let Some(viewer) = viewer {
        result["viewer"] = json!(viewer);
        result["completedOrders"] = json!(viewer_completed.unwrap_or_default().to_string());
        result["tradableOnly"] = json!(tradable);
        result["beginnerOnly"] = json!(beginner);
    }
    Ok(Json(result))
}
