use super::*;
use futures_util::TryStreamExt;
type Rows = Vec<SqliteRow>;
fn movement(r: &SqliteRow, k: &str) -> Value {
    json!(r.get::<Option<i64>, _>(k).map(|n| n.to_string()))
}
const SELECT: &str =
    "SELECT r.*,d.asset,d.terms FROM xlan_drop_receipts r JOIN xlan_drops d ON d.id=r.campaign";
fn receipt(r: &SqliteRow, support: bool, admin: bool) -> Result<Value> {
    let t = read_terms(r.get("terms"))?;
    let amount = r.get::<i64, _>("amount");
    let created = r.get::<i64, _>("created_ms");
    let mut out = json!({"id":r.get::<&str,_>("id"),"asset":t.asset,"amount":fmt(amount),"state":if amount>0{"credited"}else{"dust"},
   "campaign":r.get::<&str,_>("campaign"),"wallet":"spot","created":created/1000,"createdMs":created,"credit":movement(r,"credit"),
   "startMs":t.start_ms,"endMs":t.end_ms,"budget":t.budget,"cap":t.cap,"commitment":t.commitment});
    if !support {
        out["seq"] = json!(r.get::<i64, _>("seq").to_string());
        out["owner"] = json!(r.get::<&str, _>("uid"));
        out["weight"] = json!(r.get::<&str, _>("weight"));
        out["totalWeight"] = json!(t.total_weight);
        out["opening"] = json!(fmt(r.get("opening")));
        out["closing"] = json!(fmt(r.get("closing")));
        out["changes"] = json!(r.get::<i64, _>("changes"));
        if admin {
            out["debit"] = movement(r, "debit");
        }
    }
    Ok(out)
}
pub async fn support_card(c: &mut SqliteConnection, uid: &str, key: &str) -> Result<Option<Value>> {
    let row = sqlx::query(&format!("{SELECT} WHERE r.uid=? AND r.id=?"))
        .bind(uid)
        .bind(key)
        .fetch_optional(c)
        .await?;
    row.as_ref().map(|r| receipt(r, true, false)).transpose()
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    scope: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
    asset: Option<String>,
    campaign: Option<String>,
    id: Option<String>,
    uid: Option<String>,
}
impl Page {
    fn access(&self, u: &User, rounds: bool) -> Result<bool> {
        ensure(
            (1..=50).contains(&self.limit.unwrap_or(20))
                && self.before.is_none_or(|b| b > 0)
                && self
                    .asset
                    .as_ref()
                    .is_none_or(|x| COINS.contains(&x.as_str()))
                && (!rounds || self.uid.is_none()),
            "请核对筛选条件",
        )?;
        for key in [&self.id, &self.campaign, &self.uid].into_iter().flatten() {
            ensure(!key.is_empty() && key.len() <= 64, "筛选编号无效")?
        }
        match self.scope.as_deref().unwrap_or("mine") {
            "platform" => {
                u.admin()?;
                Ok(true)
            }
            "mine" => {
                ensure(
                    u.role == "customer" && self.uid.is_none(),
                    "仅限本人的持币记录",
                )?;
                Ok(false)
            }
            _ => Err(bad("空投查询范围无效")),
        }
    }
    fn finish(&self, rows: &mut Rows) -> Option<String> {
        let size = self.limit.unwrap_or(20);
        if rows.len() <= size {
            return None;
        }
        rows.truncate(size);
        Some(rows[size - 1].get::<i64, _>("seq").to_string())
    }
}
pub async fn campaigns(State(a): State<App>, h: HeaderMap, Query(q): Query<Page>) -> Reply {
    let mut tx = a.db.begin().await?;
    let c = &mut *tx;
    let u = auth::user(c, &h).await?;
    let all = q.access(&u, true)?;
    let mut sql =
        sqlx::QueryBuilder::<sqlx::Sqlite>::new("SELECT d.* FROM xlan_drops d WHERE d.seq<");
    sql.push_bind(q.before.unwrap_or(i64::MAX));
    if let Some(x) = &q.asset {
        sql.push(" AND asset=").push_bind(x);
    }
    if let Some(x) = &q.campaign {
        sql.push(" AND id=").push_bind(x);
    }
    if let Some(x) = &q.id {
        sql.push(" AND EXISTS(SELECT 1 FROM xlan_drop_receipts r WHERE r.campaign=d.id AND r.id=")
            .push_bind(x);
        if !all {
            sql.push(" AND r.uid=").push_bind(&u.id);
        }
        sql.push(")");
    }
    let mut rows = sql
        .push(" ORDER BY d.seq DESC LIMIT ")
        .push_bind((q.limit.unwrap_or(20) + 1) as i64)
        .build()
        .fetch_all(&mut *c)
        .await?;
    let next = q.finish(&mut rows);
    let mut items = Vec::new();
    for r in &rows {
        let k = r.get::<&str, _>("id");
        let t = read_terms(r.get("terms"))?;
        let completed = r.get::<Option<i64>, _>("completed_ms");
        let mut x = json!({"seq":r.get::<i64,_>("seq").to_string(),"id":k,"terms":t.public(),"paid":fmt(r.get("paid")),"done":r.get::<i64,_>("done"),
    "createdMs":r.get::<i64,_>("created_ms"),"completedMs":completed,"state":if completed.is_some(){"completed"}else{"paying"}});
        if all {
            x["sponsor"] = json!(t.owner);
            for field in ["debit", "reserve", "giveback", "returned"] {
                x[field] = movement(r, field)
            }
        } else {
            let mine = sqlx::query(&format!("{SELECT} WHERE r.campaign=? AND r.uid=?"))
                .bind(k)
                .bind(&u.id)
                .fetch_optional(&mut *c)
                .await?;
            x["mine"] = mine
                .as_ref()
                .map(|s| receipt(s, false, false))
                .transpose()?
                .unwrap_or(Value::Null);
        }
        items.push(x);
    }
    let mut data = json!({"owner":u.id,"scope":if all{"platform"}else{"mine"},"items":items,"next":next,"serverMs":now_ms()});
    if all {
        let mut funds = json!({});
        for coin in COINS {
            funds[coin] = json!({"funding":fmt(balance(c,&u.id,"funding",coin).await?.0),"reserved":fmt(balance(c,&u.id,VAULT,coin).await?.0)});
        }
        data["funds"] = funds;
        if a.sandbox {
            data["sandboxGrant"] = crate::sandbox::profile(c, &u.id).await?
        }
    } else {
        let (free, held) = crate::launchpool::units(c, &u.id).await?;
        data["available"] = json!(fmt(free + held));
        data["locked"] = json!(fmt(held));
    }
    Ok(Json(data))
}
pub async fn receipts(State(a): State<App>, h: HeaderMap, Query(q): Query<Page>) -> Reply {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let all = q.access(&u, false)?;
    let mut sql = sqlx::QueryBuilder::<sqlx::Sqlite>::new(SELECT);
    sql.push(" WHERE r.seq<")
        .push_bind(q.before.unwrap_or(i64::MAX));
    let target = if all { q.uid.as_ref() } else { Some(&u.id) };
    for (field, key) in [
        ("r.uid", target),
        ("r.campaign", q.campaign.as_ref()),
        ("d.asset", q.asset.as_ref()),
        ("r.id", q.id.as_ref()),
    ] {
        if let Some(x) = key {
            sql.push(" AND ").push(field).push("=").push_bind(x);
        }
    }
    let mut rows = sql
        .push(" ORDER BY r.seq DESC LIMIT ")
        .push_bind((q.limit.unwrap_or(20) + 1) as i64)
        .build()
        .fetch_all(&mut *tx)
        .await?;
    let next = q.finish(&mut rows);
    let items = rows
        .iter()
        .map(|r| receipt(r, false, all))
        .collect::<Result<Vec<_>>>()?;
    Ok(Json(
        json!({"owner":u.id,"scope":if all{"platform"}else{"mine"},"next":next,"items":items}),
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Detail {
    id: String,
    offset: Option<usize>,
    limit: Option<usize>,
}
pub async fn basis(State(a): State<App>, h: HeaderMap, Query(q): Query<Detail>) -> Reply {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let offset = q.offset.unwrap_or(0);
    let size = q.limit.unwrap_or(20);
    ensure(
        u.role == "customer" && q.id.len() == 36 && (1..=50).contains(&size),
        "请核对本人的空投凭证",
    )?;
    let r = sqlx::query(&format!("{SELECT} WHERE r.uid=? AND r.id=?"))
        .bind(&u.id)
        .bind(&q.id)
        .fetch_one(&mut *tx)
        .await?;
    let t = read_terms(r.get("terms"))?;
    let w = t.window()?;
    let mut x = Share::new(u.id.clone(), &w);
    let mut count = 0;
    let mut items = Vec::new();
    let mut source = None;
    let mut emit = |s: weights::Span, origin: &Option<String>| {
        if s.weight <= 0 {
            return;
        }
        if count >= offset && items.len() < size {
            items.push(json!({"startMs":s.start,"endMs":s.end,"balance":fmt(s.balance),"eligible":fmt(s.held),"weight":s.weight.to_string(),"source":origin}));
        }
        count += 1;
    };
    let sql = format!("{} AND s.uid=?2 ORDER BY s.seq", weights::SOURCE);
    let mut rows = sqlx::query(&sql)
        .bind(w.through)
        .bind(&u.id)
        .fetch(&mut *tx);
    while let Some(row) = rows.try_next().await? {
        let p = weights::Point::row(&row);
        emit(x.push(&p, &w)?, &source);
        source = Some(p.id);
    }
    emit(x.extend(w.end, &w)?, &source);
    ensure(
        x.weight.to_string() == r.get::<&str, _>("weight")
            && x.opening == r.get::<i64, _>("opening")
            && x.closing == r.get::<i64, _>("closing")
            && x.changes == r.get::<i64, _>("changes")
            && offset < count,
        "空投持仓明细与原始凭证不符",
    )?;
    Ok(Json(
        json!({"owner":u.id,"id":q.id,"items":items,"count":count,"offset":offset,"weight":x.weight.to_string(),
 "next":(items.len()<count-offset).then(||offset+items.len())}),
    ))
}
