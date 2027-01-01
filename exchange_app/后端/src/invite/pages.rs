use super::*;
use futures_util::TryStreamExt;
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    scope: Option<String>,
    view: Option<String>,
    uid: Option<String>,
    code: Option<String>,
    id: Option<String>,
    market: Option<String>,
    asset: Option<String>,
    direction: Option<String>,
    active: Option<bool>,
    before: Option<i64>,
    limit: Option<i64>,
}

fn link_row(r: &SqliteRow, admin: bool) -> Value {
    let mut out = json!({"code":r.get::<&str,_>("code"),"spot":r.get::<i64,_>("spot"),"perp":r.get::<i64,_>("perp"),"atMs":r.get::<i64,_>("created_ms"),
 "retiredMs":r.get::<Option<i64>,_>("closed"),"joined":r.get::<i64,_>("joined"),"traded":r.get::<i64,_>("traded")});
    if admin {
        out["owner"] = json!(r.get::<&str, _>("owner"));
    }
    out
}
fn card(r: &SqliteRow) -> Value {
    json!({"wallet":"funding","created":r.get::<i64,_>("at_ms")/1000,"market":r.get::<&str,_>("market"),
 "asset":r.get::<&str,_>("asset"),"amount":fmt(r.get("amount")),"direction":r.get::<&str,_>("direction"),
 "pct":r.get::<i64,_>("pct"),"state":r.get::<&str,_>("state"),"movement":r.get::<Option<i64>,_>("movement").map(|i|i.to_string())})
}
pub async fn receipt(c: &mut SqliteConnection, owner: &str, key: &str) -> Result<Option<Value>> {
    Ok(
        sqlx::query("SELECT * FROM invite_credits WHERE uid=? AND id=?")
            .bind(owner)
            .bind(key)
            .fetch_optional(c)
            .await?
            .as_ref()
            .map(card),
    )
}
fn credit(r: &SqliteRow) -> Value {
    let mut v = card(r);
    v["id"] = json!(r.get::<&str, _>("id"));
    v["code"] = json!(r.get::<&str, _>("code"));
    v["atMs"] = json!(r.get::<i64, _>("at_ms"));
    // Never return a friend's identity, order number, price, or fee to the inviter.
    if v["direction"] == "friend" {
        v["order"] = json!(r.get::<&str, _>("order_id"));
        v["basis"] = json!(fmt(r.get("basis")));
        v["fill"] = json!(r.get::<i64, _>("fill_seq").to_string());
        v["symbol"] = json!(r.get::<&str, _>("symbol"));
    }
    v
}
fn admin_row(r: &SqliteRow) -> Value {
    let n = |k: &str| r.get::<i64, _>(k).to_string();
    let money = |k: &str| fmt(r.get(k));
    let s = |k: &str| r.get::<&str, _>(k).to_string();
    let movement = |k: &str| r.get::<Option<i64>, _>(k).map(|x| x.to_string());
    json!({"id":s("id"),"owner":s("owner"),"guest":s("guest"),"code":s("code"),"order":s("order_id"),"symbol":s("symbol"),"asset":s("asset"),
 "market":s("market"),"atMs":r.get::<i64,_>("at_ms"),"policy":n("policy"),"fill":n("fill_seq"),"reason":s("reason"),
 "basis":money("basis"),"xlan":money("xlan"),"rate":r.get::<i64,_>("rate"),"share":r.get::<i64,_>("share"),
 "inviter":money("inviter"),"friend":money("friend"),"debit":movement("debit"),"inviterMovement":movement("inviter_move"),"friendMovement":movement("friend_move"),
 "paid":money("gross"),"vipRefund":money("vip_refund"),"xlanRefund":money("xlan_refund")})
}

async fn overview(c: &mut SqliteConnection, uid: Option<&str>) -> Result<Value> {
    let (links,live,joined):(i64,i64,i64)=sqlx::query_as("SELECT COUNT(*),COUNT(*)-COUNT(t.seq),
 (SELECT COUNT(*) FROM invite_members m JOIN invite_links l ON l.code=m.code WHERE (?1 IS NULL OR l.owner=?1))
 FROM invite_links l LEFT JOIN invite_retired t ON t.code=l.code WHERE (?1 IS NULL OR l.owner=?1)").bind(uid).fetch_one(&mut *c).await?;
    let mut summary = BTreeMap::<String, [i128; 2]>::new();
    {
        let mut rows=sqlx::query("SELECT asset,inviter amount,0 direction FROM invite_awards WHERE inviter>0 AND (?1 IS NULL OR owner=?1)
 UNION ALL SELECT asset,friend,1 FROM invite_awards WHERE friend>0 AND (?1 IS NULL OR guest=?1)")
 .bind(uid).fetch(&mut *c);
        while let Some(row) = rows.try_next().await? {
            summary.entry(row.get("asset")).or_default()
                [row.get::<i64, _>("direction") as usize] +=
                i128::from(row.get::<i64, _>("amount"));
        }
    }
    let totals = summary
        .into_iter()
        .map(|(asset, [a, b])| json!({"asset":asset,"inviter":fmt_wide(a),"friend":fmt_wide(b)}))
        .collect::<Vec<_>>();
    let mut out = json!({"links":links,"live":live,"joined":joined,"totals":totals,"limit":LIMIT});
    if let Some(x) = uid {
        let (free, locked) = crate::launchpool::units(c, x).await?;
        let held = free + locked;
        out["balance"] = json!(fmt(held));
        out["rate"] = json!(settlement::bracket(held));
        out["binding"]=json!(sqlx::query("SELECT m.code,m.created_ms,l.spot,l.perp FROM invite_members m JOIN invite_links l ON l.code=m.code WHERE m.uid=?")
 .bind(x).fetch_optional(c).await?.map(|r|json!({"code":r.get::<&str,_>("code"),"spot":r.get::<i64,_>("spot"),"perp":r.get::<i64,_>("perp"),"atMs":r.get::<i64,_>("created_ms")})));
    }
    Ok(out)
}
pub async fn page(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<Filter>,
) -> Result<Json<Value>> {
    let mut tx = a.trade_reads.begin().await?;
    let c = &mut *tx;
    let u = auth::user(c, &h).await?;
    let scope = q.scope.as_deref().unwrap_or("mine");
    let admin = scope == "platform";
    let uid = if admin {
        u.admin()?;
        q.uid.as_deref()
    } else {
        if scope != "mine" || u.role != "customer" || q.uid.is_some() {
            return Err(denied("仅可查询本人的邀请记录"));
        }
        Some(u.id.as_str())
    };
    auth::rate(&a, format!("invites:{}", u.id), 120)?;
    let view = q.view.as_deref().unwrap_or("credits");
    let links = view == "links";
    let limit = q.limit.unwrap_or(20);
    let cursor = q.before.unwrap_or(i64::MAX);
    ensure(
        (1..=60).contains(&limit)
            && cursor > 0
            && uid.is_none_or(|v| !v.is_empty() && v.len() <= 64)
            && q.code.as_deref().is_none_or(valid_code)
            && q.id.as_deref().is_none_or(|v| v.len() == 36)
            && q.market
                .as_deref()
                .is_none_or(|v| matches!(v, "spot" | "margin" | "perp"))
            && q.asset
                .as_deref()
                .is_none_or(|v| matches!(v, "USDT" | "BNB" | "BTC" | "ETH" | "SOL"))
            && q.direction
                .as_deref()
                .is_none_or(|v| !admin && matches!(v, "friend" | "inviter"))
            && (links
                && q.id.is_none()
                && q.market.is_none()
                && q.asset.is_none()
                && q.direction.is_none()
                || view == "credits" && q.active.is_none()),
        "邀请筛选条件无效",
    )?;
    let link_sql="SELECT l.*,t.created_ms closed,(SELECT count(*) FROM invite_members m WHERE m.code=l.code) joined,
 (SELECT count(*) FROM invite_members m WHERE m.code=l.code AND EXISTS(SELECT 1 FROM invite_awards z WHERE z.member=m.seq AND z.reason='ok')) traded
 FROM invite_links l LEFT JOIN invite_retired t ON t.code=l.code
 WHERE (?1 IS NULL OR l.owner=?1) AND (?2 IS NULL OR l.code=?2) AND (?3 IS NULL OR (t.seq IS NULL)=?3) AND l.seq<?4 ORDER BY l.seq DESC LIMIT ?5";
    let user_sql="SELECT r.*,m.code,w.basis,w.order_id,w.fill_seq,o.symbol FROM invite_credits r
 JOIN invite_awards w ON w.seq=r.seq JOIN invite_members m ON m.seq=w.member JOIN orders o ON o.id=w.order_id
 WHERE r.uid=?1 AND (?2 IS NULL OR m.code=?2) AND (?3 IS NULL OR r.id=?3)
 AND (?4 IS NULL OR r.market=?4) AND (?5 IS NULL OR r.asset=?5) AND (?6 IS NULL OR r.direction=?6)
 AND r.seq<?7 ORDER BY r.seq DESC LIMIT ?8";
    let staff_sql="SELECT r.*,m.code,o.symbol,CASE WHEN b.state='applied' THEN b.bnb ELSE t.paid END gross,
 COALESCE(x.refund,0) xlan_refund,COALESCE(v.refund,0) vip_refund FROM invite_awards r JOIN invite_members m ON m.seq=r.member
 JOIN orders o ON o.id=r.order_id JOIN trade_fill_fees t ON t.order_id=r.order_id AND t.fill_seq=r.fill_seq
 LEFT JOIN bnb_fee_fills b ON b.order_id=t.order_id AND b.fill_seq=t.fill_seq
 LEFT JOIN xlan_settlements x ON x.order_id=t.order_id AND x.fill_seq=t.fill_seq
 LEFT JOIN vip_entries e ON e.order_id=t.order_id AND e.fill_seq=t.fill_seq LEFT JOIN vip_rebates v ON v.id=e.id
 WHERE (?1 IS NULL OR r.owner=?1 OR r.guest=?1) AND (?2 IS NULL OR m.code=?2) AND (?3 IS NULL OR r.id=?3)
 AND (?4 IS NULL OR r.market=?4) AND (?5 IS NULL OR r.asset=?5) AND ?6 IS NULL
 AND r.seq<?7 ORDER BY r.seq DESC LIMIT ?8";
    let rows = if links {
        sqlx::query(link_sql)
            .bind(uid)
            .bind(&q.code)
            .bind(q.active)
            .bind(cursor)
            .bind(limit + 1)
            .fetch_all(&mut *c)
            .await?
    } else {
        sqlx::query(if admin { staff_sql } else { user_sql })
            .bind(uid)
            .bind(&q.code)
            .bind(&q.id)
            .bind(&q.market)
            .bind(&q.asset)
            .bind(&q.direction)
            .bind(cursor)
            .bind(limit + 1)
            .fetch_all(&mut *c)
            .await?
    };
    let next = (rows.len() > limit as usize)
        .then(|| rows[limit as usize - 1].get::<i64, _>("seq").to_string());
    let items = rows
        .iter()
        .take(limit as usize)
        .map(|r| {
            if links {
                link_row(r, admin)
            } else if admin {
                admin_row(r)
            } else {
                credit(r)
            }
        })
        .collect::<Vec<_>>();
    let policy = current(c).await?;
    let summary = overview(c, uid).await?;
    let mut out = json!({"actor":u.id,"owner":uid,"scope":scope,"policy":policy,"view":view,"summary":summary,"items":items,"next":next,"serverMs":now_ms()});
    if admin {
        out["authenticatorRequired"] = json!(auth::authenticator::enabled(c, &u.id).await?);
        let p = sqlx::query("SELECT * FROM invite_programs ORDER BY seq DESC LIMIT 20")
            .fetch_all(c)
            .await?;
        out["log"]=json!(p.iter().map(|r|json!({"actor":r.get::<&str,_>("actor"),"active":r.get::<bool,_>("active"),"atMs":r.get::<i64,_>("created_ms"),"revision":r.get::<i64,_>("seq").to_string(),"afterFill":r.get::<i64,_>("after_fill").to_string()})).collect::<Vec<_>>());
    }
    Ok(Json(out))
}
pub async fn resolve(
    State(a): State<App>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    let nonce = crate::api::command_nonce(&h)?;
    let sig = digest(v.to_string().as_bytes());
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let s = auth::command_session(&mut *tx, &h, nonce).await?;
    let uid = s.user.id.as_str();
    let kind = text(&v, "kind", 30)?;
    if kind == POLICY {
        s.user.admin()?
    } else {
        ensure(
            s.user.role == "customer" && matches!(kind, CREATE | STOP),
            "仅可核对自己的邀请申请",
        )?;
    }
    ensure(v.get("verification").is_none(), "请勿提交动态码")?;
    let fence = format!("invite-abandoned/{sig}");
    let item = match s.record {
        Some((k, _)) if k == fence => None,
        Some((k, body)) => Some(crate::api::stored_result(&k, &body, &sig)?),
        None => {
            auth::rate(&a, format!("invite-resolve:{uid}"), 32)?;
            sqlx::query("INSERT INTO commands VALUES(?,?,?,'null')")
                .bind(uid)
                .bind(nonce)
                .bind(fence)
                .execute(&mut *tx)
                .await?;
            None
        }
    };
    tx.commit().await?;
    Ok(Json(
        json!({"owner":uid,"operation":nonce,"item":item,"status":if item.is_some(){"posted"}else{"abandoned"}}),
    ))
}
