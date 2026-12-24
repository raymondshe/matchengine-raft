use super::*;
use futures_util::TryStreamExt;
use std::path::Path as FilePath;

pub async fn audit(c: &mut SqliteConnection) -> Result<Value> {
    let present: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='spot_order_lists')",
    )
    .fetch_one(&mut *c)
    .await?;
    let (mut count, mut errors, mut issues) = (0u64, 0u64, Vec::new());
    if present {
        let has: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='spot_condition_peg_legs')",
        )
        .fetch_one(&mut *c)
        .await?;
        let fields = if has {
            super::super::pegs::COLUMNS
        } else {
            "NULL take_peg,NULL stop_peg"
        };
        let has_trail: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='spot_trail_legs')",
        )
        .fetch_one(&mut *c)
        .await?;
        let trails = if has_trail {
            super::super::trailing::COLUMNS
        } else {
            "NULL trail_state"
        };
        let proceeds: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='spot_list_proceeds')",
        )
        .fetch_one(&mut *c)
        .await?;
        let escrow = if proceeds {
            "(SELECT secured FROM spot_list_proceeds WHERE working_id=l.working_id)"
        } else {
            "NULL"
        };
        let reductions:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='spot_list_reductions' AND type='table')").fetch_one(&mut *c).await?;
        let effective = if reductions {
            "(SELECT next_size FROM spot_list_reductions WHERE working_id=l.working_id AND leg='pending' ORDER BY seq DESC LIMIT 1)"
        } else {
            "NULL"
        };
        let select=format!("SELECT {fields},{trails},{escrow} secured,{effective} reduced_pending,l.*,o.uid,o.wallet parent_wallet,o.symbol parent_symbol,o.side parent_side,o.quantity,o.remaining,o.stp_prevented,o.state os,
            req.owner request_owner,cmd.result acknowledgement,p.stp_mode child_stp_mode,
            p.take_kind,p.take_price,p.take_trigger,p.take_tif,p.stop_kind,p.stop_price,p.stop_trigger,p.stop_tif,
            f.buy,f.sell,f.price,p.uid child_owner,p.side child_side,p.symbol child_symbol,p.wallet child_wallet,p.reference_seq,p.reference_price,p.quantity child_quantity,
            COALESCE(pf.revision,0) child_fee,COALESCE(wf.revision,0) parent_fee,wf.paid,
            (SELECT old_total FROM spot_condition_reductions WHERE plan=p.id ORDER BY seq LIMIT 1) original_child,
            (SELECT seq FROM fills WHERE buy=l.working_id ORDER BY seq DESC LIMIT 1) last_buy,
            (SELECT seq FROM fills WHERE sell=l.working_id ORDER BY seq DESC LIMIT 1) last_sell
            FROM spot_order_lists l LEFT JOIN orders o ON o.id=l.working_id LEFT JOIN fills f ON f.seq=l.activation_seq
            LEFT JOIN spot_plans p ON p.id=l.plan LEFT JOIN trade_spot_plan_fees pf ON pf.plan=p.id LEFT JOIN trade_order_fees wf ON wf.order_id=o.id
            LEFT JOIN spot_list_requests req ON req.working_id=l.working_id LEFT JOIN commands cmd ON cmd.uid=req.owner AND cmd.nonce=req.nonce");
        let mut rows = sqlx::query(&select).fetch(&mut *c);
        while let Some(r) = rows.try_next().await? {
            count += 1;
            let id = r.get::<&str, _>("working_id");
            let owner = r.get::<&str, _>("owner");
            let wallet = r.get::<&str, _>("wallet");
            let sym = r.get::<&str, _>("symbol");
            let side = r.get::<&str, _>("side");
            let status = r.get::<&str, _>("state");
            let os = r.get::<Option<&str>, _>("os");
            let activation = r.get::<Option<i64>, _>("activation_seq");
            let after = matches!(status, "activated" | "rejected");
            let fee = r.get::<Option<i64>, _>("fee_revision").unwrap_or(0);
            let amount = r.get::<Option<i64>, _>("actual");
            let step = trade::quantity_step("spot", sym);
            let secured = r.get::<Option<i64>, _>("secured");
            let expected = secured
                .map(|n| n / step * step)
                .or(r.get::<Option<i64>, _>("reduced_pending"))
                .or(r.get::<Option<i64>, _>("specified"))
                .or_else(|| {
                    let total = r.get::<Option<i64>, _>("quantity")?;
                    let paid = r
                        .get::<Option<&str>, _>("paid")
                        .unwrap_or("0")
                        .parse::<i64>()
                        .ok()?;
                    (0..=total)
                        .contains(&paid)
                        .then(|| (total - paid) / step * step)
                });
            let ack = r
                .get::<Option<&str>, _>("acknowledgement")
                .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                .unwrap_or(Value::Null);
            let original = &ack["followUp"];
            let leg_matches = |key: &str, col: &str, take: bool| -> bool {
                let Ok(saved) = json_field(&r, col) else {
                    return false;
                };
                if original[key] != saved {
                    return false;
                }
                if status != "activated" {
                    return true;
                }
                let Some(mut child) = crate::spot_conditions::leg_json(&r, take) else {
                    return saved.is_null();
                };
                if let Some(obj) = child.as_object_mut() {
                    obj.remove("reservePrice");
                    if obj["price"].is_null() {
                        obj.remove("price");
                    }
                    if obj["execution"] != "limit" {
                        obj.remove("timeInForce");
                    }
                    if obj["trigger"].is_null() {
                        obj.remove("trigger");
                    }
                }
                child == saved
            };
            let valid = original["id"] == id
                && ack["id"] == id
                && original["owner"] == owner
                && original["wallet"] == wallet
                && original["symbol"] == sym
                && original["sizing"]
                    == if secured.is_some() {
                        "proceeds"
                    } else {
                        r.get::<&str, _>("sizing")
                    }
                && original["specified"] == json!(r.get::<Option<i64>, _>("specified").map(fmt))
                && original["stp"] == r.get::<&str, _>("stp")
                && original["side"] == side
                && leg_matches("takeProfit", "take_leg", true)
                && leg_matches("stopLoss", "stop_leg", false)
                && (status != "activated"
                    || r.get::<Option<&str>, _>("child_stp_mode") == Some(r.get("stp")))
                && r.get::<Option<&str>, _>("request_owner") == Some(owner)
                && r.get::<Option<&str>, _>("uid") == Some(owner)
                && r.get::<Option<&str>, _>("parent_wallet") == Some(wallet)
                && r.get::<Option<&str>, _>("parent_symbol") == Some(sym)
                && r.get::<Option<&str>, _>("parent_side")
                    == Some(if side == "sell" { "buy" } else { "sell" })
                && fee == r.get::<i64, _>("parent_fee")
                && match status {
                    "waiting" => os == Some("open"),
                    "cancelled" => {
                        os != Some("open")
                            && (os != Some("filled") || r.get::<i64, _>("stp_prevented") > 0)
                    }
                    "activated" | "rejected" => {
                        os == Some("filled")
                            && r.get::<i64, _>("remaining") == 0
                            && r.get::<i64, _>("stp_prevented") == 0
                            && amount == expected
                            && expected.is_some()
                    }
                    _ => false,
                }
                && (!after
                    || (activation.is_some()
                        && activation
                            == if side == "sell" {
                                r.get("last_buy")
                            } else {
                                r.get("last_sell")
                            }))
                && (status != "activated"
                    || (r.get::<Option<&str>, _>("child_owner") == Some(owner)
                        && r.get::<Option<&str>, _>("child_side") == Some(side)
                        && r.get::<Option<&str>, _>("child_wallet") == Some(wallet)
                        && r.get::<Option<&str>, _>("child_symbol") == Some(sym)
                        && r.get::<Option<i64>, _>("reference_seq") == activation
                        && r.get::<Option<i64>, _>("reference_price")
                            == r.get::<Option<i64>, _>("price")
                        && r.get::<Option<i64>, _>("original_child")
                            .or(r.get("child_quantity"))
                            == amount
                        && r.get::<i64, _>("child_fee") == fee));
            if !valid {
                errors += 1;
                if issues.len() < 30 {
                    issues
                        .push(json!({"id":id,"issue":"主单、启用成交、后续数量或费用凭证不一致"}));
                }
            }
        }
        drop(rows);
        if reductions {
            super::reductions::check(c, &mut errors, &mut issues).await?;
        }
        if proceeds {
            let mut invalid =
                sqlx::query_scalar::<_, String>(include_str!("proceeds_audit.sql")).fetch(&mut *c);
            while let Some(id) = invalid.try_next().await? {
                errors += 1;
                if issues.len() < 30 {
                    issues
                        .push(json!({"id":id,"issue":"组合逐笔锁定、手续费来源或结转流水不一致"}));
                }
            }
        }
    }
    if present {
        let mut invalid=sqlx::query_scalar::<_,String>("SELECT l.working_id FROM spot_order_lists l WHERE l.state='activated' AND NOT EXISTS(
            SELECT 1 FROM spot_list_versions v WHERE v.working_id=l.working_id AND v.revision=1 AND v.plan=l.plan)
          UNION ALL SELECT v.working_id FROM spot_list_versions v JOIN spot_order_lists l USING(working_id) LEFT JOIN spot_plans p ON p.id=v.plan
          LEFT JOIN spot_list_versions old ON old.working_id=v.working_id AND old.revision=v.revision-1
          WHERE p.id IS NULL OR l.state<>'activated' OR p.uid<>l.owner OR p.wallet<>l.wallet OR p.symbol<>l.symbol OR p.side<>l.side
           OR (v.revision=1 AND (v.plan<>l.plan OR p.replaces IS NOT NULL))
           OR (v.revision>1 AND (old.plan IS NULL OR p.replaces IS NOT old.plan))
          UNION ALL SELECT v.working_id FROM spot_list_versions v JOIN spot_plans replacement ON replacement.replaces=v.plan
          WHERE NOT EXISTS(SELECT 1 FROM spot_list_versions x WHERE x.plan=replacement.id AND x.working_id=v.working_id AND x.revision=v.revision+1)").fetch(&mut *c);
        while let Some(id) = invalid.try_next().await? {
            errors += 1;
            if issues.len() < 30 {
                issues.push(json!({"id":id,"issue":"后续条件版本或替换关系缺失"}));
            }
        }
    }
    let requests:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='spot_list_requests' AND type='table')").fetch_one(&mut *c).await?;
    if requests {
        let sql = if present {
            "SELECT req.working_id FROM spot_list_requests req LEFT JOIN spot_order_lists l ON l.working_id=req.working_id WHERE l.seq IS NULL"
        } else {
            "SELECT working_id FROM spot_list_requests"
        };
        let mut orphans = sqlx::query_scalar::<_, String>(sql).fetch(c);
        while let Some(id) = orphans.try_next().await? {
            errors += 1;
            if issues.len() < 30 {
                issues.push(json!({"id":id,"issue":"组合受理回执缺少工作单记录"}))
            }
        }
    }
    Ok(json!({"lists":count,"mismatches":errors,"issues":issues}))
}
pub async fn cli(path: &FilePath) -> Result<()> {
    use sqlx::sqlite::SqliteConnectOptions;
    let mut c =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path).read_only(true))
            .await?;
    let mut tx = c.begin().await?;
    let out = audit(&mut tx).await?;
    tx.commit().await?;
    println!("{}", out);
    ensure(out["mismatches"] == 0, "成交后条件委托对账存在差异")
}
