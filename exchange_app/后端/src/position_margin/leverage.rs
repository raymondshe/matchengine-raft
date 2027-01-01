//! A leverage election is scoped to one side of one existing isolated lot.
//! Raising the limit does not release collateral unless requested explicitly.
use super::*;
mod audit;
pub mod batches;
pub use audit::{install, ledger};
const LEVELS: [i64; 5] = [1, 2, 3, 5, 10];
const LIFETIME: i64 = 60_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueryTerms {
    contract: String,
    target: i64,
    #[serde(default)]
    release: bool,
}

struct Plan {
    initial: i128,
    after: i64,
    trigger: Option<i64>,
    bounds: (Option<i64>, Option<i64>),
}
fn target_margin(
    mut lot: Terms,
    long: bool,
    mark: i64,
    previous: i64,
    target: i64,
    release: bool,
) -> Result<Plan> {
    ensure(
        LEVELS.contains(&target) && LEVELS.contains(&previous) && previous != target,
        "请选择不同的杠杆倍数",
    )?;
    ensure(
        !release || target > previous,
        "只有调高杠杆时可同时取回多余保证金",
    )?;
    ensure(
        lot.quantity > 0
            && mark > 0
            && lot.entry > 0
            && lot.long_margin >= 0
            && lot.short_margin >= 0
            && !lot.triggered(mark),
        "当前仓位不可调杠杆",
    )?;
    let value = lot.at(mark);
    let equity = if long {
        value.long_equity
    } else {
        value.short_equity
    };
    let initial = initial_at(lot.quantity, mark, target);
    let current = if long {
        &mut lot.long_margin
    } else {
        &mut lot.short_margin
    };
    // Equity includes unrealized PnL. Always retain the cash maintenance floor
    // even when a profitable lot could otherwise release every collateral atom.
    let required = (i128::from(*current) + initial - equity)
        .max(value.maintenance)
        .max(1);
    let required = i64::try_from(required).map_err(|_| bad("目标保证金超出账户范围"))?;
    if release {
        ensure(required < *current, "当前没有可随调杠杆取回的保证金")?;
        *current = required;
    } else {
        *current = (*current).max(required);
    }
    let after = *current;
    ensure(!lot.triggered(mark), "调整后会触及维持保证金线")?;
    let bounds = lot.bounds();
    Ok(Plan {
        initial,
        after,
        trigger: if long { bounds.0 } else { bounds.1 },
        bounds,
    })
}

struct Decision {
    previous: i64,
    target: i64,
    release: bool,
    expires: i64,
    initial: i128,
    blocked: Option<&'static str>,
    p: Proposal,
}
impl Snapshot {
    fn leverage_plan(
        &self,
        a: &App,
        uid: &str,
        target: i64,
        release: bool,
        expires: i64,
    ) -> Result<Decision> {
        if let Some(why) = self.blocker() {
            return Err(bad(why));
        }
        let previous = self
            .rule()
            .leverage
            .ok_or_else(|| bad("旧仓位缺少原始杠杆，仅支持手动调整保证金"))?;
        let at = now_ms();
        ensure(
            expires > at && expires <= at + LIFETIME,
            "本次试算已过期，请重新核对",
        )?;
        let (mark, marked_ms) = self.mark.unwrap();
        let plan = target_margin(self.terms, self.long, mark, previous, target, release)?;
        let delta = plan.after - self.margin();
        let amount = delta.abs();
        let blocked = if delta > self.free {
            Some("合约可用余额不足，请先划入 USDT")
        } else if amount > MAX_FIXED
            || self.free.checked_sub(delta).is_none()
            || self.held.checked_add(delta).is_none_or(|held| held < 0)
        {
            Some("调整超出合约钱包范围")
        } else {
            None
        };
        let direction = if delta > 0 {
            "add"
        } else if delta < 0 {
            "remove"
        } else {
            "keep"
        };
        let binding = json!([
            "position-leverage-v1",
            uid,
            self.id,
            self.symbol,
            self.side(),
            self.terms.quantity,
            self.terms.entry,
            self.terms.long_margin,
            self.terms.short_margin,
            previous,
            self.latest,
            self.leverage_revision,
            mark,
            self.free,
            self.held,
            target,
            release,
            plan.after,
            expires
        ]);
        let tag =
            hex::encode(hmac::sign(&a.market_cursor_key, binding.to_string().as_bytes()).as_ref());
        let p = Proposal {
            tag,
            direction: direction.into(),
            delta,
            amount,
            free: self.free.saturating_sub(delta),
            mark,
            marked_ms,
            after: plan.after,
            bounds: plan.bounds,
        };
        Ok(Decision {
            previous,
            target,
            release,
            expires,
            initial: plan.initial,
            blocked,
            p,
        })
    }
}
pub async fn quote(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<QueryTerms>,
) -> Result<Json<Value>> {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    u.active()?;
    let s = Snapshot::load(&mut tx, &u, &q.contract).await?;
    let decision = s.leverage_plan(&a, &u.id, q.target, q.release, now_ms() + LIFETIME)?;
    if decision.target > decision.previous {
        crate::cooling::allow(&mut tx, &u.id, "futures").await?;
    }
    let mut data = s.describe();
    let mut proposal = decision.p.describe(s.long);
    proposal["target"] = json!(decision.target);
    proposal["release"] = json!(decision.release);
    proposal["initial"] = json!(fmt_wide(decision.initial));
    proposal["expiresMs"] = json!(decision.expires);
    if let Some(why) = decision.blocked {
        proposal["quote"] = Value::Null;
        proposal["freeAfter"] = Value::Null;
        proposal["blocked"] = json!(why);
    }
    data["proposal"] = proposal;
    data["owner"] = json!(u.id);
    data["serverMs"] = json!(now_ms());
    Ok(Json(data))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Authorization {
    #[serde(rename = "kind")]
    _kind: String,
    contract: String,
    target: i64,
    release: bool,
    expires_ms: i64,
    quote: String,
}
pub async fn adjust(a: &App, c: &mut SqliteConnection, u: &User, body: &Value) -> Result<Value> {
    u.active()?;
    let q: Authorization =
        serde_json::from_value(body.clone()).map_err(|_| bad("请核对调杠杆参数"))?;
    let s = Snapshot::load(c, u, &q.contract).await?;
    let d = s.leverage_plan(a, &u.id, q.target, q.release, q.expires_ms)?;
    if d.target > d.previous {
        crate::cooling::allow(c, &u.id, "futures").await?;
    }
    if let Some(why) = d.blocked {
        return Err(bad(why));
    }
    let p = &d.p;
    ensure(p.tag == q.quote, "仓位、余额或标记价已变化，请重新试算")?;
    post(c, u, &s, &d).await
}
async fn post(c: &mut SqliteConnection, u: &User, s: &Snapshot, d: &Decision) -> Result<Value> {
    let p = &d.p;
    let reference = id();
    let (adj, movement) = if p.delta == 0 {
        (None, None)
    } else {
        let (seq, leg) = apply_margin(c, u, s, p, &reference, Origin::Leverage).await?;
        (Some(seq), Some(leg))
    };
    let mut updated = s.rules;
    updated[usize::from(!s.long)] = Rule::opening(d.target);
    store_rules(c, &s.id, updated).await?;
    let at = now_ms();
    ensure(
        at < d.expires && trade::fresh_mark(p.marked_ms),
        "试算或标记价已过期，请重新核对",
    )?;
    let row=sqlx::query("INSERT INTO position_leverage_changes(ref,quote_tag,contract_id,uid,symbol,side,previous,target,release,
              mark,marked_ms,entry,lot_quantity,peer_margin,margin_before,margin_after,free_before,free_after,trigger_before,trigger_after,
              adjustment,movement,expires_ms,created_ms) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) RETURNING *")
        .bind(&reference).bind(&p.tag).bind(&s.id).bind(&u.id).bind(&s.symbol).bind(s.side())
        .bind(d.previous).bind(d.target).bind(d.release).bind(p.mark).bind(p.marked_ms).bind(s.terms.entry).bind(s.terms.quantity)
        .bind(if s.long{s.terms.short_margin}else{s.terms.long_margin}).bind(s.margin()).bind(p.after)
        .bind(s.free).bind(p.free).bind(s.trigger(s.terms)).bind(p.own_trigger(s.long))
        .bind(adj).bind(movement).bind(d.expires).bind(at).fetch_one(&mut *c).await?;
    crate::core::audit(
        c,
        &u.id,
        "position_leverage",
        &reference,
        "调整逐仓合约杠杆",
    )
    .await?;
    Ok(describe(&row))
}
fn describe(r: &SqliteRow) -> Value {
    let before = r.get::<i64, _>("margin_before");
    let after = r.get::<i64, _>("margin_after");
    json!({"id":r.get::<&str,_>("ref"),"seq":r.get::<i64,_>("seq").to_string(),
    "owner":r.get::<&str,_>("uid"),"contract":r.get::<&str,_>("contract_id"),
    "symbol":r.get::<&str,_>("symbol"),"side":r.get::<&str,_>("side"),
    "previous":r.get::<i64,_>("previous"),"target":r.get::<i64,_>("target"),"release":r.get::<bool,_>("release"),
    "direction":if after>before{"add"}else if after==before{"keep"}else{"remove"},
    "amount":fmt((after-before).abs()),"asset":"USDT","state":"adjusted",
    "quantity":fmt(r.get("lot_quantity")),"entry":fmt(r.get("entry")),"mark":fmt(r.get("mark")),"markAt":r.get::<i64,_>("marked_ms"),
    "marginBefore":fmt(before),"marginAfter":fmt(after),"freeBefore":fmt(r.get("free_before")),"freeAfter":fmt(r.get("free_after")),
    "triggerBefore":r.get::<Option<i64>,_>("trigger_before").map(fmt),"triggerAfter":r.get::<Option<i64>,_>("trigger_after").map(fmt),
    "movement":r.get::<Option<i64>,_>("movement").map(|m|m.to_string()),"createdMs":r.get::<i64,_>("created_ms"),"created":r.get::<i64,_>("created_ms")/1000})
}
pub async fn support_card(
    c: &mut SqliteConnection,
    owner: &str,
    id: &str,
) -> Result<Option<Value>> {
    let r = sqlx::query("SELECT * FROM position_leverage_changes WHERE ref=? AND uid=?")
        .bind(id)
        .bind(owner)
        .fetch_optional(c)
        .await?;
    Ok(r.as_ref().map(|row| {
        let mut result = describe(row);
        result.as_object_mut().unwrap().remove("freeBefore");
        result.as_object_mut().unwrap().remove("freeAfter");
        result
    }))
}
pub async fn receipt(
    State(a): State<App>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let lot = text(&v, "contract", 64)?;
    let tag = text(&v, "quote", 64)?;
    let row = sqlx::query(
        "SELECT * FROM position_leverage_changes WHERE quote_tag=? AND uid=? AND contract_id=?",
    )
    .bind(tag)
    .bind(&u.id)
    .bind(lot)
    .fetch_optional(&mut *tx)
    .await?;
    Ok(Json(
        json!({"owner":u.id,"contract":lot,"item":row.as_ref().map(describe)}),
    ))
}
pub async fn history(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<HistoryQuery>,
) -> Result<Json<Value>> {
    list_changes(a, h, q, "position_leverage_changes", describe).await
}
