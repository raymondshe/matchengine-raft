use crate::{auth, chain, core::*, margin, merchant, p2p, support, trade};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::HeaderMap,
};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};
use std::collections::HashMap;
type Reply = Result<Json<Value>>;
pub async fn server_time() -> Json<Value> {
    Json(json!({ "serverTime": now_ms() }))
}
pub async fn health(State(a): State<App>) -> Reply {
    sqlx::query("SELECT 1").execute(&a.db).await?;
    let mut status = json!({"status":"ok","mode":a.environment(),"time":now(),"service":"exchange",
            "deviceSignatureRequired":a.device_signature_required});
    status["perpetualSource"] = json!(trade::references::Feed::perpetual(&a).source());
    if let Some(scope) = &a.test_login_scope {
        status["testLoginScope"] = json!(scope);
    }
    Ok(Json(status))
}
pub async fn market(State(a): State<App>, Query(q): Query<HashMap<String, String>>) -> Reply {
    let sym = q.get("symbol").map(String::as_str).unwrap_or("ETH");
    let venue = q.get("venue").map(String::as_str).unwrap_or("spot");
    ensure(
        BASES.contains(&sym) && ["spot", "perp"].contains(&venue),
        "市场不存在",
    )?;
    let mut c = a.db.begin().await?;
    let binds = [venue, sym];
    let mut depth = json!({});
    for side in ["buy", "sell"] {
        let levels = crate::depth::levels(&mut c, venue, sym, side, 20).await?;
        depth[side] = json!(
            levels
                .into_iter()
                .map(|[price, quantity]| json!({ "price":price, "quantity":quantity }))
                .collect::<Vec<_>>()
        );
    }
    let fills=list(&mut c,"SELECT seq,price,quantity,created,created*1000+subsecond_ms AS executedAtMs FROM fills WHERE venue=? AND symbol=? ORDER BY seq DESC LIMIT 30",&binds).await?;
    let settlement = if venue == "perp" {
        trade::clearing::status(&mut c, sym, None).await?
    } else {
        None
    };
    let gate = if venue == "perp" {
        trade::clearing::admission(&mut c, sym).await?
    } else {
        None
    };
    use trade::references::{self, Feed};
    let (feed, mark, index) = if venue == "perp" {
        let quote = references::perp(&mut c, sym).await?;
        (
            Feed::perpetual(&a),
            quote.map(|(p, t, _)| (p, t)),
            quote.map(|(_, t, p)| (p, t)),
        )
    } else {
        (Feed::Spot, references::spot(&mut c, sym).await?, None)
    };
    let reference = |(price, at): (i64, i64)| {
        json!({"price":fmt(price),"at":at/1000,"atMs":at,
        "fresh":trade::fresh_mark(at),"source":feed.source(),"validUntilMs":at.saturating_add(90_000)})
    };
    let fees = trade::commissions::current(&mut c, venue, sym).await?;
    let limit_scope = match (venue, q.get("wallet").map(String::as_str)) {
        ("perp", None | Some("futures")) => "futures",
        ("spot", None | Some("spot")) => "spot",
        ("spot", Some("margin")) => "margin",
        ("spot", Some(w)) if crate::margin::Market::wallet(w).is_some_and(|m| m.symbol == sym) => {
            "margin"
        }
        _ => return Err(bad("交易账户与市场不符")),
    };
    let order_limits = crate::order_limits::current(&mut c, limit_scope, sym).await?;
    let conditional_rule = if venue == "perp" {
        Some(crate::perp_conditions::rule(&mut c, sym).await?)
    } else {
        None
    };
    c.commit().await?;
    let mut rules = json!({"feeSchedule":fees.json(),"priceTick":"0.01","quantityStep":fmt(trade::quantity_step(venue,sym)),"minNotional":"5",
        "defaultSelfTradePreventionMode":trade::prevention::MAKER,"allowedSelfTradePreventionModes":trade::prevention::allowed(venue)});
    if venue == "perp" {
        rules["entryExits"] = json!(true);
        if let Some((rev, bps)) = conditional_rule {
            rules["exitPriceProtection"] = crate::position_exits::spread::rule_json((rev, bps));
            rules["conditionalOpen"] = json!({"protectionBps":bps,"ruleRevision":rev.to_string(),"maxPending":crate::perp_conditions::ACCOUNT_LIMIT});
        }
    }
    if venue == "spot" {
        rules["orderLists"] = json!(true);
        rules["amendAllowed"] = json!(true);
        rules["opoAllowed"] = json!(limit_scope == "spot");
        rules["opocoAllowed"] = rules["opoAllowed"].clone();
        rules["quoteOrderQtyMarketAllowed"] = json!(true);
        rules["icebergAllowed"] = json!(true);
        rules["icebergParts"] = json!(trade::iceberg::LIMIT);
        rules["pegInstructionsAllowed"] = json!(true);
        rules["trailingDeltaFilter"] = crate::spot_conditions::trailing::filter();
        rules["conditionalPegAllowed"] = json!(true);
        rules["maxPegOffset"] = json!(trade::spot_peg::MAX_OFFSET);
    }
    rules["balanceSizing"] = json!(true);
    rules["drawingOrderOrigins"] = json!(true);
    rules["openOrderLimits"] = order_limits.json(limit_scope, sym);
    if venue == "perp" {
        rules["priceMatchModes"] = json!(trade::price_match::MODES);
    }
    rules["goodTillDate"] = json!({"minLeadMs":trade::deadlines::MIN_LEAD_MS,"upperBoundMs":trade::deadlines::MAX_DATE_MS,"precisionMs":1000});
    Ok(Json(
        json!({"book":depth,"fills":fills,"riskSettlement":settlement,"riskAdmission":gate,"serverTime":now_ms(),"mark":mark.map(reference),"index":index.map(reference),"referenceFeed":a.reference_status.json(feed,sym),"symbols":BASES,"rules":rules}),
    ))
}
pub async fn ads(State(a): State<App>) -> Reply {
    let mut c = a.db.acquire().await?;
    let mut ads = list(&mut c, p2p::PUBLIC_ADS, &[]).await?;
    for ad in &mut ads {
        crate::c2c_experience::Limits::format_ad(ad);
        if let Some(fields) = ad.as_object_mut() {
            if fields.get("remarks").is_some_and(Value::is_null) {
                fields.remove("remarks");
            }
            let codes = fields.remove("method_codes").unwrap_or(Value::Null);
            let (methods, label) = crate::c2c_market::public_methods(codes.as_str());
            fields.insert("methods".into(), json!(methods));
            fields.insert("method".into(), json!(label));
        }
    }
    Ok(Json(json!(ads)))
}
async fn p2p_account(c: &mut SqliteConnection, u: &User, app: &App, paged: bool) -> Result<Value> {
    let uid = u.id.as_str();
    let (myads, p2p) = if paged {
        (Vec::new(), Vec::new())
    } else {
        let mut myads=list(c,"SELECT a.id,a.side,a.price,a.remaining,a.minimum,a.maximum,a.active,a.method,a.created,e.listing,e.revision,e.state AS status,e.minutes AS paymentMinutes,l.min_completed,l.max_completed,
        CASE e.state WHEN 'paused' THEN e.planned ELSE a.remaining END AS quantity
        FROM c2c_ad_editions e JOIN ads a ON a.id=e.ad LEFT JOIN c2c_ad_limits l ON l.ad=a.id WHERE e.owner=? AND e.state<>'retired'
        AND (e.state IN ('online','paused') OR e.seq IN (SELECT seq FROM c2c_ad_editions WHERE owner=? AND state='closed' ORDER BY seq DESC LIMIT 200)) ORDER BY e.seq DESC",&[uid,uid]).await?;
        myads
            .iter_mut()
            .for_each(crate::c2c_experience::Limits::format_ad);
        let my_orders = format!(
            "{} WHERE (o.buyer=? OR o.seller=?) AND (o.state IN ('pending','paid','disputed') OR o.rowid IN (SELECT rowid FROM p2p_orders WHERE buyer=? OR seller=? ORDER BY rowid DESC LIMIT 200)) ORDER BY o.rowid DESC",
            crate::c2c_orders::ORDER_ROWS
        );
        let mut p2p = list(c, &my_orders, &[uid, uid, uid, uid]).await?;
        p2p.iter_mut()
            .for_each(crate::c2c_market::redact_order_method);
        (myads, p2p)
    };
    let sandbox = if app.sandbox {
        crate::sandbox::profile(c, uid).await?
    } else {
        Value::Null
    };
    let mut bond = merchant::summary(c, uid).await?;
    bond["refundHoldSeconds"] = json!(app.merchant_refund_hold_secs);
    Ok(
        json!({"user":{"id":uid,"merchant":u.merchant,"frozen":u.frozen},"authenticatorEnabled":auth::authenticator::enabled(c,uid).await?,"ads":myads,"p2p":p2p,"sandbox":sandbox,"bond":bond,"restorationHoldUntil":auth::protection::outbound_until(c,uid).await?,
        "takerSlotRevision":crate::c2c_activity::revision(c,uid).await?.to_string(),"takerSlots":crate::c2c_taker_slots::usage(c,uid).await?,"releaseAttention":crate::c2c_release_wait::attention(c,uid).await?,"cancellation":crate::c2c_cancellations::account(c,uid).await?,"appealAttention":crate::c2c_appeals::attention(c,uid).await?}),
    )
}
fn paged_c2c(q: &HashMap<String, String>) -> Result<bool> {
    match q.get("c2c").map(String::as_str) {
        None | Some("full") => Ok(false),
        Some("paged") => Ok(true),
        _ => Err(bad("C2C 列表读取方式无效")),
    }
}
pub async fn p2p_me(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Reply {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let account = p2p_account(&mut tx, &u, &a, paged_c2c(&q)?).await?;
    tx.commit().await?;
    Ok(Json(account))
}
pub async fn me(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Reply {
    let paged = match q.get("positions").map(String::as_str) {
        None | Some("full") => false,
        Some("paged") => true,
        _ => return Err(bad("仓位读取方式无效")),
    };
    let mut tx = a.db.begin().await?;
    let c = &mut *tx;
    let u = auth::user(c, &h).await?;
    let uid = u.id.as_str();
    let profile = row(sqlx::query(
        "SELECT id,login,nick,role,frozen,banned,merchant,created FROM users WHERE id=?",
    )
    .bind(uid)
    .fetch_one(&mut *c)
    .await?);
    let wallets = list(
        c,
        "SELECT wallet,asset,free,held FROM wallets WHERE uid=? ORDER BY wallet,asset",
        &[uid],
    )
    .await?;
    let moves = list(
        c,
        "SELECT *,CAST(seq AS TEXT) AS stream_seq FROM movements WHERE uid=? ORDER BY seq DESC LIMIT 100",
        &[uid],
    )
    .await?;
    let mut orders = list(c, include_str!("order_records/private_orders.sql"), &[uid]).await?;
    crate::order_records::format_deadlines(&mut orders);
    let chart_versions = list(c,"SELECT wallet,symbol,CAST(revision AS TEXT) revision FROM account_chart_versions WHERE uid=?",&[uid]).await?;
    let (lots, positions) = if paged {
        (
            Vec::new(),
            Some(crate::position_pages::summary(&a, c, uid, &chart_versions).await?),
        )
    } else {
        let contracts=sqlx::query(&format!("SELECT {} FROM contracts c WHERE (c.buyer=? OR c.seller=?) AND (c.state='open' OR c.rowid IN (SELECT rowid FROM contracts WHERE buyer=? OR seller=? ORDER BY rowid DESC LIMIT 150)) ORDER BY (c.state='open') DESC,c.rowid DESC",crate::position_pages::FIELDS))
        .bind(uid).bind(uid).bind(now_ms()).bind(uid).bind(uid).bind(uid).bind(uid).fetch_all(&mut *c).await?;
        let prices = if contracts
            .iter()
            .any(|r| r.get::<&str, _>("state") == "open")
        {
            crate::position_pages::prices(c).await?
        } else {
            [None; 4]
        };
        let lots = contracts
            .into_iter()
            .map(|r| {
                let mark = if r.get::<&str, _>("state") == "open" {
                    crate::position_pages::mark(&prices, r.get("symbol"))
                } else {
                    None
                };
                crate::position_pages::describe(r, uid, mark)
            })
            .collect();
        (lots, None)
    };
    let p2p_data = p2p_account(c, &u, &a, paged_c2c(&q)?).await?;
    let addresses = list(
        c,
        "SELECT network,address FROM addresses WHERE uid=?",
        &[uid],
    )
    .await?;
    let deposits=list(c,"SELECT network,txid,idx,asset,amount,height,created FROM deposits WHERE uid=? ORDER BY rowid DESC LIMIT 100",&[uid]).await?;
    let deposit_restrictions = list(
        c,
        "SELECT CASE WHEN network='BTC-PAYOUT' THEN 'BTC' WHEN network GLOB 'TRC20-HISTORY:*' THEN 'TRC20' ELSE network END AS network,MIN(height) AS height FROM native_account_holds WHERE uid=? GROUP BY 1 ORDER BY 1",
        &[uid],
    )
    .await?;
    let network_holds = crate::native_deposits::holds(c).await?;
    let margin_accounts = margin::accounts(c, uid).await?;
    let margin_account = &margin_accounts["ETH"];
    let quote = &margin_account["assets"]["USDT"];
    let inbox_paged = match q.get("inbox").map(String::as_str) {
        Some("paged") => true,
        None => false,
        _ => return Err(bad("会话列表模式无效")),
    };
    let threads = if inbox_paged {
        Vec::new()
    } else {
        support::threads(c, &u, None).await?
    };
    let support_unread = support::has_unread(c, &u).await?;
    let margin_unread = margin::calls::unread(c, &u.id).await?;
    let guard_unread = crate::position_margin::guard::unread(c, &u.id).await?;
    let alert_unread = crate::price_alerts::has_unread(c, uid).await?;
    let appeal_attention = p2p_data["appealAttention"].clone();
    let account_feed = if q.get("tradingStream").is_some_and(|v| v == "1") {
        Some(
            crate::account_stream::snapshot(
                c,
                uid,
                q.get("c2cStream").is_some_and(|v| v == "1"),
                q.get("riskStream").is_some_and(|v| v == "1"),
                u.role == "customer" && q.get("noticeStream").is_some_and(|v| v == "1"),
            )
            .await?,
        )
    } else {
        None
    };
    let cooling = crate::cooling::status(c, uid).await?;
    let xlan_setting = trade::commissions::xlan::preference(c, uid).await?;
    let bnb_setting = trade::commissions::bnb::preference(c, uid).await?;
    tx.commit().await?;
    let mut data = json!({"user":profile,"authenticatorEnabled":p2p_data["authenticatorEnabled"],"environment":a.environment(),"sandbox":p2p_data["sandbox"],"bond":p2p_data["bond"],"takerSlots":p2p_data["takerSlots"],"takerSlotRevision":p2p_data["takerSlotRevision"],"wallets":wallets,"movements":moves,"orders":orders,"chartVersions":chart_versions,"alertUnread":alert_unread,"marginCallUnread":margin_unread,"positionGuardUnread":guard_unread,"appealAttention":appeal_attention,"releaseAttention":p2p_data["releaseAttention"],"cancellation":p2p_data["cancellation"],"contracts":lots,"positionSummary":positions,"ads":p2p_data["ads"],"p2p":p2p_data["p2p"],"restorationHoldUntil":p2p_data["restorationHoldUntil"],"deposits":deposits,"addresses":addresses,"debt":quote["owed"],"pool":quote["pool"],"marginAccount":margin_account,"marginAccounts":margin_accounts,"threads":threads,"supportUnread":support_unread,"networks":crate::native_nodes::capabilities(&a),"networkHolds":network_holds,"depositRestrictions":deposit_restrictions});
    data["cooling"] = cooling;
    data["xlanPreference"] = xlan_setting;
    data["bnbFeePreference"] = bnb_setting;
    if let Some(feed) = account_feed {
        data["accountStream"] = feed;
    }
    Ok(Json(data))
}
pub async fn threads(
    State(a): State<App>,
    h: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Reply {
    let mut c = a.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    Ok(Json(json!(
        support::threads(&mut c, &u, q.get("include").map(String::as_str)).await?
    )))
}
pub async fn messages(
    State(a): State<App>,
    Path(t): Path<String>,
    Query(q): Query<HashMap<String, i64>>,
    h: HeaderMap,
) -> Reply {
    let mut c = a.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    let room = support::access(&mut c, &u, &t).await?;
    if !room.visible(&u) {
        return Ok(Json(
            json!({"messages":[],"ticket":t,"owner":u.id,"state":room.state,"agent":room.agent,"agentName":room.agent_name,"dispute":null,"caseReceipt":null,"needsClaim":true}),
        ));
    }
    let base = "SELECT m.seq,CAST(m.seq AS TEXT) cursor,m.sender,m.body,m.created,u.nick,u.role FROM messages m JOIN users u ON m.sender=u.id WHERE ticket=?";
    let (sql, n, rev) = if let Some(n) = q.get("after") {
        (
            format!("{base} AND m.seq>CAST(? AS INTEGER) ORDER BY m.seq LIMIT 100"),
            *n,
            false,
        )
    } else {
        (
            format!("{base} AND m.seq<CAST(? AS INTEGER) ORDER BY m.seq DESC LIMIT 100"),
            *q.get("before").unwrap_or(&i64::MAX),
            true,
        )
    };
    let mut rows = list(&mut c, &sql, &[&t, &n.to_string()]).await?;
    if rev {
        rows.reverse()
    }
    support::photos::attach(&mut c, &t, &mut rows).await?;
    let dispute = merchant::case_details(&mut c, &t).await?;
    let case = support::receipts::for_ticket(&mut c, &t, &room.owner).await?;
    let (customer, staff) = support::sightings(&mut c, &t).await?;
    let (seen, peer) = if u.id == room.owner {
        (customer, staff)
    } else {
        (staff, customer)
    };
    let mut result = json!({"messages":rows,"ticket":t,"owner":u.id,"state":room.state,"agent":room.agent,"agentName":room.agent_name,"dispute":dispute,"caseReceipt":case,
        "needsClaim":false,"seenThrough":seen.to_string(),"peerReadThrough":peer.to_string()});
    if let Some(protection) = auth::protection::help::context(&mut c, &t).await? {
        result["protection"] = protection;
    }
    if let Some(quality) = support::quality::context(&mut c, &u, &t, &room).await? {
        result["serviceQuality"] = quality;
    }
    Ok(Json(result))
}
pub(crate) async fn restrict_account(
    c: &mut SqliteConnection,
    target: &str,
    actor: Option<&str>,
) -> Result<()> {
    crate::convert::restrict(c, target).await?;
    crate::c2c_reviews::restrict(c, target, actor).await?;
    trade::clear_user(c, target, None).await?;
    crate::c2c_ad_cleanup::restrict(c, target, actor).await?;
    Ok(())
}
async fn update_user(c: &mut SqliteConnection, u: &User, v: &Value, kind: &str) -> Result<Value> {
    u.admin()?;
    let target = text(v, "target", 64)?;
    let reason = text(v, "reason", 500)?;
    let role: String = sqlx::query_scalar("SELECT role FROM users WHERE id=?")
        .bind(target)
        .fetch_one(&mut *c)
        .await?;
    ensure(
        target != POOL && target != u.id && role == "customer",
        "此处仅管理客户账户",
    )?;
    if kind == "merchant_review" {
        merchant::review(c, u, target, v).await?;
    } else {
        let field = choice(v, "field", &["frozen", "banned"])?;
        let on = v["value"].as_bool().ok_or_else(|| bad("状态字段无效"))?;
        if field == "frozen" {
            let guarded: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM native_guarded_accounts WHERE uid=?)",
            )
            .bind(target)
            .fetch_one(&mut *c)
            .await?;
            if guarded {
                ensure(on, "充值区块仍在复核，暂不能解除资金冻结")?;
                sqlx::query("UPDATE native_guarded_accounts SET manual_frozen=1 WHERE uid=?")
                    .bind(target)
                    .execute(&mut *c)
                    .await?;
            }
        }
        let effective = if field == "banned" {
            let protection=sqlx::query("UPDATE account_protection_cases SET manual_ban=? WHERE uid=? AND restored_ms IS NULL")
                .bind(on).bind(target).execute(&mut *c).await?;
            on || protection.rows_affected() > 0
        } else {
            on
        };
        sqlx::query(&format!("UPDATE users SET {field}=? WHERE id=?"))
            .bind(effective)
            .bind(target)
            .execute(&mut *c)
            .await?;
        if on && field == "banned" {
            sqlx::query(
                "UPDATE account_devices SET session_hash=NULL,generation=generation+1 WHERE uid=?",
            )
            .bind(target)
            .execute(&mut *c)
            .await?;
            sqlx::query("DELETE FROM sessions WHERE uid=?")
                .bind(target)
                .execute(&mut *c)
                .await?;
        }
        if on {
            restrict_account(c, target, Some(&u.id)).await?;
        }
        audit(c, &u.id, &format!("{field}={on}"), target, reason).await?;
        return Ok(json!({"ok":true}));
    }
    audit(
        c,
        &u.id,
        &format!("{kind}:{}", v["decision"]),
        target,
        reason,
    )
    .await?;
    Ok(json!({"ok":true}))
}
pub(super) fn command_nonce(h: &HeaderMap) -> Result<&str> {
    let nonce = h
        .get("Idempotency-Key")
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    ensure(
        (12..=96).contains(&nonce.len())
            && nonce
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_:.".contains(&b)),
        "缺少有效的操作编号",
    )?;
    Ok(nonce)
}
pub(crate) fn stored_result(old: &str, body: &str, signature: &str) -> Result<Value> {
    if old.strip_prefix("perp-reduce-abandoned/") == Some(signature) {
        return Err(Error(
            axum::http::StatusCode::CONFLICT,
            "本次同向减仓申请已作废，请重新试算".into(),
        ));
    }
    if old.strip_prefix("invite-abandoned/") == Some(signature) {
        return Err(Error(
            axum::http::StatusCode::CONFLICT,
            "原邀请申请已作废".into(),
        ));
    }
    if old.strip_prefix("pnl-target-abandoned/") == Some(signature) {
        return Err(Error(
            axum::http::StatusCode::CONFLICT,
            "本次盈亏全平申请已作废，请重新核对".into(),
        ));
    }
    if old.strip_prefix("scaled-abandoned/") == Some(signature) {
        return Err(Error(
            axum::http::StatusCode::CONFLICT,
            "本次分批委托申请已作废，请重新核对".into(),
        ));
    }
    if old.strip_prefix("funding-cover-abandoned/") == Some(signature) {
        return Err(Error(
            axum::http::StatusCode::CONFLICT,
            "本次资金费补足操作已作废，请重新核对".into(),
        ));
    }
    if old.strip_prefix("disconnect-abandoned/") == Some(signature) {
        return Err(Error(
            axum::http::StatusCode::CONFLICT,
            "本次断线保护申请已作废，请重新核对".into(),
        ));
    }
    if old.strip_prefix("grid-abandoned/") == Some(signature) {
        return Err(Error(
            axum::http::StatusCode::CONFLICT,
            "该网格请求已作废，请重新核对".into(),
        ));
    }
    if old.strip_prefix("twap-abandoned/") == Some(signature) {
        return Err(Error(
            axum::http::StatusCode::CONFLICT,
            "本次分时委托申请已结束，请重新核对".into(),
        ));
    }
    if old.strip_prefix("cooling-abandoned/") == Some(signature) {
        return Err(Error(
            axum::http::StatusCode::CONFLICT,
            "本次冷静期申请已结束，请重新核对".into(),
        ));
    }
    if old.strip_prefix("exit-ladder-abandoned/") == Some(signature) {
        return Err(Error(
            axum::http::StatusCode::CONFLICT,
            "本次分档保护申请已终止，请重新核对".into(),
        ));
    }
    if old.strip_prefix("margin-repay-abandoned/") == Some(signature) {
        return Err(Error(
            axum::http::StatusCode::CONFLICT,
            "本次多账户还款已终止，请重新试算".into(),
        ));
    }
    if old.strip_prefix("margin-exit-abandoned/") == Some(signature) {
        return Err(Error(
            axum::http::StatusCode::CONFLICT,
            "本次逐仓结算申请已结束，请重新试算".into(),
        ));
    }
    if old.strip_prefix("launch-abandoned/") == Some(signature) {
        return Err(Error(
            axum::http::StatusCode::CONFLICT,
            "本次奖励池申请已作废，请重新核对".into(),
        ));
    }
    if old.strip_prefix("drop-abandoned/") == Some(signature) {
        return Err(Error(
            axum::http::StatusCode::CONFLICT,
            "本次空投请求已结束，请重新试算".into(),
        ));
    }
    if old.strip_prefix("earn-abandoned/") == Some(signature) {
        return Err(Error(
            axum::http::StatusCode::CONFLICT,
            "本次活期请求已结束，请重新核对".into(),
        ));
    }
    if old.strip_prefix("convert-abandoned/") == Some(signature) {
        return Err(Error(
            axum::http::StatusCode::CONFLICT,
            "本次闪兑请求已结束，请重新核对".into(),
        ));
    }
    if old.strip_prefix("order-abandoned/") == Some(signature) {
        return Err(Error(
            axum::http::StatusCode::CONFLICT,
            "本次委托请求已结束，可重新核对后提交".into(),
        ));
    }
    ensure(old == signature, "操作编号已用于不同请求")?;
    serde_json::from_str(body).map_err(|_| bad("结果读取失败"))
}
pub(crate) async fn committed(
    c: &mut SqliteConnection,
    uid: &str,
    nonce: &str,
    signature: &str,
) -> Result<Option<Value>> {
    let record = sqlx::query_as::<_, (String, String)>(
        "SELECT fingerprint,result FROM commands WHERE uid=? AND nonce=?",
    )
    .bind(uid)
    .bind(nonce)
    .fetch_optional(c)
    .await?;
    record
        .map(|(old, body)| stored_result(&old, &body, signature))
        .transpose()
}
pub async fn command(
    State(a): State<App>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> axum::response::Response {
    use crate::trading_queue::{self, Entry};
    use axum::response::IntoResponse;
    let ticket = if let Some(lane) = trading_queue::lane(&v) {
        match trading_queue::enter(&a, &h, &v, lane).await {
            Ok(Entry::Stored(value)) => return Json(value).into_response(),
            Ok(Entry::Busy(e)) => return e.into_response(),
            Err(e) => return e.into_response(),
            Ok(Entry::Granted(t)) => Some(t),
        }
    } else {
        None
    };
    let result = execute(&a, &h, v, ticket.as_ref()).await;
    if let (Some(t), Err(error)) = (&ticket, &result) {
        t.failed(error);
    }
    result.into_response()
}

async fn finish_command(
    a: &App,
    h: &HeaderMap,
    uid: &str,
    kind: &str,
    body: &Value,
    receipt: Value,
) -> Reply {
    if kind == "merchant_exit" {
        return Ok(Json(
            crate::merchant_exits::response(a, h, uid, body, receipt).await?,
        ));
    }
    if kind == "user_control" && body["value"] == true {
        crate::c2c_ad_cleanup::finish(a, text(body, "target", 64)?).await?;
    }
    Ok(Json(receipt))
}
async fn execute(
    a: &App,
    h: &HeaderMap,
    mut v: Value,
    ticket: Option<&crate::trading_queue::Ticket>,
) -> Reply {
    let nonce = command_nonce(h)?;
    // Proof is transient. Retries authenticate the original financial intent without
    // storing mail/OTP codes in a fingerprint or requiring a second authorization.
    let verification = if matches!(
        v["kind"].as_str(),
        Some("launch_publish" | "launch_pause" | "launch_resume")
    ) || v["kind"] == "xlan_drop_publish"
        || v["kind"] == "set_vip_program"
        || v["kind"] == "set_invite_program"
        || v["kind"] == "c2c_fast_settle"
        || v["kind"] == "c2c_payee"
        || (v["kind"] == "p2p_step" && v["step"] == "release")
    {
        v.as_object_mut().and_then(|o| o.remove("verification"))
    } else {
        None
    };
    let signature =
        ticket.map_or_else(|| digest(v.to_string().as_bytes()), |t| t.signature.clone());
    let raw = trade::iceberg::command_kind(&v, trade::balance_size::order_kind(&v)?)?;
    let kind = trade::spot_peg::command_kind(&v, raw)?;
    let mut new_address = None;
    let c2c_operation = if ticket.is_some() {
        crate::c2c_receipts::Operation::parse(&v)?
    } else {
        let mut reader = a.db.begin().await?;
        let session = auth::command_session(&mut *reader, h, nonce).await?;
        let owner = session.user;
        let c2c_operation = crate::c2c_receipts::Operation::parse(&v)?;
        if let Some((old, raw)) = session.record {
            let stored = stored_result(&old, &raw, &signature)?;
            let complete = match &c2c_operation {
                Some(op) => op.recorded(&mut reader, &owner.id, nonce, &stored).await?,
                None => true,
            };
            if complete {
                reader.commit().await?;
                return finish_command(a, h, &owner.id, kind, &v, stored).await;
            }
            // A command written by an older process may still need its C2C order index.
        }
        if kind == "address"
            && let Some(n) = v["network"].as_str()
            && crate::native_nodes::NETWORKS.contains(&n)
        {
            owner.active()?;
            ensure(!a.sandbox && a.chains.enabled(n), "该主网充值尚未配置")?;
            let allocated: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM addresses WHERE network=? AND uid=?)",
            )
            .bind(n)
            .bind(&owner.id)
            .fetch_one(&mut *reader)
            .await?;
            if !allocated {
                new_address = Some(n);
            }
        }
        reader.commit().await?;
        c2c_operation
    };
    let native_start = match new_address {
        Some(n) => Some(
            crate::native_nodes::tip(a, n, false)
                .await?
                .checked_add(1)
                .ok_or_else(|| bad("链高度无效"))?,
        ),
        None => None,
    };
    let mut observation = None;
    if kind == "price_alert" {
        let topic = crate::price_alerts::topic(&v)?;
        if topic.public() {
            observation = crate::alert_feed::public_latest(a, &topic).await?;
        }
    }
    // Settle positions and their available collateral at the boundary before this
    // transaction can trade, transfer, cancel or freeze them.
    let touches_futures = match kind {
        "order" | "perp_entry_order" | "perp_conditional" => {
            v["venue"].as_str().map(str::trim) == Some("perp")
        }
        "twap" | "scaled_order" => v["terms"]["spec"]["market"] == "futures",
        "scaled_cancel" => true,
        "trade_cooling" => v["terms"]["market"] == "futures",
        "cancel_all_orders" => v["authorization"]["terms"]["scope"]["wallet"] == "futures",
        "transfer" => ["from", "to"]
            .iter()
            .any(|k| v[*k].as_str().map(str::trim) == Some("futures")),
        "transfer_batch" => margin::transfers::touches_futures(&v),
        "amend_order"
        | "cancel_order"
        | "user_control"
        | "position_margin"
        | "position_reduce"
        | "position_reverse"
        | "position_leverage"
        | "leverage_batch"
        | "position_guard"
        | "funding_cover"
        | "stop_funding_cover"
        | "position_exit"
        | "cancel_position_exit"
        | "cancel_entry_exit"
        | "cancel_perp_conditional"
        | "pnl_target"
        | "position_close_all" => true,
        _ => false,
    };
    let until = std::time::Instant::now() + std::time::Duration::from_secs(4);
    let (mut tx, u) = loop {
        let turn = match ticket {
            Some(t) => Some(t.turn().await),
            None => None,
        };
        let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
        drop(turn);

        let session = auth::command_session(&mut *tx, h, nonce).await?;
        let u = session.user;
        if let Some((old, body)) = session.record {
            let item = stored_result(&old, &body, &signature)?;
            if let Some(op) = &c2c_operation {
                op.record(&mut tx, &u.id, nonce, &item, true).await?;
            }
            tx.commit().await?;
            return finish_command(a, h, &u.id, kind, &v, item).await;
        }
        if ticket.is_some_and(|t| t.ordinary()) {
            a.wal.admit_order()?;
        }
        if touches_futures
            && let Some(symbol) = trade::clearing::command_barrier(&mut tx, &u.id, kind, &v).await?
        {
            tx.rollback().await?;
            trade::clearing::wait_market(a, &symbol, until).await?;
            continue;
        }
        let settled = if touches_futures {
            trade::deadlines::settle_owner_batch(&mut tx, &u.id).await?
        } else {
            trade::deadlines::settle_spot_batch(&mut tx, &u.id).await?
        };
        if !settled {
            break (tx, u);
        }
        // These are already-due obligations. Commit each batch independently so a
        // single account's expiry backlog never holds the writer across all batches.
        tx.commit().await?;
    };
    if matches!(
        kind,
        "launch_publish"
            | "launch_pause"
            | "launch_resume"
            | "xlan_drop_publish"
            | "set_vip_program"
            | "set_invite_program"
    ) {
        u.admin()?;
    }
    if matches!(
        kind,
        "launch_publish"
            | "launch_pause"
            | "launch_resume"
            | "xlan_drop_publish"
            | "set_vip_program"
            | "set_invite_program"
            | "c2c_fast_settle"
    ) || (kind == "p2p_step" && v["step"] == "release")
    {
        let code = verification
            .as_ref()
            .and_then(|p| p["authenticatorCode"].as_str())
            .unwrap_or("");
        if let Some(e) = auth::authenticator::check(&mut tx, a, &u.id, code).await? {
            tx.commit().await?;
            return Err(e);
        }
    }
    let c = &mut *tx;
    if touches_futures {
        crate::perp_funding::advance(c, now_ms()).await?;
    }
    let c2c_trade = match kind {
        "ad" | "c2c_publish_ad" | "p2p_order" | "c2c_take_offer" | "c2c_fast_settle"
        | "sandbox_pay" => true,
        "ad_manage" | "c2c_edit_ad" => v["action"] != "pause" && v["action"] != "close",
        "p2p_step" => matches!(v["step"].as_str(), Some("pay" | "release" | "paid")),
        _ => false,
    };
    if c2c_trade {
        auth::protection::allow_outbound(c, &u.id).await?;
    }
    ensure(
        (v.get("quoteOrderQty").is_none() && v.get("maxSellQuantity").is_none()) || kind == "order",
        "按 USDT 金额仅适用于单笔市价委托",
    )?;
    let admission = crate::order_limits::Admission::prepare(c, &u, &v, kind).await?;
    let mut out = match kind {
        "scaled_order" => crate::scaled::confirm(a, c, &u, h, &v, nonce).await?,
        "scaled_cancel" => crate::scaled::cancel(c, &u, &v, nonce).await?,
        "spot_grid" => crate::grid::confirm(a, c, &u, h, &v, nonce).await?,
        "grid_stop" => crate::grid::stop(c, &u, &v, nonce).await?,
        "twap" => crate::twap::confirm(a, c, &u, h, &v, nonce).await?,
        "twap_control" => crate::twap::control(c, &u, &v, nonce).await?,
        "trade_cooling" => crate::cooling::confirm(a, c, &u, h, &v, nonce).await?,
        "funding_cover" | "stop_funding_cover" => {
            crate::funding_cover::command(a, c, &u, h, &v, nonce).await?
        }
        "wallet_repay" => margin::wallet_repay::confirm(a, c, &u, h, &v, nonce).await?,
        "margin_exit" => margin::exit::confirm(a, c, &u, h, &v, nonce).await?,
        "launch_publish" | "launch_pause" | "launch_resume" | "launch_stake" | "launch_redeem" => {
            crate::launchpool::confirm(a, c, &u, h, &v, nonce).await?
        }
        "xlan_drop_publish" => crate::xlan_drop::publish(a, c, &u, &v, nonce).await?,
        "set_invite_program" | "invite_create" | "invite_retire" => {
            crate::invite::command(c, &u, &v, nonce).await?
        }
        "set_vip_program" => trade::commissions::vip::set(c, &u, &v, nonce).await?,
        "set_xlan_mode" | "set_xlan_rules" => trade::commissions::xlan::set(c, &u, &v).await?,
        "set_bnb_fee" | "set_perp_bnb_fee" => trade::commissions::bnb::set(c, &u, &v).await?,
        "convert_small" => crate::convert::small::accept(a, c, &u, h, &v, nonce).await?,
        "convert_accept" => crate::convert::accept(a, c, &u, h, &v).await?,
        "convert_plan" => crate::convert::create(c, &u, &v).await?,
        "convert_cancel" | "convert_resume" => crate::convert::manage(c, &u, &v).await?,
        "convert_inventory" => crate::convert::inventory(c, &u, &v).await?,
        "transfer_batch" => margin::transfers::confirm(a, c, &u, h, &v, nonce).await?,
        "transfer" => margin::transfer(a, c, &u, &v).await?,
        "earn_publish" | "earn_pause" | "earn_resume" | "earn_subscribe" | "earn_redeem"
        | "earn_collect" | "earn_auto" | "earn_reinvest" => {
            crate::earn::command(c, &u, &v, kind, nonce).await?
        }
        "pay_request" => crate::wallet_pay::create(c, &u, &v).await?,
        "pay_cancel" => crate::wallet_pay::cancel(c, &u, &v).await?,
        "margin_call_settings" => margin::calls::configure(c, &u, &v, nonce).await?,
        "read_margin_call" => margin::calls::mark_read(c, &u, &v).await?,
        "margin_limit" => margin::limits::configure(c, &u, &v, nonce).await?,
        "margin_auto_topup" => margin::topup::configure(c, &u, &v, nonce).await?,
        "set_trade_fees" => trade::commissions::publish(c, &u, &v).await?,
        "set_order_limits" => crate::order_limits::publish(c, &u, &v).await?,
        "fund_insurance" => crate::perp_insurance::capitalize(c, &u, &v).await?,
        "borrow" | "repay" | "fund_pool" => margin::command(a, c, &u, &v, kind).await?,
        "perp_conditional" => crate::perp_conditions::place(c, &u, &v).await?,
        "cancel_perp_conditional" => crate::perp_conditions::cancel(c, &u, &v).await?,
        "perp_trigger_rule" => crate::perp_conditions::update_rule(c, &u, &v).await?,
        "cancel_entry_exit" => crate::position_exits::entry::reports::cancel(c, &u, &v).await?,
        "order" | "spot_order_list" | "perp_entry_order" => {
            ensure(
                (kind == "perp_entry_order") == v.get("entryExit").is_some(),
                "请选择与开仓保护对应的委托类型",
            )?;
            ensure(
                (kind == "spot_order_list") == v.get("followUp").is_some(),
                "请选择与后续条件对应的委托类型",
            )?;
            ensure(
                ![
                    "triggerPrice",
                    "direction",
                    "priceProtect",
                    "ruleRevision",
                    "workingType",
                ]
                .iter()
                .any(|k| v.get(k).is_some()),
                "请使用条件开仓委托提交触发参数",
            )?;
            let origin = if let Some(q) = v.get("chartPrice") {
                Some(crate::order_records::ChartPrice::read(c, &v, q).await?)
            } else {
                None
            };
            let mut result = trade::submit(a, c, &u, &v, trade::Placement::New).await?;
            if v.get("icebergQty").is_some() {
                trade::iceberg::register(c, &u.id, nonce, &signature, &mut result).await?;
            }
            if let Some(origin) = origin {
                result["chartPrice"] = origin.receipt(base(&v)?);
                let order_id = result["id"].as_str().ok_or_else(|| bad("回报缺少委托号"))?;
                origin.save(c, order_id).await?;
            }
            result
        }
        "price_alert" => crate::price_alerts::create(c, &u, &v, observation).await?,
        "cancel_price_alert" => crate::price_alerts::cancel(c, &u, &v).await?,
        "read_price_alert" => crate::price_alerts::read_one(c, &u, &v).await?,
        "read_price_alerts" => crate::price_alerts::read_through(c, &u, &v).await?,
        "amend_order" => {
            crate::order_amendments::amend(
                a,
                c,
                &u,
                &v,
                crate::order_amendments::Target::Independent,
            )
            .await?
            .0
        }
        "reduce_spot_list" => {
            crate::spot_conditions::lists::reductions::apply(a, c, &u, &v, nonce).await?
        }
        "cancel_spot_list" => {
            crate::spot_conditions::lists::cancel(
                c,
                &u,
                text(&v, "id", 64)?,
                text(&v, "expected", 16)?,
                v["expectedPlan"].as_str(),
                v["listRevision"].as_str(),
            )
            .await?
        }
        "spot_condition" => crate::spot_conditions::place(a, c, &u, &v).await?,
        "reduce_spot_condition" => {
            crate::spot_conditions::reductions::apply(c, &u, &v, nonce).await?
        }
        "cancel_spot_condition" => {
            crate::spot_conditions::cancel(c, &u.id, text(&v, "id", 64)?, "用户撤销条件委托")
                .await?
        }
        "position_exit" => crate::position_exits::place(a, c, &u, h, &v).await?,
        "position_reduce" => {
            crate::position_margin::reduce::confirm(a, c, &u, h, &v, nonce).await?
        }
        "position_reverse" => {
            crate::position_margin::reverse::confirm(a, c, &u, h, &v, nonce).await?
        }
        "pnl_target" => crate::position_close_all::targets::confirm(a, c, &u, h, &v, nonce).await?,
        "pnl_target_cancel" => crate::position_close_all::targets::cancel(c, &u, &v, nonce).await?,
        "position_close_all" => crate::position_close_all::accept(a, c, &u, h, nonce, &v).await?,
        "stop_close_all" => crate::position_close_all::stop(c, &u, &v).await?,
        "position_margin" => crate::position_margin::adjust(a, c, &u, &v).await?,
        "leverage_batch" => {
            crate::position_margin::leverage::batches::confirm(a, c, &u, h, &v, nonce).await?
        }
        "position_leverage" => crate::position_margin::leverage::adjust(a, c, &u, &v).await?,
        "position_guard" => crate::position_margin::guard::configure(a, c, &u, &v, nonce).await?,
        "read_position_guard" => crate::position_margin::guard::read(c, &u, &v).await?,
        "cancel_position_exit" => crate::position_exits::cancel(c, &u, &v).await?,
        "disconnect_arm" | "disconnect_stop" => {
            crate::disconnect::command(a, c, &u, h, &v, nonce).await?
        }
        "cancel_all_orders" => crate::order_cancellations::accept(a, c, &u, h, nonce, &v).await?,
        "cancel_order" => {
            trade::cancel(c, &u.id, text(&v, "id", 64)?).await?;
            json!({"ok":true})
        }
        "address" => {
            chain::allocate(
                a,
                c,
                &u,
                choice(&v, "network", &crate::native_nodes::ALL)?,
                native_start,
            )
            .await?
        }
        "merchant_apply" => p2p::apply(c, &u).await?,
        "merchant_pledge" | "merchant_bond_topup" => merchant::pledge(c, &u, &v).await?,
        "merchant_exit" => {
            crate::merchant_exits::request(c, &u, &v, nonce, a.merchant_refund_hold_secs).await?
        }
        "bond_propose" => merchant::propose(c, &u, &v).await?,
        "bond_withdraw" => merchant::withdraw_proposal(c, &u, &v).await?,
        "bond_review" => merchant::decide(c, &u, &v).await?,
        "sandbox_trade_assets" if a.sandbox => {
            crate::sandbox::assets::claim(c, &u, &v, nonce).await?
        }
        "sandbox_fund" if a.sandbox => crate::sandbox::grant(c, &u).await?,
        "sandbox_admin_fund" if a.sandbox => crate::sandbox::admin_grant(c, &u).await?,
        "sandbox_pay" if a.sandbox => crate::sandbox::pay(c, &u, &v).await?,
        "c2c_business" => crate::c2c_business::change(c, &u, &v, nonce).await?,
        "ad" | "c2c_publish_ad" => crate::c2c_ads::post(c, &u, &v, a.sandbox).await?,
        "c2c_edit_ad" if v["action"] != "edit" => return Err(bad("请选择编辑广告")),
        "ad_manage" | "c2c_edit_ad" => crate::c2c_ads::manage(c, &u, &v, a.sandbox).await?,
        "unlist" => {
            crate::c2c_ads::close(c, &u.id, text(&v, "id", 64)?, Some(&u.id), "close").await?;
            json!({"ok":true})
        }
        "c2c_fast_settle" => {
            let result =
                crate::c2c_fast::confirm(c, a, h, &u, nonce, &v, verification.as_ref()).await?;
            let Some(receipt) = result else {
                tx.commit().await?;
                return Err(bad("广告方快速处理验证码无效、已过期或需要重新获取"));
            };
            receipt
        }
        "c2c_payee" => {
            let result = crate::c2c_payees::verification::confirm(
                c,
                a,
                h,
                &u,
                nonce,
                &v,
                verification.as_ref(),
            )
            .await?;
            let Some(result) = result else {
                tx.commit().await?;
                return Err(bad("收款方式验证码无效、已过期或与变更资料不符"));
            };
            result
        }
        "c2c_set_block" => crate::c2c_blocks::change(c, &u, &v, nonce).await?,
        "c2c_take_offer" => crate::c2c_offers::confirm(a, c, &u, h, &v, nonce).await?,
        "p2p_order"
            if v.get("offerQuote").is_some()
                || v.get("quoteId").is_some()
                || v.get("approved").is_some() =>
        {
            return Err(bad("自选广告报价须按已确认的原报价提交"));
        }
        "p2p_order" if v.get("expressQuote").is_some() => {
            crate::c2c_express::confirm(a, c, &u, h, &v, nonce).await?
        }
        "p2p_order" if v.get("expressReceiving").is_some() || v.get("floatingPrice").is_some() => {
            return Err(bad("已核对收款资料的快捷订单须按原报价提交"));
        }
        "p2p_order" => p2p::order(c, &u, &v, a.sandbox, None, None).await?,
        "c2c_short_report" | "c2c_short_accept" | "c2c_short_sent" | "c2c_short_confirm"
        | "c2c_short_contest" | "c2c_short_withdraw" | "c2c_short_dismiss" => {
            ensure(!a.sandbox, "联调收款使用本单的通道回执")?;
            crate::c2c_shortfalls::change(c, &u, &v, nonce, &kind["c2c_short_".len()..]).await?
        }
        kind @ ("c2c_feedback_write"
        | "c2c_feedback_delete"
        | "c2c_feedback_reply"
        | "c2c_feedback_appeal"
        | "c2c_feedback_keep"
        | "c2c_feedback_remove") => {
            crate::c2c_feedback::change(c, &u, &v, nonce, &kind["c2c_feedback_".len()..]).await?
        }
        "c2c_release_remind" => crate::c2c_release_wait::remind(c, &u, &v, nonce).await?,
        "c2c_record_incoming" | "c2c_void_incoming" => {
            ensure(!a.sandbox, "联调订单请使用专用付款通道回执")?;
            crate::c2c_incoming::change(c, &u, &v, nonce).await?
        }
        kind @ ("c2c_refund_report"
        | "c2c_refund_confirm"
        | "c2c_refund_contest"
        | "c2c_refund_withdraw"
        | "c2c_refund_dismiss") => {
            ensure(!a.sandbox, "联调资金通道有独立退款回执")?;
            crate::c2c_refunds::change(c, &u, &v, nonce, &kind["c2c_refund_".len()..]).await?
        }
        "p2p_message" => crate::c2c_orders::send(c, &u, &v).await?,
        "c2c_after_sale" => crate::c2c_reviews::after_sale(c, &u, &v).await?,
        "c2c_excess_bond_accept" => crate::c2c_excess_bonds::accept(c, &u, &v, nonce).await?,
        "c2c_review_room"
        | "c2c_review_close"
        | "c2c_agreement"
        | "c2c_accept_agreement"
        | "c2c_withdraw_agreement" => crate::c2c_reviews::action(c, &u, &v, kind).await?,
        "p2p_step" if v["step"] == "release" => {
            let proof = crate::c2c_release::verify(
                c,
                a,
                &u,
                text(&v, "id", 64)?,
                nonce,
                verification.as_ref().unwrap_or(&Value::Null),
            )
            .await?;
            let Some(grant) = proof else {
                tx.commit().await?;
                return Err(bad("本单邮箱验证码无效、已过期或需要重新获取"));
            };
            p2p::release(c, &u, &v, grant).await?
        }
        "p2p_step" => p2p::step(c, &u, &v).await?,
        "c2c_appeal_reply" | "c2c_appeal_escalate" | "c2c_appeal_withdraw" => {
            crate::c2c_appeals::act(c, &u, &v, kind).await?
        }
        "support_rate" | "support_return" | "support_confirm" => {
            support::quality::command(c, &u, &v, kind, nonce).await?
        }
        "ticket" | "staff_contact" | "claim_ticket" | "unclaim_ticket" | "message"
        | "chat_read" | "end_ticket" => support::mutate(c, &u, &v, kind).await?,
        "merchant_review" | "user_control" => update_user(c, &u, &v, kind).await?,
        _ => return Err(bad("未知操作")),
    };
    if let Some(admission) = admission {
        admission.finish(c, &mut out).await?;
    }
    sqlx::query("INSERT INTO commands VALUES(?,?,?,?)")
        .bind(&u.id)
        .bind(nonce)
        .bind(signature)
        .bind(out.to_string())
        .execute(&mut *c)
        .await?;
    if kind == "spot_order_list" {
        sqlx::query("INSERT INTO spot_list_requests(working_id,owner,nonce) VALUES(?,?,?)")
            .bind(text(&out, "id", 64)?)
            .bind(&u.id)
            .bind(nonce)
            .execute(&mut *c)
            .await?;
    }
    if let Some(op) = c2c_operation {
        op.record(c, &u.id, nonce, &out, false).await?;
    }
    tx.commit().await?;
    if matches!(
        kind,
        "order" | "spot_order_list" | "perp_entry_order" | "amend_order"
    ) && out["filled"].as_str().is_some_and(|filled| filled != "0")
    {
        a.streams.wake(
            v["venue"].as_str().unwrap_or("").trim(),
            v["symbol"].as_str().unwrap_or("").trim(),
        );
    }
    if matches!(kind, "scaled_order" | "scaled_cancel") {
        a.streams.wake(
            if out["market"] == "futures" {
                "perp"
            } else {
                "spot"
            },
            out["symbol"].as_str().unwrap_or_default(),
        );
    }
    if matches!(kind, "spot_grid" | "grid_stop") {
        a.streams
            .wake("spot", out["symbol"].as_str().unwrap_or_default());
    }
    if kind == "trade_cooling" && out["market"] == "futures" {
        for symbol in BASES {
            a.streams.wake("perp", symbol);
        }
    }
    if matches!(kind, "position_reverse" | "position_reduce") {
        a.streams
            .wake("perp", out["symbol"].as_str().unwrap_or_default());
    }
    if kind == "margin_exit" && out["trade"].is_object() {
        a.streams
            .wake("spot", out["symbol"].as_str().unwrap_or_default());
    }
    finish_command(a, h, &u.id, kind, &v, out).await
}
pub async fn deposit(State(a): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    ensure(!a.sandbox, "联调环境关闭主网充币")?;
    let n = choice(&v, "network", &crate::native_nodes::ALL)?;
    let filter = v
        .get("asset")
        .map(|_| choice(&v, "asset", &["BTC", "BNB", "SOL", "ETH", "USDT"]))
        .transpose()?;
    if let Some(asset) = filter {
        ensure(
            crate::native_deposits::supports_asset(n, asset),
            "币种与充值网络不符",
        )?;
    }
    let txid = text(&v, "txid", if n == "SOL" { 88 } else { 66 })?;
    let mut c = a.db.acquire().await?;
    let u = auth::user(&mut c, &h).await?;
    if crate::native_nodes::NETWORKS.contains(&n) {
        auth::rate(&a, format!("native-deposit:{}", u.id), 120)?;
    }
    let addr: String =
        sqlx::query_scalar("SELECT address FROM addresses WHERE uid=? AND network=?")
            .bind(&u.id)
            .bind(n)
            .fetch_optional(&mut *c)
            .await?
            .ok_or_else(|| bad("请先领取本网络地址"))?;
    drop(c);
    if crate::native_nodes::NETWORKS.contains(&n) && n != "ERC20" {
        return Ok(Json(
            crate::native_deposits::claim(&a, n, &addr, txid, &h).await?,
        ));
    }
    let mut r = chain::verify(&a, n, &addr, txid).await?;
    if let Some(asset) = filter {
        r.events.retain(|e| e.asset == asset);
        if asset != "ETH"
            && let Some(proof) = &mut r.evm
        {
            proof.parts.clear();
        }
    }
    Ok(Json(chain::credit(&a, n, &addr, &r, Some(&h)).await?))
}
fn queue_stats(a: &App) -> Value {
    let mut report = a.trading_queue.stats();
    report["audits"] = a.audits.stats();
    report["wal"] = a.wal.stats();
    report
}
pub async fn staff(
    State(a): State<App>,
    Path(section): Path<String>,
    Query(q): Query<HashMap<String, String>>,
    h: HeaderMap,
) -> Reply {
    let mut c = a.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    u.admin()?;
    if section == "trading-queue" {
        return Ok(Json(queue_stats(&a)));
    }
    if section == "overview" {
        let counts=row(sqlx::query("SELECT (SELECT count(*) FROM users WHERE role='customer' AND id<>'@reserve') users,(SELECT count(*) FROM users WHERE frozen=1) frozen,(SELECT count(*) FROM tickets WHERE state='open') tickets,(SELECT count(*) FROM p2p_orders WHERE state IN ('paid','pending','disputed')) unsettled,(SELECT count(*) FROM users WHERE merchant='pending') applications,(SELECT count(*) FROM fills) fills").fetch_one(&mut *c).await?);
        let totals = crate::ledger::customer_totals(&mut c).await?;
        let addresses = list(
            &mut c,
            "SELECT network,count(*) count,SUM(uid IS NULL) unused FROM addresses GROUP BY network",
            &[],
        )
        .await?;
        let mut pools = serde_json::Map::new();
        for coin in std::iter::once("USDT").chain(BASES) {
            pools.insert(
                coin.into(),
                json!(fmt(balance(&mut c, POOL, "lending", coin).await?.0)),
            );
        }
        let test_assets = if a.sandbox {
            crate::sandbox::assets::status(&mut c, &u.id).await?
        } else {
            Value::Null
        };
        return Ok(Json(
            json!({"sandboxAssets":test_assets,"counts":counts,"tradingQueue":queue_stats(&a),"totals":totals,"addresses":addresses,"nativeNetworks":crate::native_deposits::status(&a,&mut c).await?,"tronDepositScan":chain::tron_status(&a,&mut c).await?,"pool":pools["USDT"],"pools":pools}),
        ));
    }
    let offset = q
        .get("offset")
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or(0)
        .min(10_000_000);
    if section == "loans" {
        return Ok(Json(json!(margin::staff_loans(&mut c, offset).await?)));
    }
    let sql = match section.as_str() {
        "users" => {
            "SELECT u.id,u.login,u.nick,u.role,u.merchant,u.frozen,u.banned,u.created,
            EXISTS(SELECT 1 FROM account_authenticators f WHERE f.uid=u.id) authenticator_enabled,
            EXISTS(SELECT 1 FROM account_protection_cases p WHERE p.uid=u.id AND p.restored_ms IS NULL) self_disabled,
            COALESCE((SELECT p.manual_ban FROM account_protection_cases p WHERE p.uid=u.id AND p.restored_ms IS NULL),u.banned) manual_banned,
            EXISTS(SELECT 1 FROM c2c_ad_cleanup j WHERE j.owner=u.id) ad_cleanup,
            (SELECT state FROM c2c_merchant_exits x WHERE x.owner=u.id ORDER BY seq DESC LIMIT 1) exit_state,COALESCE(t.required,0) bond_required,COALESCE(w.held,0) bond_posted FROM users u LEFT JOIN merchant_terms t ON t.uid=u.id LEFT JOIN wallets w ON w.uid=u.id AND w.wallet='merchant_bond' AND w.asset='USDT' WHERE u.id<>'@reserve' AND (u.login LIKE ? OR u.nick LIKE ? OR u.id LIKE ?) ORDER BY u.created DESC,u.rowid DESC"
        }
        "p2p" => {
            "SELECT o.id,o.ad,o.buyer,o.seller,o.quantity,o.fiat,o.method,o.state,o.created,CAST(rv.seq AS TEXT) review_id,(rv.restricted_at IS NOT NULL) review_restricted,r.reference payment_reference,r.refund_ref FROM p2p_orders o LEFT JOIN c2c_reviews rv ON rv.order_id=o.id AND rv.state='open' LEFT JOIN sandbox_receipts r ON r.order_id=o.id ORDER BY o.rowid DESC"
        }
        "claims" => {
            "SELECT c.*,p.nick proposer_name,r.nick reviewer_name,m.nick merchant_name,b.nick beneficiary_name FROM merchant_claims c JOIN users p ON p.id=c.proposed_by LEFT JOIN users r ON r.id=c.reviewed_by JOIN users m ON m.id=c.merchant JOIN users b ON b.id=c.beneficiary ORDER BY (c.state='pending') DESC,c.rowid DESC"
        }
        "orders" => include_str!("order_records/staff_orders.sql"),
        "fills" => "SELECT *,CAST(seq AS TEXT) delivery_fill FROM fills ORDER BY seq DESC",
        "movements" => "SELECT * FROM movements ORDER BY seq DESC",
        "deposits" => "SELECT * FROM deposits ORDER BY rowid DESC",
        "audit" => "SELECT * FROM audit ORDER BY seq DESC",
        "contracts" => "SELECT * FROM contracts ORDER BY rowid DESC",
        "loan_events" => {
            "SELECT reference,uid,symbol,asset,action,source,order_id,amount,principal_part,interest_part,created FROM margin_loan_events ORDER BY seq DESC"
        }
        _ => return Err(bad("未知数据表")),
    };
    let search = format!(
        "%{}%",
        q.get("q")
            .map(String::as_str)
            .unwrap_or("")
            .chars()
            .take(50)
            .collect::<String>()
    );
    let bindings = if section == "users" {
        vec![search.as_str(); 3]
    } else {
        vec![]
    };
    let mut rows = list(
        &mut c,
        &format!("{sql} LIMIT 100 OFFSET {offset}"),
        &bindings,
    )
    .await?;
    if section == "orders" {
        trade::quote_market::attach_page(&mut c, &mut rows).await?;
        crate::order_records::format_deadlines(&mut rows);
        for row in &mut rows {
            if let Some(Value::String(raw)) =
                row.as_object_mut().and_then(|r| r.remove("drawing_origin"))
            {
                row["drawingOrigin"] =
                    serde_json::from_str(&raw).map_err(|_| bad("画线取价回执损坏"))?;
            }
            if let Some(raw) = row
                .as_object_mut()
                .and_then(|o| o.remove("spot_peg"))
                .and_then(|v| v.as_str().map(str::to_owned))
            {
                row["spotPeg"] = trade::price_match::read_snapshot(&raw)?;
            }
            if let Some(raw) = row
                .as_object_mut()
                .and_then(|o| o.remove("pricing"))
                .and_then(|v| v.as_str().map(str::to_owned))
            {
                row["pricing"] = trade::price_match::read_snapshot(&raw)?;
            }
        }
    } else if section == "p2p" {
        for r in &mut rows {
            crate::c2c_market::redact_order_method(r);
        }
    }
    Ok(Json(json!(rows)))
}
