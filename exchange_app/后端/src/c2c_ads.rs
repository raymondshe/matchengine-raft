use crate::{core::*, merchant, p2p, sandbox};
use axum::http::StatusCode;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};
use std::collections::BTreeMap;

pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let existed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='c2c_ad_editions')",
    )
    .fetch_one(&mut *c)
    .await?;
    sqlx::raw_sql(include_str!("../c2c_ads.sql"))
        .execute(&mut *c)
        .await?;
    if !existed {
        sqlx::query("INSERT INTO c2c_ad_editions(ad,listing,owner,edition,revision,state)
            SELECT id,id,owner,1,1,CASE active WHEN 1 THEN 'online' ELSE 'closed' END FROM ads ORDER BY rowid").execute(c).await?;
    }
    Ok(())
}

#[derive(Clone, PartialEq)]
struct Offer {
    notes: crate::c2c_ad_notes::Notes,
    floating: Option<crate::c2c_floating::Price>,
    price: i64,
    min: i64,
    max: i64,
    minutes: i64,
    limits: crate::c2c_experience::Limits,
    method: String,
    payinfo: String,
    channels: Vec<(String, Option<String>)>,
    payees: BTreeMap<String, String>,
}
impl Offer {
    fn validate(&self, qty: i64, publishing: bool) -> Result<()> {
        ensure(
            matches!(self.minutes, 15 | 30 | 45 | 60),
            "付款时限可选 15、30、45 或 60 分钟",
        )?;
        p2p::fiat_amount(self.max, self.price)?;
        ensure(
            qty % 100 == 0
                && self.min % 100 == 0
                && self.max % 100 == 0
                && self.price % 1_000_000 == 0
                && self.min <= self.max
                && self.min <= qty
                && (!publishing || self.max <= qty)
                && notional(self.min, self.price)? >= 1_000_000,
            "请检查单价、可用数量与单笔限额，USDT 最多六位小数",
        )?;
        Ok(())
    }
    async fn read(
        c: &mut SqliteConnection,
        owner: &str,
        v: &Value,
        side: &str,
        test: bool,
        old: Option<&Self>,
    ) -> Result<Self> {
        let minutes = match v.get("paymentMinutes") {
            Some(n) => n.as_i64().ok_or_else(|| bad("付款时限须为整分钟"))?,
            None => old.map_or(15, |o| o.minutes),
        };
        let floating =
            crate::c2c_floating::rule(c, v, old.and_then(|o| o.floating.as_ref())).await?;
        let mut terms = Self {
            notes: crate::c2c_ad_notes::Notes::read(v, old.map(|o| &o.notes))?,
            price: match &floating {
                Some(q) => q.price()?,
                None => number(v, "price")?,
            },
            floating,
            min: number(v, "minimum")?,
            max: number(v, "maximum")?,
            minutes,
            limits: crate::c2c_experience::Limits::read(
                v.get("orderLimits"),
                old.map(|ad| ad.limits),
            )?,
            method: String::new(),
            payinfo: String::new(),
            channels: Vec::new(),
            payees: BTreeMap::new(),
        };
        if let Some(previous) = old
            && v.get("methods").is_none()
        {
            ensure(
                v.get("payMethods").is_none(),
                "更换收款账户时请一并选择广告通道",
            )?;
            terms.method = previous.method.clone();
            terms.payinfo = previous.payinfo.clone();
            terms.channels = previous.channels.clone();
            terms.payees = previous.payees.clone();
            return Ok(terms);
        }
        let structured = test || v.get("methods").is_some();
        let mut codes = if structured {
            sandbox::methods(v)?
        } else {
            crate::c2c_market::legacy_methods(text(v, "method", 50)?)
        };
        terms.method = if structured {
            codes
                .iter()
                .map(|s| sandbox::name(s))
                .collect::<Result<Vec<_>>>()?
                .join(" / ")
        } else {
            text(v, "method", 50)?.to_owned()
        };
        let receive = side == "sell" && !test;
        if let Some(methods) = v.get("payMethods") {
            let refs = methods
                .as_object()
                .ok_or_else(|| bad("请选择各通道对应的收款方式"))?;
            ensure(
                receive && structured && refs.keys().all(|k| codes.contains(&k.as_str())),
                "所选收款账户与广告通道不符",
            )?;
            for (rail, value) in refs {
                ensure(
                    v["payAccounts"].get(rail).is_none() && v.get("payment").is_none(),
                    "同一通道请选择一种收款资料",
                )?;
                let s = crate::c2c_payees::Selection::read(value)?;
                crate::c2c_payees::settlement::selected(c, owner, rail, &s.id, Some(s.revision))
                    .await?;
                terms.payees.insert(rail.clone(), s.id);
            }
        }
        if receive && !structured {
            terms.payinfo = text(v, "payment", 360)?.to_owned();
        }
        let single = codes.len() == 1;
        codes.sort_unstable();
        for code in codes {
            let details = if receive && structured && !terms.payees.contains_key(code) {
                let details = if v["payAccounts"].is_object() {
                    text(&v["payAccounts"], code, 360)?
                } else if single {
                    text(v, "payment", 360)?
                } else {
                    return Err(bad("请分别填写各通道的收款信息"));
                };
                if single {
                    terms.payinfo = details.to_owned();
                }
                Some(details.to_owned())
            } else {
                None
            };
            terms.channels.push((code.to_owned(), details));
        }
        Ok(terms)
    }
}

struct Ad {
    id: String,
    listing: String,
    owner: String,
    side: String,
    revision: i64,
    state: String,
    qty: i64,
    offer: Offer,
}
impl Ad {
    fn held(&self) -> i64 {
        if self.state == "online" && self.side == "sell" {
            self.qty
        } else {
            0
        }
    }
    fn reply(&self, action: &str, target: &str, notes_supplied: bool) -> Value {
        let mut reply = json!({"adAction":action,"target":target,"id":self.id,"listing":self.listing,"revision":self.revision,"state":self.state,"quantity":fmt(self.qty)});
        if let Some(p) = &self.offer.floating {
            p.attach(&mut reply);
            reply["price"] = json!(fmt(self.offer.price));
        }
        self.offer.limits.attach(&mut reply);
        if notes_supplied || self.offer.notes != Default::default() {
            reply["adNotesHash"] = json!(self.offer.notes.hash());
        }
        reply
    }
    async fn insert_edition(&self, c: &mut SqliteConnection) -> Result<()> {
        let online = self.state == "online";
        sqlx::query("INSERT INTO ads(id,owner,side,price,remaining,minimum,maximum,method,payinfo,active,created)
            VALUES(?,?,?,?,?,?,?,?,?,?,?)")
            .bind(&self.id).bind(&self.owner).bind(&self.side).bind(self.offer.price).bind(if online {self.qty}else{0})
            .bind(self.offer.min).bind(self.offer.max).bind(&self.offer.method).bind(&self.offer.payinfo).bind(online).bind(now())
            .execute(&mut *c).await?;
        if let Some(p) = &self.offer.floating {
            sqlx::query(
                "INSERT INTO c2c_float_ads(ad,bps,opened,applied,online) VALUES(?,?,?,?,?)",
            )
            .bind(&self.id)
            .bind(p.basis_points)
            .bind(p.as_of)
            .bind(p.as_of)
            .bind(online)
            .execute(&mut *c)
            .await?;
        }
        sqlx::query("INSERT INTO c2c_ad_notes(ad,remarks,auto_reply) VALUES(?,?,?)")
            .bind(&self.id)
            .bind(&self.offer.notes.remarks)
            .bind(&self.offer.notes.auto_reply)
            .execute(&mut *c)
            .await?;
        for (channel, details) in &self.offer.channels {
            sqlx::query("INSERT INTO c2c_ad_channels(ad,channel) VALUES(?,?)")
                .bind(&self.id)
                .bind(channel)
                .execute(&mut *c)
                .await?;
            if let Some(details) = details {
                sqlx::query("INSERT INTO c2c_ad_payment(ad,channel,details) VALUES(?,?,?)")
                    .bind(&self.id)
                    .bind(channel)
                    .bind(details)
                    .execute(&mut *c)
                    .await?;
            }
            if let Some(method) = self.offer.payees.get(channel) {
                let n=sqlx::query("INSERT INTO c2c_ad_payees(ad,channel,method) SELECT ?,channel,id FROM c2c_payees WHERE id=? AND owner=? AND channel=? AND removed_ms IS NULL")
                    .bind(&self.id).bind(method).bind(&self.owner).bind(channel).execute(&mut *c).await?.rows_affected();
                ensure(n == 1, "原收款方式已移除，请编辑广告并更换收款账户")?;
            }
        }
        sqlx::query("INSERT INTO c2c_ad_limits(ad,min_completed,max_completed) VALUES(?,?,?)")
            .bind(&self.id)
            .bind(self.offer.limits.min)
            .bind(self.offer.limits.max)
            .execute(&mut *c)
            .await?;
        sqlx::query("UPDATE c2c_ad_editions SET listing=?,edition=?,revision=?,state=?,planned=?,minutes=? WHERE ad=?")
            .bind(&self.listing).bind(self.revision).bind(self.revision).bind(&self.state)
            .bind(if online {0}else{self.qty}).bind(self.offer.minutes).bind(&self.id).execute(c).await?;
        Ok(())
    }
    async fn record(
        &self,
        c: &mut SqliteConnection,
        action: &str,
        actor: Option<&str>,
        previous: &str,
        before: i64,
    ) -> Result<()> {
        let previous_hold = if previous == "online" && self.side == "sell" {
            before
        } else {
            0
        };
        let delta = self.held() - previous_hold;
        let reference = if action == "publish" {
            self.id.clone()
        } else {
            id()
        };
        let reason = match action {
            "publish" => "U 商广告冻结",
            "pause" => "广告暂停解冻",
            "resume" => "广告恢复冻结",
            "edit" => "广告库存调整",
            "legacy" => "广告历史基准",
            _ => "广告下架解冻",
        };
        if delta != 0 {
            change(
                c,
                &self.owner,
                "funding",
                "USDT",
                (-delta, delta),
                &reference,
                reason,
            )
            .await?;
        }
        sqlx::query("INSERT INTO c2c_ad_changes(listing,revision,ad,action,actor,previous_state,state,before_qty,quantity,
            price,minimum,maximum,minutes,hold_delta,ref,at_ms) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)")
            .bind(&self.listing).bind(self.revision).bind(&self.id).bind(action).bind(actor).bind(previous).bind(&self.state)
            .bind(before).bind(self.qty).bind(self.offer.price).bind(self.offer.min).bind(self.offer.max).bind(self.offer.minutes)
            .bind(delta).bind(reference).bind(now_ms()).execute(c).await?;
        Ok(())
    }
}

fn changed() -> Error {
    Error(
        StatusCode::CONFLICT,
        "广告版本或可用数量已变化，请刷新后核对".into(),
    )
}
async fn owned(c: &mut SqliteConnection, owner: &str, ad: &str) -> Result<Ad> {
    let r = sqlx::query(
        "SELECT a.*,e.listing,e.revision,e.state,e.planned,e.minutes,l.min_completed,l.max_completed,n.remarks,n.auto_reply FROM c2c_ad_editions e
        JOIN ads a ON a.id=e.ad LEFT JOIN c2c_ad_notes n ON n.ad=e.ad LEFT JOIN c2c_ad_limits l ON l.ad=e.ad WHERE e.ad=? AND e.owner=?",
    )
    .bind(ad)
    .bind(owner)
    .fetch_optional(&mut *c)
    .await?
    .ok_or_else(|| Error(StatusCode::NOT_FOUND, "找不到此广告".into()))?;
    let state: String = r.get("state");
    if state == "retired" || state == "closed" {
        return Err(changed());
    }
    let payees = sqlx::query_as::<_, (String, String)>(
        "SELECT channel,method FROM c2c_ad_payees WHERE ad=?",
    )
    .bind(ad)
    .fetch_all(&mut *c)
    .await?
    .into_iter()
    .collect();
    let floating = crate::c2c_floating::stored(&mut *c, ad).await?;
    let channels = sqlx::query_as(
        "SELECT m.channel,p.details FROM c2c_ad_channels m LEFT JOIN c2c_ad_payment p
        ON p.ad=m.ad AND p.channel=m.channel WHERE m.ad=? ORDER BY m.channel",
    )
    .bind(ad)
    .fetch_all(c)
    .await?;
    Ok(Ad {
        id: ad.into(),
        listing: r.get("listing"),
        owner: owner.into(),
        side: r.get("side"),
        revision: r.get("revision"),
        qty: if state == "paused" {
            r.get("planned")
        } else {
            r.get("remaining")
        },
        state,
        offer: Offer {
            notes: crate::c2c_ad_notes::Notes::from_row(&r),
            floating,
            price: r.get("price"),
            min: r.get("minimum"),
            max: r.get("maximum"),
            minutes: r.get("minutes"),
            limits: crate::c2c_experience::Limits::from_row(&r),
            method: r.get("method"),
            payinfo: r.get("payinfo"),
            channels,
            payees,
        },
    })
}
pub async fn post(c: &mut SqliteConnection, u: &User, v: &Value, test: bool) -> Result<Value> {
    u.active()?;
    merchant::ensure_bonded(c, &u.id).await?;
    let side = choice(v, "side", &["sell", "buy"])?;
    let state = if v.get("status").is_some() {
        choice(v, "status", &["online", "paused"])?
    } else {
        "online"
    };
    if state == "online" {
        crate::c2c_business::allow(c, &u.id).await?;
    }
    let qty = number(v, "quantity")?;
    let offer = Offer::read(c, &u.id, v, side, test, None).await?;
    offer.validate(qty, true)?;
    let key = id();
    let ad = Ad {
        id: key.clone(),
        listing: key,
        owner: u.id.clone(),
        side: side.into(),
        revision: 1,
        state: state.into(),
        qty,
        offer,
    };
    ad.insert_edition(c).await?;
    ad.record(c, "publish", Some(&u.id), "new", 0).await?;
    Ok(ad.reply("publish", "", crate::c2c_ad_notes::Notes::supplied(v)))
}
async fn amend(
    c: &mut SqliteConnection,
    mut ad: Ad,
    action: &str,
    actor: Option<&str>,
    updated: Option<(Offer, i64)>,
    notes_supplied: bool,
) -> Result<Value> {
    let target = ad.id.clone();
    let previous = ad.state.clone();
    let before = ad.qty;
    // Imported records have no publish-time evidence. Snapshot their observable terms at first management.
    if ad.revision == 1 {
        let known: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM c2c_ad_changes WHERE listing=? AND revision=1)",
        )
        .bind(&ad.listing)
        .fetch_one(&mut *c)
        .await?;
        if !known {
            ad.record(c, "legacy", None, &previous, before).await?;
        }
    }
    let was_floating = ad.offer.floating.is_some();
    if let Some((offer, qty)) = updated {
        ad.offer = offer;
        ad.qty = qty;
    }
    ad.revision += 1;
    if action == "edit" || action == "resume" {
        if action == "resume" {
            ad.state = "online".into();
        }
        sqlx::query("UPDATE c2c_ad_editions SET state='retired',planned=0 WHERE ad=?")
            .bind(&ad.id)
            .execute(&mut *c)
            .await?;
        sqlx::query("UPDATE ads SET active=0,remaining=0 WHERE id=?")
            .bind(&ad.id)
            .execute(&mut *c)
            .await?;
        ad.id = id();
        ad.insert_edition(c).await?;
        if was_floating && ad.offer.floating.is_none() {
            sqlx::query("INSERT INTO c2c_float_fixed_editions VALUES(?)")
                .bind(&ad.id)
                .execute(&mut *c)
                .await?;
        }
    } else {
        let paused = action == "pause";
        ad.state = if paused { "paused" } else { "closed" }.into();
        if !paused {
            ad.qty = 0;
        }
        sqlx::query("UPDATE ads SET active=0,remaining=0 WHERE id=?")
            .bind(&ad.id)
            .execute(&mut *c)
            .await?;
        sqlx::query("UPDATE c2c_ad_editions SET revision=?,state=?,planned=? WHERE ad=?")
            .bind(ad.revision)
            .bind(&ad.state)
            .bind(ad.qty)
            .bind(&ad.id)
            .execute(&mut *c)
            .await?;
    }
    ad.record(c, action, actor, &previous, before).await?;
    Ok(ad.reply(action, &target, notes_supplied))
}
pub async fn manage(c: &mut SqliteConnection, u: &User, v: &Value, test: bool) -> Result<Value> {
    u.active()?;
    ensure(u.role == "customer", "请使用商家账户")?;
    ensure(
        !crate::c2c_ad_cleanup::pending(c, &u.id).await?,
        "广告下架清算进行中",
    )?;
    let action = choice(v, "action", &["edit", "pause", "resume", "close"])?;
    ensure(
        action == "edit" || !crate::c2c_ad_notes::Notes::supplied(v),
        "更改交易条款或自动回复请编辑广告",
    )?;
    let ad = owned(c, &u.id, text(v, "id", 64)?).await?;
    let expected = text(v, "expectedQuantity", 32)?;
    let expected = if expected == "0" { 0 } else { fixed(expected)? };
    if v["revision"].as_i64() != Some(ad.revision) || expected != ad.qty {
        return Err(changed());
    }
    if action == "resume" || (action == "edit" && ad.state == "online") {
        crate::c2c_business::allow(c, &u.id).await?;
    }
    let updated = match action {
        "edit" => {
            merchant::ensure_bonded(c, &u.id).await?;
            if let Some(side) = v.get("side") {
                ensure(side == ad.side.as_str(), "买卖方向须与原广告一致")?;
            }
            let qty = number(v, "quantity")?;
            let terms = Offer::read(c, &u.id, v, &ad.side, test, Some(&ad.offer)).await?;
            terms.validate(qty, false)?;
            let mut previous = ad.offer.clone();
            if terms.floating.is_some()
                && terms.floating.as_ref().map(|q| q.basis_points)
                    == previous.floating.as_ref().map(|q| q.basis_points)
            {
                previous.price = terms.price;
                previous.floating = terms.floating.clone();
            }
            ensure(terms != previous || qty != ad.qty, "广告条款没有变化")?;
            Some((terms, qty))
        }
        "resume" => {
            ensure(ad.state == "paused", "只有暂停广告可重新上线")?;
            merchant::ensure_bonded(c, &u.id).await?;
            if let Some(old) = &ad.offer.floating {
                let q = crate::c2c_floating::rule(c, v, Some(old))
                    .await?
                    .ok_or_else(crate::c2c_floating::changed)?;
                ensure(old.basis_points == q.basis_points, "上线时须沿用原浮动比例")?;
                let mut offer = ad.offer.clone();
                offer.price = q.price()?;
                offer.floating = Some(q);
                offer.validate(ad.qty, false)?;
                Some((offer, ad.qty))
            } else {
                ensure(v.get("pricing").is_none(), "更换定价方式请先编辑广告")?;
                ad.offer.validate(ad.qty, false)?;
                None
            }
        }
        "pause" => {
            ensure(ad.state == "online", "广告当前未上线")?;
            None
        }
        _ => None,
    };
    amend(
        c,
        ad,
        action,
        Some(&u.id),
        updated,
        crate::c2c_ad_notes::Notes::supplied(v),
    )
    .await
}
pub async fn shop_pause(c: &mut SqliteConnection, owner: &str, id: &str, event: i64) -> Result<()> {
    let ad = owned(c, owner, id).await?;
    ensure(ad.state == "online", "广告已下架")?;
    let revision = ad.revision + 1;
    let listing = ad.listing.clone();
    amend(c, ad, "pause", Some(owner), None, false).await?;
    sqlx::query("INSERT INTO c2c_shop_pauses(listing,revision,event) VALUES(?,?,?)")
        .bind(listing)
        .bind(revision)
        .bind(event)
        .execute(c)
        .await?;
    Ok(())
}
pub async fn close(
    c: &mut SqliteConnection,
    owner: &str,
    ad: &str,
    actor: Option<&str>,
    action: &str,
) -> Result<()> {
    ensure(
        !crate::c2c_ad_cleanup::pending(c, owner).await?,
        "广告下架清算进行中",
    )?;
    let ad = owned(c, owner, ad).await?;
    amend(c, ad, action, actor, None, false).await?;
    Ok(())
}
