use super::*;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    scope: Option<String>,
    uid: Option<String>,
    id: Option<String>,
    asset: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
}
impl Filter {
    fn access(&self, u: &User, events: bool) -> Result<(String, &str, usize)> {
        let scope = self.scope.as_deref().unwrap_or("mine");
        let owner = match scope {
            "platform" => {
                u.admin()?;
                self.uid.clone().unwrap_or_default()
            }
            "mine" if u.role == "customer" && self.uid.as_ref().is_none_or(|v| v == &u.id) => {
                u.id.clone()
            }
            _ => return Err(denied("只能查询本人的转出保护")),
        };
        let n = self.limit.unwrap_or(20);
        ensure(
            (1..=50).contains(&n)
                && owner.len() <= 64
                && self.before.is_none_or(|b| b > 0)
                && self
                    .asset
                    .as_deref()
                    .is_none_or(|s| ASSETS.contains(&s) || !events && s == "ALL")
                && self.id.as_ref().is_none_or(|id| id.len() == 36),
            "请检查转出记录查询范围",
        )?;
        Ok((owner, scope, n))
    }
}
pub(super) fn item(row: &SqliteRow) -> Value {
    let r = Rule::read(row);
    json!({"id":row.get::<&str,_>("id"),"seq":row.get::<i64,_>("seq").to_string(),"owner":row.get::<&str,_>("uid"),
 "revision":row.get::<i64,_>("revision").to_string(),"asset":row.get::<&str,_>("asset"),"action":row.get::<&str,_>("action"),
 "prior":r.prior.map(fmt),"amount":r.amount.map(fmt),"created":row.get::<i64,_>("created"),"starts":r.starts,"ends":r.ends,
 "authenticator":row.get::<bool,_>("factor")})
}
fn event(row: &SqliteRow) -> Value {
    json!({"id":row.get::<&str,_>("ref"),"seq":row.get::<i64,_>("seq").to_string(),"owner":row.get::<&str,_>("uid"),
 "asset":row.get::<&str,_>("asset"),"quantity":fmt(row.get("quantity")),"at":row.get::<i64,_>("at"),"kind":row.get::<&str,_>("kind"),
 "phase":row.get::<&str,_>("phase"),"active":row.get::<bool,_>("active"),"legacy":row.get::<bool,_>("legacy")})
}
async fn summary(c: &mut SqliteConnection, uid: &str, t: i64) -> Result<Value> {
    let mut assets = Vec::new();
    for coin in ASSETS {
        let rule = latest(c, uid, coin).await?;
        let cap = rule.cap(t);
        let mut held = 0i128;
        let mut settled = 0i128;
        let mut next: Option<i64> = None;
        let rows=sqlx::query("SELECT phase,quantity,at FROM outbound_events e WHERE uid=?1 AND asset=?2 AND (
   (phase='settled' AND at>?3) OR (phase='hold' AND NOT EXISTS(SELECT 1 FROM outbound_events x WHERE x.ref=e.ref AND x.kind=e.kind AND x.phase<>'hold')))").bind(uid).bind(coin).bind(t-DAY).fetch_all(&mut *c).await?;
        for r in rows {
            let q = i128::from(r.get::<i64, _>("quantity"));
            if r.get::<&str, _>("phase") == "hold" {
                held += q
            } else {
                settled += q;
                let free = r.get::<i64, _>("at") + DAY;
                next = Some(next.unwrap_or(free).min(free));
            }
        }
        assets.push(json!({"asset":coin,"limit":cap.map(fmt),"held":fmt_wide(held),"settled":fmt_wide(settled),
   "remaining":cap.map(|v|fmt_wide((i128::from(v)-held-settled).max(0))),"nextExpiry":next,
   "pending":if rule.starts>t{json!({"limit":rule.amount.map(fmt),"starts":rule.starts})}else{Value::Null}}));
    }
    let end = latest(c, uid, "ALL").await?.ends;
    Ok(
        json!({"uid":uid,"revision":revision(c,uid).await?.to_string(),"lockedUntil":if end>t{end}else{0},"assets":assets}),
    )
}
async fn query(a: App, h: HeaderMap, q: Filter, events: bool) -> Reply {
    let mut c = a.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    let (uid, scope, n) = q.access(&u, events)?;
    let t = now();
    let (base, key) = if events {
        (
            "SELECT e.*, (e.phase='settled' AND e.at>?6-86400) OR (e.phase='hold' AND NOT EXISTS(SELECT 1 FROM outbound_events x WHERE x.kind=e.kind AND x.ref=e.ref AND x.phase<>'hold')) AS active FROM outbound_events e",
            "ref",
        )
    } else {
        ("SELECT * FROM outbound_rules", "id")
    };
    let stmt = format!(
        "{base} WHERE seq<?1 AND (?2='' OR uid=?2) AND (?3='' OR asset=?3) AND (?4='' OR {key}=?4) ORDER BY seq DESC LIMIT ?5"
    );
    let sql = sqlx::query(&stmt)
        .bind(q.before.unwrap_or(i64::MAX))
        .bind(&uid)
        .bind(q.asset.as_deref().unwrap_or(""))
        .bind(q.id.as_deref().unwrap_or(""))
        .bind((n + 1) as i64);
    let rows = if events { sql.bind(t) } else { sql }
        .fetch_all(&mut *c)
        .await?;
    let next = (rows.len() > n).then(|| rows[n - 1].get::<i64, _>("seq").to_string());
    let items: Vec<_> = rows
        .iter()
        .take(n)
        .map(if events { event } else { item })
        .collect();
    let current = if !events && !uid.is_empty() {
        summary(&mut c, &uid, t).await?
    } else {
        Value::Null
    };
    Ok(Json(
        json!({"owner":u.id,"scope":scope,"summary":current,"serverNow":t,"items":items,"next":next}),
    ))
}
pub async fn list(State(a): State<App>, h: HeaderMap, Query(q): Query<Filter>) -> Reply {
    query(a, h, q, false).await
}
pub async fn usage(State(a): State<App>, h: HeaderMap, Query(q): Query<Filter>) -> Reply {
    query(a, h, q, true).await
}
// A customer can ask support about one change without sharing the numeric
// limit, transfer destinations, authentication methods or account activity.
pub async fn card(c: &mut SqliteConnection, uid: &str, id: &str) -> Result<Option<Value>> {
    let r = sqlx::query(
        "SELECT asset,action,created,starts,ends,revision FROM outbound_rules WHERE uid=? AND id=?",
    )
    .bind(uid)
    .bind(id)
    .fetch_optional(c)
    .await?;
    Ok(r.map(|r|json!({"asset":r.get::<&str,_>("asset"),"state":r.get::<&str,_>("action"),"amount":r.get::<i64,_>("revision").to_string(),"created":r.get::<i64,_>("created"),"starts":r.get::<i64,_>("starts"),"ends":r.get::<i64,_>("ends"),"wallet":"funding"})))
}
