use super::*;
use crate::api::command_nonce;
use axum::extract::{Path, Query};

fn summary(r: &SqliteRow) -> Value {
    json!({"id":r.get::<&str,_>("id"),"owner":r.get::<&str,_>("uid"),"state":r.get::<&str,_>("state"),
        "createdMs":r.get::<i64,_>("created_ms"),"untilMs":r.get::<i64,_>("until_ms"),"finishedMs":r.get::<Option<i64>,_>("finished_ms"),
        "reason":r.get::<&str,_>("reason"),"orders":r.get::<i64,_>("orders"),"conditions":r.get::<i64,_>("conditions"),"released":fmt(r.get("released"))})
}
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Page {
    scope: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
    view: Option<String>,
    filter: Option<String>,
}
impl Page {
    fn check(&self, u: &User) -> Result<(bool, usize, i64)> {
        let platform = match self.scope.as_deref().unwrap_or("mine") {
            "mine" => false,
            "platform" => {
                u.admin()?;
                true
            }
            _ => return Err(bad("查询范围无效")),
        };
        let limit = self.limit.unwrap_or(25);
        let before = self.before.unwrap_or(i64::MAX);
        ensure((1..=100).contains(&limit) && before > 0, "分页位置无效")?;
        Ok((platform, limit, before))
    }
}
pub async fn history(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<Page>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let (all, limit, before) = q.check(&u)?;
    ensure(q.view.is_none() && q.filter.is_none(), "请选择平仓批次")?;
    if q.before.is_some() {
        let visible: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM close_batches WHERE seq=? AND (uid=? OR ?))",
        )
        .bind(before)
        .bind(&u.id)
        .bind(all)
        .fetch_one(&mut *tx)
        .await?;
        ensure(visible, "分页位置不属于当前查询范围")?;
    }
    let scope = if all { "1" } else { "uid=?3" };
    let sql =
        format!("SELECT * FROM close_batches WHERE seq<?1 AND {scope} ORDER BY seq DESC LIMIT ?2");
    let mut query = sqlx::query(&sql).bind(before).bind((limit + 1) as i64);
    if !all {
        query = query.bind(&u.id)
    }
    let rows = query.fetch_all(&mut *tx).await?;
    let next = (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("seq").to_string());
    Ok(Json(
        json!({"owner":u.id,"scope":if all{"platform"}else{"mine"},"items":rows.iter().take(limit).map(summary).collect::<Vec<_>>(),"next":next}),
    ))
}
pub async fn detail(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<Page>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let (all, limit, before) = q.check(&u)?;
    let r = sqlx::query("SELECT * FROM close_batches WHERE id=? AND (uid=? OR ?)")
        .bind(id)
        .bind(&u.id)
        .bind(all)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| {
            Error(
                axum::http::StatusCode::NOT_FOUND,
                "没有可查询的平仓记录".into(),
            )
        })?;
    let seq = r.get::<i64, _>("seq");
    let view = q.view.as_deref().unwrap_or("legs");
    let filter = q.filter.as_deref().unwrap_or("all");
    let legs = view == "legs";
    let (table, clause) = match (view, filter) {
        ("legs", "all") => ("close_legs", "1"),
        ("legs", "filled") => ("close_legs", "filled>0"),
        ("legs", "residual") => (
            "close_legs",
            "state<>'waiting' AND requested-moved-filled-other_closed>0",
        ),
        ("legs", "waiting") => ("close_legs", "state='waiting'"),
        ("orders", "all") => ("close_cancellations", "kind='order'"),
        ("conditions", "all") => ("close_cancellations", "kind<>'order'"),
        _ => return Err(bad("平仓记录筛选无效")),
    };
    if q.before.is_some() {
        let cursor_clause = if legs { "1" } else { clause };
        let sql = format!(
            "SELECT EXISTS(SELECT 1 FROM {table} WHERE batch=? AND seq=? AND {cursor_clause})"
        );
        let valid: bool = sqlx::query_scalar(&sql)
            .bind(seq)
            .bind(before)
            .fetch_one(&mut *tx)
            .await?;
        ensure(valid, "分页位置不属于本批记录")?;
    }
    let sql = format!(
        "SELECT * FROM {table} WHERE batch=? AND seq<? AND {clause} ORDER BY seq DESC LIMIT ?"
    );
    let rows = sqlx::query(&sql)
        .bind(seq)
        .bind(before)
        .bind((limit + 1) as i64)
        .fetch_all(&mut *tx)
        .await?;
    let next = (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("seq").to_string());
    let items:Vec<Value>=rows.iter().take(limit).map(|x|{
        if legs{
            let requested=x.get::<i64,_>("requested");let moved=x.get::<i64,_>("moved");
            let filled=x.get::<i64,_>("filled");let other=x.get::<i64,_>("other_closed");
            json!({"seq":x.get::<i64,_>("seq").to_string(),"contract":x.get::<&str,_>("contract"),"root":x.get::<&str,_>("root"),
                "symbol":x.get::<&str,_>("symbol"),"side":if x.get::<bool,_>("is_long"){"long"}else{"short"},
                "quantity":fmt(requested),"filled":fmt(filled),"otherClosed":fmt(other),"moved":fmt(moved),"remaining":fmt(requested-moved-filled-other),
                "bound":fmt(x.get("bound")),"order":x.get::<Option<&str>,_>("child"),"state":x.get::<&str,_>("state"),
                "reason":x.get::<&str,_>("reason"),"finishedMs":x.get::<Option<i64>,_>("finished_ms")})
        }else{json!({"seq":x.get::<i64,_>("seq").to_string(),"id":x.get::<&str,_>("subject"),"kind":x.get::<&str,_>("kind"),
            "symbol":x.get::<&str,_>("symbol"),"side":x.get::<&str,_>("side"),"quantity":x.get::<Option<i64>,_>("quantity").map(fmt),"released":fmt(x.get("reserve"))})}
    }).collect();
    let rows = sqlx::query("SELECT * FROM close_totals WHERE batch=? ORDER BY symbol,is_long DESC")
        .bind(seq)
        .fetch_all(&mut *tx)
        .await?;
    let totals:Vec<Value>=rows.iter().map(|r|{
        let amount=|units:&str,atoms:&str|i128::from(r.get::<i64,_>(units))*i128::from(SCALE)+i128::from(r.get::<i64,_>(atoms));
        let qty=amount("original_units","original_atoms");let fill=amount("fill_units","fill_atoms");let other=amount("settled_units","settled_atoms");
        json!({"symbol":r.get::<&str,_>("symbol"),"side":if r.get::<bool,_>("is_long"){"long"}else{"short"},
            "lots":r.get::<i64,_>("roots"),"waiting":r.get::<i64,_>("waiting"),"quantity":fmt_wide(qty),"filled":fmt_wide(fill),
            "otherClosed":fmt_wide(other),"remaining":fmt_wide(qty-fill-other)})
    }).collect();
    Ok(Json(
        json!({"viewer":u.id,"batch":summary(&r),"totals":totals,"items":items,"view":view,"filter":filter,"next":next}),
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    #[serde(default)]
    abandon: bool,
}
pub async fn receipt(
    State(app): State<App>,
    h: HeaderMap,
    Json(q): Json<Receipt>,
) -> Result<Json<Value>> {
    let key = command_nonce(&h)?;
    let mut tx = if q.abandon {
        app.writer.begin_with("BEGIN IMMEDIATE").await?
    } else {
        app.db.begin().await?
    };
    let u = auth::user(&mut tx, &h).await?;
    let batch = sqlx::query("SELECT * FROM close_batches WHERE uid=? AND nonce=?")
        .bind(&u.id)
        .bind(key)
        .fetch_optional(&mut *tx)
        .await?;
    let (status, record) = if let Some(r) = batch {
        ("posted", Some(summary(&r)))
    } else {
        let fingerprint: Option<String> =
            sqlx::query_scalar("SELECT fingerprint FROM commands WHERE uid=? AND nonce=?")
                .bind(&u.id)
                .bind(key)
                .fetch_optional(&mut *tx)
                .await?;
        match fingerprint.as_deref() {
            Some("close-all-abandoned") => ("abandoned", None),
            Some(_) => return Err(bad("操作编号已用于其他业务")),
            None if q.abandon => {
                auth::rate(&app, format!("close-all-abandon:{}", u.id), 24)?;
                sqlx::query("INSERT INTO commands VALUES(?,?,'close-all-abandoned','null')")
                    .bind(&u.id)
                    .bind(key)
                    .execute(&mut *tx)
                    .await?;
                ("abandoned", None)
            }
            None => ("missing", None),
        }
    };
    tx.commit().await?;
    Ok(Json(
        json!({"owner":u.id,"operation":key,"status":status,"batch":record}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FillPage {
    order: String,
    before: Option<i64>,
    limit: Option<usize>,
    scope: Option<String>,
}

pub async fn fills(
    State(app): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<FillPage>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let (all, limit, _) = Page {
        scope: q.scope,
        limit: q.limit,
        before: q.before,
        ..Page::default()
    }
    .check(&u)?;
    let (side,owner):(String,String)=sqlx::query_as("SELECT o.side,b.uid FROM close_batches b JOIN close_legs l ON l.batch=b.seq
        JOIN orders o ON o.id=l.child AND o.uid=b.uid WHERE b.id=? AND l.child=? AND (b.uid=? OR ?)")
        .bind(&id).bind(&q.order).bind(&u.id).bind(all).fetch_optional(&mut *tx).await?
        .ok_or_else(||Error(axum::http::StatusCode::NOT_FOUND,"没有此批次的成交委托".into()))?;
    let (items, next) =
        crate::order_fills::page(&mut tx, &q.order, &side, 0, i64::MAX, q.before, limit).await?;
    Ok(Json(
        json!({"batch":id,"order":q.order,"owner":owner,"items":items,"next":next}),
    ))
}
