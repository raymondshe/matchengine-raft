//! Read-only operator review. The web process cannot select or change a source.
//! Only an explicit first start holding the exclusive writer gate can seal a receipt.
use super::*;
use crate::auth;
use axum::http::HeaderMap;
use futures_util::TryStreamExt;
use sha2::{Digest, Sha256};
use sqlx::{Row, SqliteConnection};

type Reply = Result<Json<Value>>;

async fn legacy(c: &mut SqliteConnection, full: bool) -> Result<Value> {
    let mut items = vec![];
    for s in BASES {
        let (through, cutover): (i64, i64) =
            sqlx::query_as("SELECT legacy_ms,switched_ms FROM reference_cutovers WHERE symbol=?")
                .bind(s)
                .fetch_optional(&mut *c)
                .await?
                .ok_or_else(|| bad("合约报价分界时间缺失"))?;
        ensure(through >= 0 && cutover > 0, "合约报价分界时间无效")?;
        let mut count = 0i64;
        let mut hash = Sha256::new();
        let mut evidence = json!({"symbol":s,"throughMs":through,"cutoverMs":cutover});
        if full {
            hash.update(b"legacy-perp-marks/1");
            hash.update(s.as_bytes());
            hash.update(through.to_be_bytes());
            hash.update(cutover.to_be_bytes());
            let mut rows=sqlx::query("SELECT observed_ms,price FROM mark_samples WHERE symbol=? AND observed_ms<=? ORDER BY observed_ms")
         .bind(s).bind(through).fetch(&mut *c);
            while let Some(r) = rows.try_next().await? {
                hash.update(r.get::<i64, _>(0).to_be_bytes());
                hash.update(r.get::<i64, _>(1).to_be_bytes());
                count += 1;
            }
            evidence["sha256"] = json!(hex::encode(hash.finalize()));
        } else {
            count = sqlx::query_scalar(
                "SELECT COUNT(*) FROM mark_samples WHERE symbol=? AND observed_ms<=?",
            )
            .bind(s)
            .bind(through)
            .fetch_one(&mut *c)
            .await?;
        }
        evidence["rows"] = json!(count);
        items.push(evidence);
    }
    Ok(json!(items))
}
pub(super) async fn archive(c: &mut SqliteConnection) -> Result<Value> {
    legacy(c, true).await
}
async fn policy_tag(c: &mut SqliteConnection, payload: &Value) -> Result<String> {
    let key: Vec<u8> = sqlx::query_scalar("SELECT secret FROM market_cursor_key WHERE singleton=1")
        .fetch_one(c)
        .await?;
    let seal = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &key);
    Ok(hex::encode(
        ring::hmac::sign(
            &seal,
            format!("perp-reference-activation/1/{}", payload).as_bytes(),
        )
        .as_ref(),
    ))
}
fn quotes_at(rows: &[feed::Checked<Quote>; 4], at: i64, archive: &Value) -> Result<Vec<Value>> {
    let mut out = vec![];
    let mut received = None;
    for (i, r) in rows.iter().enumerate() {
        let q = r.as_ref().map_err(|_| bad("合约行情预检有缺项"))?;
        ensure(
            received.is_none_or(|t| q.received == t)
                && q.received <= at
                && q.at() > archive[i]["throughMs"].as_i64().unwrap_or(i64::MAX)
                && Quote::new(q.bitget.clone(), q.mexc.clone(), at).is_ok(),
            "预检报价已过期或早于旧账本分界",
        )?;
        received = Some(q.received);
        out.push(q.view(BASES[i]));
    }
    Ok(out)
}
pub(super) async fn create(
    c: &mut SqliteConnection,
    mode: &str,
    at: i64,
    quotes: &[feed::Checked<Quote>; 4],
    original: &Value,
) -> Result<Value> {
    let inputs = quotes_at(quotes, at, original)?;
    let payload = json!({"version":1,"boundMs":at,"environment":mode,"source":SOURCE,"legacy":original,"rules":rules(),"quotes":inputs});
    let tag = policy_tag(c, &payload).await?;
    Ok(json!({"payload":payload,"tag":tag}))
}
fn reconstruct(v: &Value) -> feed::Checked<Quote> {
    let input = |v: &Value| -> feed::Checked<Input> {
        Ok(Input {
            at: v["atMs"].as_i64().ok_or("invalid")?,
            mark: v["mark"].as_str().ok_or("invalid")?.into(),
            index: v["index"].as_str().ok_or("invalid")?.into(),
        })
    };
    Quote::new(
        input(&v["bitget"])?,
        input(&v["mexc"])?,
        v["receivedMs"].as_i64().ok_or("invalid")?,
    )
}
// A previous release recorded the binding time alone. Do not invent observations
// for those ledgers or treat a later operational sample as the first preflight.
pub(super) async fn validate(
    c: &mut SqliteConnection,
    at: i64,
    full: bool,
) -> Result<Option<Value>> {
    let modern: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('dual_policy') WHERE name='activation')",
    )
    .fetch_one(&mut *c)
    .await?;
    if !modern {
        return Ok(None);
    }
    let (raw, mode): (String, String) =
        sqlx::query_as("SELECT activation,environment FROM dual_policy WHERE id=1")
            .fetch_one(&mut *c)
            .await?;
    let receipt: Value = serde_json::from_str(&raw).map_err(|_| bad("双源行情首次绑定凭证损坏"))?;
    let v = &receipt["payload"];
    ensure(
        receipt["tag"] == policy_tag(c, v).await?,
        "双源行情首次绑定凭证校验失败",
    )?;
    let rows = std::array::from_fn(|i| reconstruct(&v["quotes"][i]));
    let legacy = if full {
        archive(c).await?
    } else {
        v["legacy"].clone()
    };
    let expected = create(c, &mode, at, &rows, &legacy).await?;
    ensure(receipt == expected, "首次绑定凭证、旧标记或原始报价不一致")?;
    Ok(Some(v.clone()))
}
async fn assessment(c: &mut SqliteConnection, a: &App, u: &User) -> Result<Value> {
    let bound = store::bound(&mut *c).await?;
    let source = Feed::perpetual(a).source();
    let mut blockers = vec![];
    if bound.is_none() {
        blockers = store::blockers(c).await?
    }
    if !matches!(a.environment(), "platform" | "c2c-sandbox") {
        blockers.push("environment")
    }
    let activation = match bound {
        Some(at) => validate(&mut *c, at, false).await?,
        None => None,
    };
    let state = if bound.is_some() {
        "bound"
    } else if a.sandbox_bitget {
        "bitget"
    } else if blockers.is_empty() {
        "eligible"
    } else {
        "blocked"
    };
    let legacy = legacy(c, false).await?;
    let current: Vec<_> = BASES
        .into_iter()
        .map(|s| json!({"symbol":s,"feed":a.reference_status.json(Feed::perpetual(a),s)}))
        .collect();
    Ok(
        json!({"owner":u.id,"environment":a.environment(),"source":source,"target":SOURCE,"state":state,
     "blockers":blockers,"legacy":legacy,"boundMs":bound,"activation":activation,"current":current,"rules":rules(),"serverMs":now_ms()}),
    )
}
pub async fn status(State(a): State<App>, h: HeaderMap) -> Reply {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    u.admin()?;
    auth::rate(&a, format!("perp-source-state:{}", u.id), 45)?;
    Ok(Json(assessment(&mut tx, &a, &u).await?))
}
pub async fn check(State(a): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let owner = {
        let mut c = a.db.acquire().await?;
        let u = auth::user(&mut c, &h).await?;
        u.admin()?;
        ensure(
            v == json!({"target":SOURCE}) && matches!(a.environment(), "platform" | "c2c-sandbox"),
            "仅支持固定双源行情预检",
        )?;
        auth::rate(&a, format!("perp-source-preflight:{}", u.id), 10)?;
        u.id
    };
    // The two public requests have fixed destinations. No database lease spans
    // the outgoing requests. Recheck the device and the actual ledger afterwards.
    let batch = feed::read(&feed::client()?).await;
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    u.admin()?;
    ensure(u.id == owner, "请重新登录后预检")?;
    let mut response = assessment(&mut tx, &a, &u).await?;
    let at = now_ms();
    let rows = BASES
        .into_iter()
        .zip(&batch)
        .map(|(s, q)| match q {
            Ok(q) => q.view(s),
            Err(e) => json!({"symbol":s,"status":e}),
        })
        .collect::<Vec<_>>();
    let healthy = quotes_at(&batch, at, &response["legacy"]).is_ok();
    response["preflight"] = json!({"checkedMs":at,"quotes":rows,"healthy":healthy});
    Ok(Json(response))
}
