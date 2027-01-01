use super::*;
use axum::extract::Query;
use futures_util::TryStreamExt;
use serde::Deserialize;
const READ:&str="SELECT h.*, json_array(h.order_id,h.review,h.merchant,h.party,h.action,h.quantity,h.fiat,h.channel,h.posted,h.prior_held,h.other_claims,h.bond_entry,h.evidence,h.proof_digest,h.nonce,h.grant_id,h.generation,h.reply_due,h.started_ms,h.due_ms,h.event) approval,
 EXISTS(SELECT 1 FROM c2c_fast_cases x JOIN c2c_reviews s ON s.seq=x.review WHERE x.hold=h.seq AND s.state='open') case_open,
 EXISTS(SELECT 1 FROM users u WHERE u.id IN(h.merchant,h.party) AND (u.frozen OR u.banned)) restricted
 FROM c2c_fast_holds h";
fn describe(r: &SqliteRow) -> Value {
    let qty = r.get::<i64, _>("quantity");
    let paid = r.get::<i64, _>("paid");
    let end = r.get::<Option<i64>, _>("ended_ms");
    let status = if end.is_some() {
        if paid == qty {
            "compensated"
        } else {
            "released"
        }
    } else if r.get::<bool, _>("case_open") {
        "review"
    } else if r.get::<bool, _>("restricted") {
        "restricted"
    } else {
        "held"
    };
    json!({"order":r.get::<&str,_>("order_id"),"review":r.get::<i64,_>("review").to_string(),"merchant":r.get::<&str,_>("merchant"),"party":r.get::<&str,_>("party"),"action":r.get::<&str,_>("action"),"quantity":fmt(qty),"fiat":fmt(r.get("fiat")),"channel":r.get::<&str,_>("channel"),
 "proof":r.get::<Option<i64>,_>("evidence").map(|p|p.to_string()),"proofDigest":r.get::<Option<&str>,_>("proof_digest"),"startedMs":r.get::<i64,_>("started_ms"),"dueMs":r.get::<i64,_>("due_ms"),"endedMs":end,"state":status,
 "held":fmt(if end.is_none(){qty-paid}else{0}),"paid":fmt(paid),"claim":r.get::<Option<&str>,_>("payout_claim"),"event":r.get::<i64,_>("event").to_string(),"termsDigest":digest(r.get::<&str,_>("approval").as_bytes())})
}
pub async fn by_order(c: &mut SqliteConnection, order: &str) -> Result<Option<Value>> {
    Ok(sqlx::query(&format!("{READ} WHERE h.order_id=?"))
        .bind(order)
        .fetch_optional(c)
        .await?
        .as_ref()
        .map(describe))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    scope: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
    state: Option<String>,
}
pub async fn history(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<Page>,
) -> Result<Json<Value>> {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let all = match q.scope.as_deref() {
        None | Some("mine") => false,
        Some("platform") => {
            u.admin()?;
            true
        }
        _ => return Err(bad("查询范围无效")),
    };
    let status = match q.state.as_deref() {
        None | Some("all") => "1",
        Some("open") => "ended_ms IS NULL",
        Some("done") => "ended_ms IS NOT NULL",
        _ => return Err(bad("保障状态无效")),
    };
    let limit = q.limit.unwrap_or(20);
    ensure(
        (1..=100).contains(&limit) && q.before.is_none_or(|b| b > 0),
        "分页无效",
    )?;
    let page = if all {
        format!(
            "SELECT seq FROM c2c_fast_holds WHERE seq<?1 AND {status} ORDER BY seq DESC LIMIT ?2"
        )
    } else {
        format!(
            "SELECT seq FROM (SELECT seq FROM c2c_fast_holds WHERE merchant=?3 AND seq<?1 AND {status} UNION ALL SELECT seq FROM c2c_fast_holds WHERE party=?3 AND seq<?1 AND {status}) ORDER BY seq DESC LIMIT ?2"
        )
    };
    let sql = format!(
        "WITH page AS MATERIALIZED ({page}) {READ} WHERE h.seq IN (SELECT seq FROM page) ORDER BY h.seq DESC"
    );
    let query = sqlx::query(&sql)
        .bind(q.before.unwrap_or(i64::MAX))
        .bind(limit as i64 + 1);
    let rows = if all { query } else { query.bind(&u.id) }
        .fetch_all(&mut *tx)
        .await?;
    let next = (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("seq").to_string());
    let items: Vec<_> = rows.iter().take(limit).map(describe).collect();
    Ok(Json(
        json!({"scope":if all{"platform"}else{"mine"},"owner":u.id,"items":items,"next":next}),
    ))
}
pub async fn audit(c: &mut SqliteConnection, emit: &mut impl FnMut(Value)) -> Result<(i64, i64)> {
    let count: i64 = sqlx::query_scalar(SCHEMA).fetch_one(&mut *c).await?;
    if count != 2 {
        let used = sqlx::query_scalar::<_, bool>(USED).fetch_one(c).await?;
        let bad = i64::from(count != 0 || used);
        if bad > 0 {
            emit(json!({"checks":["fast_guarantee_schema"]}))
        }
        return Ok((0, bad));
    }
    let mut issues = 0;
    let mut broken = sqlx::query(include_str!("checks.sql")).fetch(&mut *c);
    while let Some(r) = broken.try_next().await? {
        issues += 1;
        emit(json!({"order":r.get::<Option<&str>,_>("ref"),"checks":[r.get::<&str,_>("reason")]}));
    }
    drop(broken);
    let sql = format!(
        "SELECT p.*,json_extract(c.result,'$.fastGuarantee.termsDigest') receipt FROM ({READ}) p LEFT JOIN commands c ON c.uid=p.merchant AND c.nonce=p.nonce"
    );
    let mut rows = sqlx::query(&sql).fetch(&mut *c);
    let mut holds = 0;
    while let Some(r) = rows.try_next().await? {
        holds += 1;
        let approve = digest(r.get::<&str, _>("approval").as_bytes());
        let pos = r.get::<i64, _>("posted");
        let previously = i128::from(r.get::<i64, _>("prior_held"));
        let total = previously + i128::from(r.get::<i64, _>("quantity"));
        if r.get::<Option<&str>, _>("receipt") != Some(&approve)
            || total > i128::from(capacity(pos))
            || total + i128::from(r.get::<i64, _>("other_claims")) > i128::from(pos)
        {
            issues += 1;
            emit(json!({"order":r.get::<&str,_>("order_id"),"checks":["fast_approved_terms"]}));
        }
    }
    drop(rows);
    let mut proofs=sqlx::query("SELECT h.order_id,h.proof_digest,p.jpeg FROM c2c_fast_holds h JOIN c2c_evidence p ON p.seq=h.evidence").fetch(c);
    while let Some(r) = proofs.try_next().await? {
        if digest(r.get::<&[u8], _>("jpeg")) != r.get::<&str, _>("proof_digest") {
            issues += 1;
            emit(json!({"order":r.get::<&str,_>("order_id"),"checks":["fast_shared_evidence"]}));
        }
    }
    Ok((holds, issues))
}
