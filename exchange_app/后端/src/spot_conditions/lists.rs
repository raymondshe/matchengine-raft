// A working order owns its optional follow-up. OPO also locks each genuine buy fill.
use super::*;
pub mod audit;
pub mod reductions;
pub use audit::{audit, cli};

fn canonical(leg: Option<Leg<'_>>) -> Option<String> {
    leg.map(|l| {
        let mut v = json!({"execution":l.kind,"price":fmt(l.price)});
        if let Some(peg) = &l.peg {
            let obj = v.as_object_mut().unwrap();
            obj.remove("price");
            obj.extend(peg.as_object().unwrap().clone());
        }
        if let Some(delta) = l.trailing {
            v["trailingDelta"] = json!(delta);
        }
        if let Some(t) = l.trigger {
            v["trigger"] = json!(fmt(t));
        }
        if l.kind == "limit" {
            v["timeInForce"] = json!(l.tif);
        }
        v.to_string()
    })
}
fn json_field(r: &SqliteRow, k: &str) -> Result<Value> {
    r.get::<Option<&str>, _>(k).map_or(Ok(Value::Null), |raw| {
        serde_json::from_str(raw)
            .map_err(|_| Error(StatusCode::INTERNAL_SERVER_ERROR, "组合委托资料损坏".into()))
    })
}
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let old = sqlx::query_scalar::<_, String>(
        "SELECT sql FROM sqlite_schema WHERE type='table' AND name='spot_order_lists'",
    )
    .fetch_optional(&mut *c)
    .await?
    .is_some_and(|s| s.contains("wallet IN('spot','margin:ETH')"));
    if old {
        // Keep the table's public name so foreign keys on activated chains and their
        // separate credit terms still reference the original working orders.
        sqlx::raw_sql(
            "PRAGMA defer_foreign_keys=ON;
            CREATE TEMP TABLE previous_spot_lists AS SELECT * FROM spot_order_lists;
            DROP TABLE spot_order_lists;",
        )
        .execute(&mut *c)
        .await?;
    }
    sqlx::raw_sql(include_str!("../../spot_order_lists.sql"))
        .execute(&mut *c)
        .await?;
    if old {
        sqlx::raw_sql("INSERT INTO spot_order_lists SELECT * FROM previous_spot_lists; DROP TABLE previous_spot_lists;").execute(c).await?;
    }
    Ok(())
}
pub async fn install_proceeds(c: &mut SqliteConnection) -> Result<()> {
    let tables: i64 = sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN
        ('spot_list_proceeds','spot_proceeds_fills','spot_proceeds_due','spot_proceeds_cancel_reports','spot_proceeds_cancel_due')")
        .fetch_one(&mut *c).await?;
    ensure(matches!(tables, 0 | 5), "组合委托所得凭证结构不完整")?;
    if tables == 0 {
        let in_use: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM spot_list_requests r JOIN commands x
            ON x.uid=r.owner AND x.nonce=r.nonce WHERE json_extract(x.result,'$.followUp.sizing')='proceeds')
            OR EXISTS(SELECT 1 FROM movements WHERE reason IN('组合委托锁定成交所得','组合委托结转成交所得'))")
            .fetch_one(&mut *c).await?;
        ensure(!in_use, "已受理的组合委托缺少成交所得凭证")?;
    }
    sqlx::raw_sql(include_str!("../../spot_list_proceeds.sql"))
        .execute(c)
        .await?;
    Ok(())
}
pub async fn attach(
    c: &mut SqliteConnection,
    owner: &str,
    order: &str,
    v: &Value,
    fees: trade::commissions::Rates,
) -> Result<()> {
    let fields = v.as_object().ok_or_else(|| bad("请选择后续条件"))?;
    ensure(
        fields.keys().all(|k| {
            matches!(
                k.as_str(),
                "sizing"
                    | "quantity"
                    | "takeProfit"
                    | "stopLoss"
                    | "selfTradePreventionMode"
                    | "sideEffectType"
                    | "maxBorrow"
                    | "autoRepayAtCancel"
            )
        }),
        "后续单参数无效",
    )?;
    for l in [v.get("takeProfit"), v.get("stopLoss")]
        .into_iter()
        .flatten()
        .filter(|l| !l.is_null())
    {
        ensure(
            l.as_object().is_some_and(|o| {
                o.keys().all(|k| {
                    matches!(
                        k.as_str(),
                        "execution"
                            | "price"
                            | "trigger"
                            | "timeInForce"
                            | "pegPriceType"
                            | "pegOffsetType"
                            | "pegOffsetValue"
                            | "trailingDelta"
                    )
                })
            }),
            "后续单执行参数无效",
        )?;
    }
    let parent=sqlx::query("SELECT price,quantity,side,wallet,symbol,margin_effect FROM orders WHERE id=? AND uid=? AND venue='spot' AND kind='limit' AND state='open'")
        .bind(order).bind(owner).fetch_one(&mut *c).await?;
    let buy = parent.get::<&str, _>("side") == "buy";
    let side = if buy { "sell" } else { "buy" };
    let wallet = parent.get::<&str, _>("wallet");
    let symbol = parent.get::<&str, _>("symbol");
    let credit = credit::Terms::read(v, wallet)?;
    let sizing = choice(v, "sizing", &["fixed", "net", "proceeds"])?;
    if sizing == "proceeds" {
        ensure(buy && wallet == "spot", "锁定成交所得仅适用于现货买入主单")?;
    }
    let qty = if sizing == "fixed" {
        number(v, "quantity")?
    } else {
        ensure(
            buy && v.get("quantity").is_none(),
            "按净得数量仅适用于买入主单，数量由成交回款计算",
        )?;
        ensure(
            !crate::margin_orders::repaying(parent.get("margin_effect")),
            "自动还款的逐仓主单须指定后续数量",
        )?;
        parent.get("quantity")
    };
    let (take, stop) = legs(
        v,
        symbol,
        (sizing != "proceeds").then_some(qty),
        Some(parent.get("price")),
    )?;
    if wallet != "spot" && trade::spot_peg::conditional(v) {
        let (mark, _) = trade::references::fresh_spot(c, symbol).await?;
        check_declared_bands(take.as_ref(), stop.as_ref(), mark)?;
    }
    check_reference(
        take.as_ref(),
        stop.as_ref(),
        side,
        parent.get("price"),
        "主单限价",
        true,
    )?;
    let mode = trade::prevention::Mode::read("spot", v)?.name();
    sqlx::query("INSERT INTO spot_order_lists(working_id,owner,symbol,wallet,side,sizing,specified,take_leg,stop_leg,stp,fee_revision,state,created_ms) VALUES(?,?,?,?,?,?,?,?,?,?,?,'waiting',?)")
        .bind(order).bind(owner).bind(symbol).bind(wallet).bind(side).bind(if sizing=="fixed" {"fixed"} else {"net"}).bind((sizing=="fixed").then_some(qty)).bind(canonical(take)).bind(canonical(stop))
        .bind(mode).bind((fees.revision!=0).then_some(fees.revision)).bind(now_ms()).execute(&mut *c).await?;
    if sizing == "proceeds" {
        sqlx::query("INSERT INTO spot_list_proceeds(working_id) VALUES(?)")
            .bind(order)
            .execute(&mut *c)
            .await?;
    }
    if let Some(terms) = credit {
        sqlx::query("INSERT INTO spot_list_margin_terms(working_id,effect,repay_cancel,borrow_cap) VALUES(?,?,?,?)")
            .bind(order).bind(terms.effect).bind(terms.repay_cancel).bind(terms.cap).execute(c).await?;
    }
    Ok(())
}
pub async fn on_fill(
    c: &mut SqliteConnection,
    taker: &str,
    maker: &str,
    event: PriceEvent,
) -> Result<()> {
    let rows=sqlx::query("SELECT l.*,(SELECT next_size FROM spot_list_reductions WHERE working_id=l.working_id AND leg='pending' ORDER BY seq DESC LIMIT 1) reduced_pending,h.secured,h.income_fees,g.effect credit_effect,g.repay_cancel credit_cancel,g.borrow_cap credit_cap,o.quantity,o.stp_prevented,f.paid,u.id,u.role,u.banned,u.frozen,u.merchant,s.maker_ppm,s.taker_ppm FROM spot_order_lists l
        LEFT JOIN spot_list_proceeds h USING(working_id)
        LEFT JOIN spot_list_margin_terms g ON g.working_id=l.working_id JOIN orders o ON o.id=l.working_id AND o.state='filled' AND o.remaining=0
        JOIN users u ON u.id=l.owner LEFT JOIN trade_order_fees f ON f.order_id=o.id LEFT JOIN trade_fee_schedules s ON s.seq=l.fee_revision
        WHERE l.working_id IN(?,?) AND l.state='waiting' ORDER BY l.seq").bind(taker).bind(maker).fetch_all(&mut *c).await?;
    for r in rows {
        if r.get::<i64, _>("stp_prevented") > 0 {
            sqlx::query("UPDATE spot_order_lists SET state='cancelled',ended_ms=?,reason='主单发生自成交保护，未足额成交' WHERE seq=? AND state='waiting'")
                .bind(event.at).bind(r.get::<i64,_>("seq")).execute(&mut *c).await?;
            continue;
        }
        let u = auth::user_from_row(&r);
        let symbol = r.get::<&str, _>("symbol");
        let qty = if let Some(secured) = r.get::<Option<i64>, _>("secured") {
            let total: i64 = r.get("quantity");
            ensure(
                secured.checked_add(r.get("income_fees")) == Some(total),
                "逐笔所得与主单成交数量不一致",
            )?;
            // Distribute outside the child's savepoint. A rejected child returns the entire
            // amount, a successful child only reserves its rounded quantity in this transaction.
            let n = sqlx::query(
                "UPDATE spot_list_proceeds SET distributed=1 WHERE working_id=? AND distributed=0",
            )
            .bind(r.get::<&str, _>("working_id"))
            .execute(&mut *c)
            .await?
            .rows_affected();
            ensure(n == 1, "组合委托所得已处理")?;
            let step = trade::quantity_step("spot", symbol);
            secured / step * step
        } else if let Some(specified) = r
            .get::<Option<i64>, _>("reduced_pending")
            .or(r.get("specified"))
        {
            specified
        } else {
            let paid = r
                .get::<Option<&str>, _>("paid")
                .unwrap_or("0")
                .parse::<i64>()
                .map_err(|_| {
                    Error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "主单手续费记录无效".into(),
                    )
                })?;
            let total: i64 = r.get("quantity");
            if !(0..=total).contains(&paid) {
                return Err(Error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "主单净得数量无效".into(),
                ));
            }
            let step = trade::quantity_step("spot", symbol);
            (total - paid) / step * step
        };
        let wallet = if r.get::<&str, _>("wallet") == "spot" {
            "spot"
        } else {
            "margin"
        };
        let mut body = json!({"symbol":symbol,"wallet":wallet,"side":r.get::<&str,_>("side"),"quantity":fmt(qty),
            "takeProfit":json_field(&r,"take_leg")?,"stopLoss":json_field(&r,"stop_leg")?,
            "selfTradePreventionMode":r.get::<&str,_>("stp")});
        if let Some(credit) = credit::Terms::from_row(&r) {
            credit.apply(&mut body);
        }
        let rates = trade::commissions::Rates {
            revision: r.get::<Option<i64>, _>("fee_revision").unwrap_or(0),
            maker: r.get::<Option<i64>, _>("maker_ppm").unwrap_or(0),
            taker: r.get::<Option<i64>, _>("taker_ppm").unwrap_or(0),
        };
        if trailing::requested(&body) {
            sqlx::query("INSERT INTO spot_trail_list_activations(working_id,fill) VALUES(?,?)")
                .bind(r.get::<&str, _>("working_id"))
                .bind(event.seq)
                .execute(&mut *c)
                .await?;
        }
        if trade::spot_peg::conditional(&body) {
            sqlx::query("INSERT INTO spot_list_peg_activations(working_id,fill) VALUES(?,?)")
                .bind(r.get::<&str, _>("working_id"))
                .bind(event.seq)
                .execute(&mut *c)
                .await?;
        }
        let mut trial = c.begin().await?;
        let result = if qty > 0 {
            place_with_fees(&mut trial, &u, &body, rates, Some(taker)).await
        } else {
            Err(bad("主单净得数量不足一个交易步长"))
        };
        let (state, plan, reason) = match result {
            Ok(out) => {
                let plan = text(&out, "id", 64)?.to_owned();
                trial.commit().await?;
                ("activated", Some(plan), String::new())
            }
            Err(e) if e.0.is_client_error() || e.0 == StatusCode::SERVICE_UNAVAILABLE => {
                trial.rollback().await?;
                ("rejected", None, e.1)
            }
            Err(e) => return Err(e),
        };
        let n=sqlx::query("UPDATE spot_order_lists SET state=?,plan=?,actual=?,activation_seq=?,ended_ms=?,reason=? WHERE seq=? AND state='waiting'")
            .bind(state).bind(plan).bind(qty).bind(event.seq).bind(event.at).bind(reason).bind(r.get::<i64,_>("seq")).execute(&mut *c).await?.rows_affected();
        ensure(n == 1, "组合委托已处理")?;
    }
    Ok(())
}
pub async fn cancel(
    c: &mut SqliteConnection,
    u: &User,
    id: &str,
    expected: &str,
    expected_plan: Option<&str>,
    list_revision: Option<&str>,
) -> Result<Value> {
    let r = sqlx::query("SELECT l.state,p.id plan,p.state plan_state,COALESCE((SELECT MAX(seq) FROM spot_list_reductions WHERE working_id=l.working_id),0) list_revision FROM spot_order_lists l LEFT JOIN spot_plans p ON p.id=(SELECT plan FROM spot_list_versions WHERE working_id=l.working_id ORDER BY revision DESC LIMIT 1)
        WHERE l.working_id=? AND l.owner=?")
        .bind(id)
        .bind(&u.id)
        .fetch_optional(&mut *c)
        .await?
        .ok_or_else(|| Error(StatusCode::NOT_FOUND, "没有可撤销的本人组合委托".into()))?;
    let stage = r
        .get::<Option<&str>, _>("plan_state")
        .unwrap_or_else(|| r.get("state"));
    if stage != expected
        || r.get::<Option<&str>, _>("plan") != expected_plan
        || r.get::<i64, _>("list_revision").to_string() != list_revision.unwrap_or("0")
    {
        return Err(Error(
            StatusCode::CONFLICT,
            "组合进度已变化，请刷新后重新确认".into(),
        ));
    }
    match r.get::<&str, _>("state") {
        "waiting" => trade::cancel(c, &u.id, id).await?,
        "activated" => {
            super::cancel(c, &u.id, r.get("plan"), "用户撤销组合剩余委托").await?;
        }
        _ => return Err(bad("组合委托已结束")),
    }
    Ok(json!({"id":id,"owner":u.id,"state":"cancelled"}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    scope: Option<String>,
    wallet: Option<String>,
    symbol: Option<String>,
    id: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
}
const READ_BASE:&str="l.*,CASE o.side WHEN 'buy' THEN (SELECT seq FROM fills WHERE buy=o.id ORDER BY seq DESC LIMIT 1) ELSE (SELECT seq FROM fills WHERE sell=o.id ORDER BY seq DESC LIMIT 1) END last_working_fill,o.amend_seq,o.reserve,o.borrow_reserve,o.repay_on_cancel,
 COALESCE((SELECT MAX(seq) FROM spot_list_reductions WHERE working_id=l.working_id),0) list_revision,
 (SELECT next_size FROM spot_list_reductions WHERE working_id=l.working_id AND leg='pending' ORDER BY seq DESC LIMIT 1) reduced_pending,h.secured,h.income_fees,h.distributed,h.release_move,g.effect credit_effect,g.repay_cancel credit_cancel,g.borrow_cap credit_cap,o.side working_side,o.price,o.quantity,o.remaining,o.stp_prevented,o.state working_state,o.time_in_force,
 a.price final_price,a.created*1000+COALESCE(a.subsecond_ms,0) final_ms,p.state plan_state,p.reason plan_reason,p.winner,p.maker_id,p.child_id,p.id effective_plan,lv.revision plan_revision,p.quantity plan_quantity,p.stp_prevented plan_prevented,
 (SELECT terms FROM spot_condition_peg_legs WHERE plan=p.id AND leg='takeProfit') take_peg,(SELECT terms FROM spot_condition_peg_legs WHERE plan=p.id AND leg='stopLoss') stop_peg,
 p.take_kind,p.take_trigger,p.take_price,p.take_tif,p.stop_kind,p.stop_trigger,p.stop_price,p.stop_tif,
 ch.state child_state,ch.quantity child_total,ch.remaining child_left,ch.stp_prevented child_stp
 FROM spot_order_lists l LEFT JOIN spot_list_proceeds h USING(working_id) LEFT JOIN spot_list_margin_terms g ON g.working_id=l.working_id JOIN orders o ON o.id=l.working_id LEFT JOIN fills a ON a.seq=l.activation_seq
 LEFT JOIN spot_list_versions lv ON lv.working_id=l.working_id AND lv.revision=(SELECT MAX(revision) FROM spot_list_versions WHERE working_id=l.working_id)
 LEFT JOIN spot_plans p ON p.id=lv.plan LEFT JOIN orders ch ON ch.id=COALESCE(p.child_id,p.maker_id)";
fn read_query() -> String {
    format!("SELECT {},{READ_BASE}", trailing::COLUMNS)
}
fn row(r: &SqliteRow) -> Result<Value> {
    let st = r.get::<&str, _>("state");
    let child_state = r.get::<Option<&str>, _>("plan_state");
    let state = if st == "activated" {
        child_state.unwrap_or("rejected")
    } else {
        st
    };
    let working = r.get::<i64, _>("quantity");
    let left = r.get::<i64, _>("remaining");
    let prevented = r.get::<i64, _>("stp_prevented");
    let child=r.get::<Option<&str>,_>("child_id").or(r.get("maker_id")).map(|id|json!({"id":id,"state":r.get::<&str,_>("child_state"),
        "filled":fmt(r.get::<i64,_>("child_total")-r.get::<i64,_>("child_left")-r.get::<i64,_>("child_stp")),"remaining":fmt(r.get("child_left"))}));
    let mut result = json!({"seq":r.get::<i64,_>("seq").to_string(),"id":r.get::<&str,_>("working_id"),"owner":r.get::<&str,_>("owner"),
        "symbol":r.get::<&str,_>("symbol"),"wallet":r.get::<&str,_>("wallet"),"state":state,"activation":st,"side":r.get::<&str,_>("side"),
        "sizing":r.get::<&str,_>("sizing"),"specified":r.get::<Option<i64>,_>("specified").map(fmt),"actual":r.get::<Option<i64>,_>("actual").map(fmt),
        "created":r.get::<i64,_>("created_ms"),"decided":r.get::<Option<i64>,_>("ended_ms"),"feeRevision":r.get::<Option<i64>,_>("fee_revision").unwrap_or(0).to_string(),
        "reason":if st=="activated"{r.get::<Option<&str>,_>("plan_reason").unwrap_or("")}else{r.get("reason")},
        "takeProfit":json_field(r,"take_leg")?,"stopLoss":json_field(r,"stop_leg")?,"stp":r.get::<&str,_>("stp"),
        "working":{"side":r.get::<&str,_>("working_side"),"price":fmt(r.get("price")),"quantity":fmt(working),"remaining":fmt(left),
        "prevented":fmt(prevented),"filled":fmt(working-left-prevented),"state":r.get::<&str,_>("working_state"),"timeInForce":r.get::<&str,_>("time_in_force")},
        "activationFill":r.get::<Option<i64>,_>("activation_seq").map(|f|json!({"seq":f.to_string(),"price":fmt(r.get("final_price")),"at":r.get::<i64,_>("final_ms")})),
        "initialPlan":r.get::<Option<&str>,_>("plan"),"plan":r.get::<Option<&str>,_>("effective_plan"),
        "planRevision":r.get::<Option<i64>,_>("plan_revision"),"effectiveQuantity":r.get::<Option<i64>,_>("plan_quantity").map(|q|fmt(q-r.get::<i64,_>("plan_prevented"))),
        "effectiveTake":super::leg_json(r,true),"effectiveStop":super::leg_json(r,false),"winner":r.get::<Option<&str>,_>("winner"),"child":child,"canCancel":matches!(state,"waiting"|"armed"|"working"|"queued")});
    result["listRevision"] = json!(r.get::<i64, _>("list_revision").to_string());
    if let Some(qty) = r.get::<Option<i64>, _>("reduced_pending") {
        result["originalSpecified"] = result["specified"].clone();
        result["specified"] = json!(fmt(qty));
    }
    if st == "waiting" {
        result["reductionTerms"] = reductions::terms(r);
    }
    if let Some(secured) = r.get::<Option<i64>, _>("secured") {
        let distributed: bool = r.get("distributed");
        let assigned = if st == "activated" {
            r.get::<i64, _>("actual")
        } else {
            0
        };
        result["sizing"] = json!("proceeds");
        result["proceeds"] = json!({"asset":r.get::<&str,_>("symbol"),"secured":fmt(secured),
            "feeFromProceeds":fmt(r.get("income_fees")),"held":fmt(if distributed {0} else {secured}),
            "assigned":fmt(assigned),"returned":fmt(if distributed {secured-assigned} else {0}),
            "releaseMovement":r.get::<Option<i64>,_>("release_move").map(|n|n.to_string())});
    }
    if let Some(terms) = credit::Terms::from_row(r) {
        result["pendingMargin"] = terms.json();
    }
    Ok(result)
}
pub async fn detail(c: &mut SqliteConnection, id: &str) -> Result<Option<Value>> {
    let sql = format!("{} WHERE l.working_id=?", read_query());
    sqlx::query(&sql)
        .bind(id)
        .fetch_optional(c)
        .await?
        .as_ref()
        .map(row)
        .transpose()
}
pub async fn history(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<Page>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let platform = match q.scope.as_deref() {
        None | Some("mine") => false,
        Some("platform") => {
            u.admin()?;
            true
        }
        _ => return Err(bad("组合委托范围无效")),
    };
    let n = q.limit.unwrap_or(20);
    ensure((1..=100).contains(&n), "每页 1 至 100 条记录")?;
    let mut query = QueryBuilder::<Sqlite>::new(read_query());
    query.push(" WHERE 1=1");
    if !platform {
        query.push(" AND l.owner=").push_bind(&u.id);
    }
    if let Some(id) = q.id.as_deref() {
        query.push(" AND l.working_id=").push_bind(id);
    }
    if let Some(w) = q.wallet.as_deref().filter(|v| *v != "all") {
        if w == "margin" {
            query.push(" AND l.wallet=('margin:'||l.symbol)");
        } else {
            ensure(
                w == "spot" || crate::margin::Market::wallet(w).is_some(),
                "请选择现货或逐仓记录",
            )?;
            query.push(" AND l.wallet=").push_bind(w);
        }
    }
    if let Some(s) = q.symbol.as_deref() {
        ensure(BASES.contains(&s), "交易对无效")?;
        query.push(" AND l.symbol=").push_bind(s);
    }
    if let Some(cursor) = q.before {
        ensure(cursor > 0, "分页位置无效")?;
        query.push(" AND l.seq<").push_bind(cursor);
    }
    let mut rows = query
        .push(" ORDER BY l.seq DESC LIMIT ")
        .push_bind((n + 1) as i64)
        .build()
        .fetch_all(&mut *tx)
        .await?;
    if q.id.is_some() && rows.is_empty() {
        return Err(Error(StatusCode::NOT_FOUND, "没有可查询的组合委托".into()));
    }
    let next = (rows.len() > n).then(|| rows[n - 1].get::<i64, _>("seq").to_string());
    rows.truncate(n);
    let items = rows.iter().map(row).collect::<Result<Vec<_>>>()?;
    tx.commit().await?;
    Ok(Json(json!({"owner":u.id,"items":items,"next":next})))
}
