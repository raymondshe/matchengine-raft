use super::levels::{CALL, TARGET, ratio, target_value};
use super::*;
pub mod audit;

pub(super) fn policy_json(revision: i64, enabled: bool) -> Value {
    json!({"revision":revision.to_string(),"enabled":enabled,"ruleRevision":"1","source":"spot","callPercent":CALL,"targetPercent":TARGET})
}
pub async fn configure(
    c: &mut SqliteConnection,
    u: &User,
    v: &Value,
    nonce: &str,
) -> Result<Value> {
    ensure(
        v.as_object().is_some_and(|o| {
            o.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "kind" | "symbol" | "enabled" | "expectedRevision" | "ruleRevision"
                )
            })
        }),
        "自动补仓设置包含未知条件",
    )?;
    let market = Market::get(base(v)?)?;
    let enabled = v["enabled"]
        .as_bool()
        .ok_or_else(|| bad("请选择逐仓自动补仓开关"))?;
    if enabled {
        u.active()?;
    }
    ensure(v["ruleRevision"] == "1", "请刷新后核对自动补仓规则")?;
    let (last,active)=sqlx::query_as::<_,(i64,bool)>("SELECT revision,enabled FROM margin_topup_policies WHERE uid=? AND symbol=? ORDER BY revision DESC LIMIT 1")
        .bind(&u.id).bind(market.symbol).fetch_optional(&mut *c).await?.unwrap_or_default();
    if v["expectedRevision"] != last.to_string().as_str() || enabled == active {
        return Err(Error(
            StatusCode::CONFLICT,
            "设置已更新，请刷新后核对".into(),
        ));
    }
    let revision = last.checked_add(1).ok_or_else(|| bad("设置版本超出范围"))?;
    sqlx::query("INSERT INTO margin_topup_policies(uid,symbol,revision,enabled,after_event,rule,nonce,created_ms)
        VALUES(?1,?2,?3,?4,(SELECT COALESCE(MAX(seq),0) FROM margin_topups WHERE uid=?1 AND symbol=?2),1,?5,?6)")
        .bind(&u.id).bind(market.symbol).bind(revision).bind(enabled).bind(nonce).bind(now_ms()).execute(&mut *c).await?;
    if !enabled {
        clear_shortfall(c, &u.id, market).await?;
    }
    Ok(
        json!({"owner":u.id,"symbol":market.symbol,"wallet":market.wallet,"topUpPolicy":policy_json(revision,enabled)}),
    )
}
struct Snapshot {
    free: [i64; 2],
    held: [i64; 2],
    debt: [i64; 2],
    spot: [i64; 2],
    mark: i64,
}
impl Snapshot {
    fn from_account(p: &Portfolio, spot: [i64; 2], mark: i64) -> Self {
        Self {
            free: p.coins.each_ref().map(|h| h.free),
            held: p.coins.each_ref().map(|h| h.held),
            debt: p.coins.each_ref().map(|h| h.loan.owed()),
            spot,
            mark,
        }
    }
    fn from_row(r: &SqliteRow) -> Self {
        Self {
            free: [r.get("quote_free"), r.get("base_free")],
            held: [r.get("quote_held"), r.get("base_held")],
            debt: [r.get("quote_owed"), r.get("base_owed")],
            spot: [r.get("spot_quote"), r.get("spot_base")],
            mark: r.get("mark"),
        }
    }
    fn values(&self) -> (i128, i128) {
        let unit = [i128::from(SCALE), i128::from(self.mark)];
        let asset = (0..2)
            .map(|i| (i128::from(self.free[i]) + i128::from(self.held[i])) * unit[i])
            .sum();
        let debt = (0..2).map(|i| i128::from(self.debt[i]) * unit[i]).sum();
        (asset, debt)
    }
    // Both coins are authorized together. Plan the complete transfer before debiting either wallet.
    fn allocation(&self) -> Option<[i64; 2]> {
        let (assets, debt) = self.values();
        let mut gap = (target_value(debt) - assets).max(0);
        let mut paid = [0, 0];
        for (i, unit) in [SCALE, self.mark].into_iter().enumerate() {
            let cost = i128::from(unit);
            let capacity = self.spot[i].min(i64::MAX - self.free[i]);
            paid[i] = ((gap + cost - 1) / cost).min(i128::from(capacity)) as i64;
            gap = (gap - i128::from(paid[i]) * cost).max(0);
        }
        (gap == 0).then_some(paid)
    }
}
pub(super) fn can_fund(p: &Portfolio, mark: i64, spot: [i64; 2]) -> bool {
    Snapshot::from_account(p, spot, mark).allocation().is_some()
}
async fn clear_shortfall(c: &mut SqliteConnection, uid: &str, market: Market) -> Result<()> {
    sqlx::query(
        "UPDATE margin_topups SET shortfall_open=0 WHERE uid=? AND symbol=? AND shortfall_open=1",
    )
    .bind(uid)
    .bind(market.symbol)
    .execute(c)
    .await?;
    Ok(())
}
pub async fn apply(
    c: &mut SqliteConnection,
    uid: &str,
    market: Market,
    mark: i64,
    observed: i64,
) -> Result<()> {
    let policy:Option<i64>=sqlx::query_scalar("SELECT CASE WHEN p.enabled=1 AND u.frozen=0 AND u.banned=0 THEN p.seq END
       FROM margin_topup_policies p JOIN users u ON u.id=p.uid WHERE p.uid=? AND p.symbol=? ORDER BY p.revision DESC LIMIT 1")
       .bind(uid).bind(market.symbol).fetch_optional(&mut *c).await?.flatten();
    let Some(policy) = policy else { return Ok(()) };
    let evaluated = now();
    let p = Portfolio::read_at(c, uid, market, evaluated).await?;
    if !p.at_or_below(mark, CALL) {
        return clear_shortfall(c, uid, market).await;
    }
    if let Err(e) = crate::native_deposits::asset_available(c, market.symbol).await {
        return if e.0 == StatusCode::SERVICE_UNAVAILABLE {
            Ok(())
        } else {
            Err(e)
        };
    }
    let spot = [
        balance(c, uid, "spot", "USDT").await?.0,
        balance(c, uid, "spot", market.symbol).await?.0,
    ];
    let snap = Snapshot::from_account(&p, spot, mark);
    let (paid, status) = match snap.allocation() {
        Some(paid) => (paid, "applied"),
        None => {
            let waiting:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM margin_topups WHERE uid=? AND symbol=? AND shortfall_open=1)")
                .bind(uid).bind(market.symbol).fetch_one(&mut *c).await?;
            if waiting {
                return Ok(());
            }
            ([0, 0], "insufficient")
        }
    };
    let recorded = now_ms();
    if !(0..=90_000).contains(&(recorded - observed)) {
        return Ok(());
    }
    let journal: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(seq),0) FROM movements")
        .fetch_one(&mut *c)
        .await?;
    if status == "applied" {
        clear_shortfall(c, uid, market).await?;
    }
    let reference = id();
    for (i, coin) in market.coins().into_iter().enumerate() {
        if paid[i] > 0 {
            change(
                c,
                uid,
                "spot",
                coin,
                (-paid[i], 0),
                &reference,
                "逐仓自动补仓划出",
            )
            .await?;
            change(
                c,
                uid,
                market.wallet,
                coin,
                (paid[i], 0),
                &reference,
                "逐仓自动补仓划入",
            )
            .await?;
        }
    }
    let event=sqlx::query("INSERT INTO margin_topups(id,policy,uid,symbol,mark,observed_ms,created_ms,journal_before,quote_free,quote_held,base_free,base_held,
        quote_owed,base_owed,spot_quote,spot_base,quote_paid,base_paid,shortfall_open,status) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)")
        .bind(reference).bind(policy).bind(uid).bind(market.symbol).bind(mark).bind(observed).bind(recorded).bind(journal)
        .bind(snap.free[0]).bind(snap.held[0]).bind(snap.free[1]).bind(snap.held[1]).bind(snap.debt[0]).bind(snap.debt[1])
        .bind(spot[0]).bind(spot[1]).bind(paid[0]).bind(paid[1]).bind(status=="insufficient").bind(status).execute(&mut *c).await?.last_insert_rowid();
    record_debts(c, DebtEvidence::TopUp, uid, market, event, evaluated).await?;
    Ok(())
}
fn receipt(r: &SqliteRow) -> Value {
    let snap = Snapshot::from_row(r);
    let (assets, debt) = snap.values();
    let q: i64 = r.get("quote_paid");
    let b: i64 = r.get("base_paid");
    let symbol: &str = r.get("symbol");
    let after = assets + i128::from(q) * i128::from(SCALE) + i128::from(b) * i128::from(snap.mark);
    json!({"seq":r.get::<i64,_>("seq").to_string(),"id":r.get::<&str,_>("id"),"owner":r.get::<&str,_>("uid"),"symbol":symbol,
        "wallet":format!("margin:{symbol}"),"status":r.get::<&str,_>("status"),"policyRevision":r.get::<i64,_>("revision").to_string(),
        "markPrice":fmt(snap.mark),"markTime":r.get::<i64,_>("observed_ms"),"createdMs":r.get::<i64,_>("created_ms"),
        "quotePaid":fmt(q),"basePaid":fmt(b),"spotQuoteBefore":fmt(snap.spot[0]),"spotBaseBefore":fmt(snap.spot[1]),
        "beforeRatio":ratio(assets,debt),"afterRatio":ratio(after,debt)})
}
pub async fn support_card(
    c: &mut SqliteConnection,
    owner: &str,
    id: &str,
) -> Result<Option<Value>> {
    let row=sqlx::query("SELECT t.*,p.revision FROM margin_topups t JOIN margin_topup_policies p ON p.seq=t.policy WHERE t.uid=? AND t.id=?")
        .bind(owner).bind(id).fetch_optional(c).await?;
    Ok(row.map(|r|{
        let v=receipt(&r);
        let base=r.get::<i64,_>("base_paid")>0 && r.get::<i64,_>("quote_paid")==0;
        json!({"asset":if base{r.get::<&str,_>("symbol")}else{"USDT"},"amount":if base{&v["basePaid"]}else{&v["quotePaid"]},
            "state":v["status"],"created":r.get::<i64,_>("created_ms")/1000,"wallet":v["wallet"],"topUp":v})
    }))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct History {
    symbol: Option<String>,
    scope: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
    id: Option<String>,
}
pub async fn history(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<History>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let user = crate::auth::user(&mut tx, &h).await?;
    let platform = match q.scope.as_deref().unwrap_or("mine") {
        "mine" => false,
        "platform" => {
            user.admin()?;
            true
        }
        _ => return Err(bad("请选择记录范围")),
    };
    let symbol = q
        .symbol
        .as_deref()
        .map(Market::get)
        .transpose()?
        .map(|m| m.symbol);
    let limit = q.limit.unwrap_or(20);
    ensure(
        (1..=100).contains(&limit)
            && q.before.unwrap_or(1) > 0
            && (q.before.is_none() || q.id.is_none()),
        "翻页条件无效",
    )?;
    let filter = |b: &mut sqlx::QueryBuilder<'_, sqlx::Sqlite>| {
        if !platform {
            b.push(" AND t.uid=").push_bind(user.id.clone());
        }
        if let Some(s) = symbol {
            b.push(" AND t.symbol=").push_bind(s);
        }
    };
    if let Some(before) = q.before {
        let mut b = sqlx::QueryBuilder::new("SELECT t.seq FROM margin_topups t WHERE t.seq=");
        b.push_bind(before);
        filter(&mut b);
        ensure(
            b.build().fetch_optional(&mut *tx).await?.is_some(),
            "此翻页位置不属于当前查询",
        )?;
    }
    let mut b = sqlx::QueryBuilder::new(
        "SELECT t.*,p.revision FROM margin_topups t JOIN margin_topup_policies p ON p.seq=t.policy WHERE 1=1",
    );
    filter(&mut b);
    if let Some(id) = q.id.as_deref() {
        b.push(" AND t.id=").push_bind(id);
    }
    if let Some(before) = q.before {
        b.push(" AND t.seq<").push_bind(before);
    }
    b.push(" ORDER BY t.seq DESC LIMIT ")
        .push_bind(limit as i64 + 1);
    let rows = b.build().fetch_all(&mut *tx).await?;
    let next = (rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("seq").to_string());
    let items: Vec<_> = rows.iter().take(limit).map(receipt).collect();
    if q.id.is_some() && items.is_empty() {
        return Err(Error(StatusCode::NOT_FOUND, "没有可查看的补仓回执".into()));
    }
    Ok(Json(
        json!({"owner":if platform{None}else{Some(user.id)},"scope":if platform{"platform"}else{"mine"},"symbol":symbol,"items":items,"next":next}),
    ))
}
