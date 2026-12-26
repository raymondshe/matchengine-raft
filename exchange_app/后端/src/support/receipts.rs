use super::*;
use crate::{auth, native_deposits, order_records};
use axum::{Json, extract::State, http::HeaderMap};
use serde::{Deserialize, Serialize};
use sqlx::sqlite::SqliteRow;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Reference {
    #[serde(rename = "type")]
    kind: String,
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    network: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    index: Option<i64>,
}
impl Reference {
    fn validate(&self) -> Result<()> {
        ensure(
            !self.id.is_empty()
                && self.id.len() <= 128
                && self
                    .id
                    .bytes()
                    .all(|x| x.is_ascii_alphanumeric() || matches!(x, b'-' | b'_' | b':')),
            "业务凭证编号无效",
        )?;
        let valid = if self.kind == "deposit_check" {
            deposit_check::parse(&self.id)?;
            self.network.is_none() && self.index.is_none()
        } else if self.kind == "deposit" {
            matches!(
                self.network.as_deref(),
                Some("ERC20" | "TRC20" | "BTC" | "BSC" | "SOL")
            ) && self.index.is_some_and(|n| {
                n >= 0 || (n == -1 && matches!(self.network.as_deref(), Some("BSC" | "ERC20")))
            })
        } else {
            matches!(
                self.kind.as_str(),
                "withdrawal"
                    | "statement"
                    | "transfer"
                    | "order"
                    | "liquidation"
                    | "convert"
                    | "perp_condition"
                    | "margin_call"
                    | "margin_topup"
                    | "xlan"
                    | "wallet_pay"
                    | "position_leverage"
                    | "earn"
                    | "position_guard"
                    | "position_reverse"
                    | "position_reduce"
                    | "outbound"
                    | "invite"
                    | "pnl_target"
                    | "reserve"
                    | "scaled"
                    | "spot_grid"
                    | "twap"
                    | "trade_cooling"
                    | "futures_income"
                    | "convert_small"
                    | "vip"
                    | "margin_exit"
                    | "wallet_repay"
                    | "margin_limit"
                    | "margin_interest"
                    | "funding_cover"
                    | "exit_ladder"
                    | "disconnect"
                    | "launchpool"
                    | "xlan_drop"
            ) && self.network.is_none()
                && self.index.is_none()
        };
        ensure(valid, "请选择有效的业务凭证")
    }
    fn subject(&self) -> &'static str {
        match self.kind.as_str() {
            "outbound" => "转出保护咨询",
            "invite" => "邀请返佣咨询",
            "pnl_target" => "合约盈亏全平咨询",
            "reserve" => "钱包冻结明细咨询",
            "scaled" => "分批委托咨询",
            "spot_grid" => "现货网格咨询",
            "twap" => "TWAP 分时委托咨询",
            "trade_cooling" => "交易冷静期咨询",
            "futures_income" => "合约收支咨询",
            "convert_small" => "小额兑换咨询",
            "position_reverse" => "合约反手咨询",
            "position_reduce" => "合约同向减仓咨询",
            "vip" => "VIP 返费咨询",
            "funding_cover" => "资金费补足咨询",
            "margin_limit" => "逐仓杠杆设置咨询",
            "margin_interest" => "逐仓利息咨询",
            "wallet_repay" => "多账户还款咨询",
            "disconnect" => "断线撤单保护咨询",
            "exit_ladder" => "分档止盈止损咨询",
            "margin_exit" => "逐仓结算咨询",
            "launchpool" => "XLAN 奖励池咨询",
            "xlan_drop" => "持币空投咨询",
            "xlan" => "星澜币手续费咨询",
            "position_guard" => "合约保护咨询",
            "earn" => "活期赚币咨询",
            "wallet_pay" => "站内收付咨询",
            "position_leverage" => "合约杠杆调整咨询",
            "statement" => "账单导出咨询",
            "margin_call" => "逐仓风险通知咨询",
            "margin_topup" => "逐仓自动补仓咨询",
            "perp_condition" => "合约条件开仓咨询",
            "convert" => "闪兑成交咨询",
            "deposit_check" => "充值未到账查询",
            "deposit" => "充值到账咨询",
            "withdrawal" => "提币进度咨询",
            "transfer" => "账户划转咨询",
            "liquidation" => "合约强平结算咨询",
            _ => "交易委托咨询",
        }
    }
    fn from_case(r: &SqliteRow) -> Self {
        let deposit = r.get::<&str, _>("kind") == "deposit";
        Self {
            kind: r.get("kind"),
            id: r.get("reference"),
            network: deposit.then(|| r.get("network")),
            index: deposit.then(|| r.get("entry")),
        }
    }
    async fn open_ticket(
        &self,
        c: &mut SqliteConnection,
        owner: &str,
    ) -> Result<Option<SqliteRow>> {
        Ok(sqlx::query("SELECT * FROM support_cases WHERE owner=? AND kind=? AND reference=? AND network=? AND entry=? AND open=1")
            .bind(owner).bind(&self.kind).bind(&self.id).bind(self.network.as_deref().unwrap_or("")).bind(self.index.unwrap_or(-1)).fetch_optional(c).await?)
    }
    async fn current(&self, c: &mut SqliteConnection, owner: &str) -> Result<Option<Value>> {
        let mut item = self.lookup(c, owner, true).await?;
        if let Some(ref mut f) = item
            && matches!(
                self.kind.as_str(),
                "deposit" | "withdrawal" | "deposit_check"
            )
            && let Some(n) = self.network.as_deref().or_else(|| f["network"].as_str())
        {
            let held:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM native_chain_holds WHERE network=?1 OR (?1='BTC' AND network='BTC-PAYOUT')) OR EXISTS(SELECT 1 FROM native_account_holds WHERE uid=?2 AND (network=?1 OR (?1='BTC' AND network='BTC-PAYOUT')))").bind(n).bind(owner).fetch_one(c).await?;
            f["chainReview"] = json!(held);
        }
        Ok(item)
    }
    async fn lookup(
        &self,
        c: &mut SqliteConnection,
        owner: &str,
        with_financial_details: bool,
    ) -> Result<Option<Value>> {
        match self.kind.as_str() {
            "deposit_check" => deposit_check::card(c, owner, &self.id).await,
            "outbound" => crate::outbound::card(c, owner, &self.id).await,
            "invite" => crate::invite::receipt(c, owner, &self.id).await,
            "pnl_target" => crate::position_close_all::targets::card(c, owner, &self.id).await,
            "reserve" => crate::portfolio::card(c, owner, &self.id).await,
            "scaled" => crate::scaled::card(c, owner, &self.id).await,
            "spot_grid" => crate::grid::card(c, owner, &self.id).await,
            "twap" => crate::twap::card(c, owner, &self.id).await,
            "trade_cooling" => crate::cooling::card(c, owner, &self.id).await,
            "futures_income" => crate::futures_pnl::support_card(c, owner, &self.id).await,
            "convert_small" => crate::convert::small::support_card(c, owner, &self.id).await,
            "position_reduce" => {
                crate::position_margin::reduce::support_card(c, owner, &self.id).await
            }
            "position_reverse" => {
                crate::position_margin::reverse::support_card(c, owner, &self.id).await
            }
            "vip" => crate::trade::commissions::vip::receipt(c, owner, &self.id).await,
            "xlan" => crate::trade::commissions::xlan::receipt(c, owner, &self.id).await,
            "disconnect" => crate::disconnect::support_card(c, owner, &self.id).await,
            "exit_ladder" => crate::position_exits::ladder::support_card(c, owner, &self.id).await,
            "funding_cover" => crate::funding_cover::support_card(c, owner, &self.id).await,
            "margin_limit" => crate::margin::limits::support_card(c, owner, &self.id).await,
            "margin_interest" => crate::margin::interest::support_card(c, owner, &self.id).await,
            "wallet_repay" => crate::margin::wallet_repay::support_card(c, owner, &self.id).await,
            "margin_exit" => crate::margin::exit::support_card(c, owner, &self.id).await,
            "launchpool" => crate::launchpool::support_card(c, owner, &self.id).await,
            "xlan_drop" => crate::xlan_drop::support_card(c, owner, &self.id).await,
            "position_guard" => {
                crate::position_margin::guard::support_card(c, owner, &self.id).await
            }
            "earn" => crate::earn::support_card(c, owner, &self.id).await,
            "wallet_pay" => crate::wallet_pay::support_card(c, owner, &self.id).await,
            "position_leverage" => {
                crate::position_margin::leverage::support_card(c, owner, &self.id).await
            }
            "statement" => crate::statements::support_card(c, owner, &self.id).await,
            "margin_call" => crate::margin::calls::support_card(c, owner, &self.id).await,
            "margin_topup" => crate::margin::topup::support_card(c, owner, &self.id).await,
            "perp_condition" => {
                crate::perp_conditions::reports::support_card(c, owner, &self.id).await
            }
            "convert" => {
                let row = sqlx::query("SELECT * FROM convert_fills WHERE owner=? AND id=?")
                    .bind(owner)
                    .bind(&self.id)
                    .fetch_optional(c)
                    .await?;
                Ok(row.map(|r|json!({"asset":r.get::<&str,_>("target"),"amount":fmt(r.get("receive")),"state":"converted","created":r.get::<i64,_>("booked_ms")/1000,
                    "paidAsset":r.get::<&str,_>("source"),"paidAmount":fmt(r.get("pay")),"payWallet":r.get::<&str,_>("pay_wallet"),"receiveWallet":r.get::<&str,_>("receive_wallet"),
                    "spreadBps":r.get::<i64,_>("spread_bps"),"mode":r.get::<&str,_>("mode"),"quote":r.get::<Option<String>,_>("quote_id"),"plan":r.get::<Option<String>,_>("plan")})))
            }
            "liquidation" => crate::perp_insurance::support_card(c, &self.id, owner).await,
            // A signed historical support card is checked against its original owner
            // and immutable order fields. Later quota and pricing views may not exist.
            "order" if !with_financial_details => Ok(sqlx::query(
                "SELECT symbol AS asset,created,wallet,side,venue FROM orders WHERE id=? AND uid=?",
            )
            .bind(&self.id)
            .bind(owner)
            .fetch_optional(c)
            .await?
            .map(row)),
            "order" => {
                let r = sqlx::query(&format!(
                    "{} WHERE o.id=? AND o.uid=?",
                    order_records::REPORT
                ))
                .bind(&self.id)
                .bind(owner)
                .fetch_optional(&mut *c)
                .await?;
                let Some(r) = r else { return Ok(None) };
                Ok(Some({
                    let d = order_records::details(&r)?;
                    let mut card = json!({"asset":d["symbol"],"amount":d["quantity"],"state":d["state"],"created":d["created"],"wallet":d["wallet"],
                      "side":d["side"],"venue":d["venue"],"orderType":d["type"],"price":d["price"],"filled":d["filled"],"remaining":d["remaining"],"prevented":d["preventedQuantity"]});
                    if d["iceberg"].is_object() {
                        card["iceberg"] = d["iceberg"].clone();
                        card["iceberg"]["refills"] =
                            crate::trade::iceberg::refills(c, &self.id).await?;
                    }
                    if let Some(peg) = d.get("spotPeg") {
                        card["spotPeg"] = peg.clone();
                        card["pegRevision"] = d["pegRevision"].clone();
                    }
                    if with_financial_details
                        && let Some(q) = crate::trade::balance_size::detail(c, &self.id).await?
                    {
                        card["balanceSizing"] = q;
                    }
                    if with_financial_details
                        && let Some(origin) = order_records::drawings::detail(c, &self.id).await?
                    {
                        card["drawingOrigin"] = origin;
                    }
                    if with_financial_details
                        && d["venue"] == "spot"
                        && d["type"] == "market"
                        && let Some(q) = crate::trade::quote_market::detail(c, &self.id).await?
                    {
                        card["quoteOrder"] = q;
                    }
                    if with_financial_details
                        && d["wallet"]
                            .as_str()
                            .and_then(crate::margin::Market::wallet)
                            .is_some()
                        && let Some(terms) =
                            crate::spot_conditions::credit::order_receipt(c, owner, &self.id, false)
                                .await?
                    {
                        card["marginCondition"] = terms;
                    }
                    if with_financial_details && d["venue"] == "perp" && d["intent"] == "close" {
                        let filled = r.get::<i64, _>("quantity")
                            - r.get::<i64, _>("remaining")
                            - r.get::<i64, _>("stp_prevented");
                        card["closeSettlement"] =
                            crate::perp_close::summary(c, None, &self.id, filled).await?;
                    }
                    if d["timeInForce"] == "GTD" {
                        card["goodTillDate"] = d["goodTillDate"].clone();
                        if !d["expiry"].is_null() {
                            card["expiry"] = d["expiry"].clone();
                        }
                    }
                    if !d["priceMatch"].is_null() {
                        card["priceMatch"] = d["priceMatch"].clone();
                    }
                    if d["commission"]["revision"] != "0" {
                        card["commission"] = d["commission"].clone();
                        if d["filled"] != "0"
                            && let Some(costs) =
                                crate::trade::commissions::costs::order_receipt(c, owner, &self.id)
                                    .await?
                        {
                            card["feeCosts"] = costs;
                        }
                    }
                    card
                }))
            }
            "withdrawal" => {
                let r=sqlx::query("SELECT asset,network,amount,fee,state,tx_hash,created,updated FROM withdrawals WHERE uid=? AND id=?")
                    .bind(owner).bind(&self.id).fetch_optional(c).await?;
                Ok(r.map(|r|json!({"asset":r.get::<&str,_>("asset"),"network":r.get::<&str,_>("network"),"amount":fmt(r.get("amount")),"fee":fmt(r.get("fee")),
                    "state":r.get::<&str,_>("state"),"txHash":r.get::<&str,_>("tx_hash"),"created":r.get::<i64,_>("created"),"updated":r.get::<i64,_>("updated")})))
            }
            "transfer" => {
                let rows=sqlx::query("SELECT reason,wallet,asset,free_delta,held_delta,created FROM movements WHERE uid=? AND ref=? AND reason IN ('账户划出','账户划入') ORDER BY seq LIMIT 3")
                    .bind(owner).bind(&self.id).fetch_all(c).await?;
                if rows.is_empty() {
                    return Ok(None);
                }
                let [from, to] = rows.as_slice() else {
                    return Err(bad("划转的两侧流水待核对"));
                };
                let amount: i64 = to.get("free_delta");
                ensure(
                    amount > 0
                        && from.get::<&str, _>("reason") == "账户划出"
                        && to.get::<&str, _>("reason") == "账户划入"
                        && from.get::<i64, _>("free_delta") == -amount
                        && from.get::<i64, _>("held_delta") == 0
                        && to.get::<i64, _>("held_delta") == 0
                        && from.get::<&str, _>("wallet") != to.get::<&str, _>("wallet")
                        && from.get::<&str, _>("asset") == to.get::<&str, _>("asset"),
                    "划转的两侧流水不一致",
                )?;
                Ok(Some(
                    json!({"asset":to.get::<&str,_>("asset"),"amount":fmt(amount),"state":"transferred","created":to.get::<i64,_>("created"),"from":from.get::<&str,_>("wallet"),"to":to.get::<&str,_>("wallet")}),
                ))
            }
            "deposit" => {
                let network = self.network.as_deref().ok_or_else(|| bad("缺少充值网络"))?;
                let index = self.index.ok_or_else(|| bad("缺少链上记录序号"))?;
                native_deposits::owner_receipt(c, owner, network, &self.id, index).await
            }
            _ => Err(bad("不支持的业务凭证")),
        }
    }
}
// A lock can shrink, settle or be released after a ticket is opened. Bind
// its initial amount to this owner and ticket, independently of its live state.
const RESERVE_DOMAIN: &[u8] = b"support/reserve/snapshot/v1";
const DEPOSIT_CHECK_DOMAIN: &[u8] = b"support/deposit-check/snapshot/v1";
const FEE_DOMAIN: &[u8] = b"support/order/fee-costs/v1";
async fn snapshot_key(c: &mut SqliteConnection, domain: &[u8]) -> Result<ring::hmac::Key> {
    use ring::hmac;
    let secret: Vec<u8> =
        sqlx::query_scalar("SELECT secret FROM market_cursor_key WHERE singleton=1")
            .fetch_one(c)
            .await?;
    let root = hmac::Key::new(hmac::HMAC_SHA256, &secret);
    let scoped = hmac::sign(&root, domain);
    Ok(hmac::Key::new(hmac::HMAC_SHA256, scoped.as_ref()))
}
fn evidence(ticket: &str, owner: &str, id: &str, recorded: i64, facts: &Value) -> String {
    json!([ticket, owner, id, recorded, facts]).to_string()
}
async fn snapshot(c: &mut SqliteConnection, row: &SqliteRow) -> Result<Value> {
    let invalid = || bad("咨询凭证快照待核对");
    let mut facts: Value = serde_json::from_str(row.get("snapshot")).map_err(|_| invalid())?;
    if row.get::<&str, _>("kind") == "deposit_check" {
        ensure(
            row.get::<&str, _>("network").is_empty() && row.get::<i64, _>("entry") == -1,
            "充值查询凭证格式无效",
        )?;
        let tag = facts
            .as_object_mut()
            .and_then(|o| o.remove("checkProof"))
            .ok_or_else(invalid)?;
        let bytes = hex::decode(tag.as_str().ok_or_else(invalid)?).map_err(|_| invalid())?;
        let proof = evidence(
            row.get("ticket"),
            row.get("owner"),
            row.get("reference"),
            row.get("recorded"),
            &facts,
        );
        ring::hmac::verify(
            &snapshot_key(c, DEPOSIT_CHECK_DOMAIN).await?,
            proof.as_bytes(),
            &bytes,
        )
        .map_err(|_| invalid())?;
    } else {
        ensure(facts.get("checkProof").is_none(), "充值查询凭证类型不符")?;
    }
    if row.get::<&str, _>("kind") == "reserve" {
        let tag = facts
            .as_object_mut()
            .and_then(|o| o.remove("reserveProof"))
            .ok_or_else(invalid)?;
        let bytes = hex::decode(tag.as_str().ok_or_else(invalid)?).map_err(|_| invalid())?;
        let proof = evidence(
            row.get("ticket"),
            row.get("owner"),
            row.get("reference"),
            row.get("recorded"),
            &facts,
        );
        ring::hmac::verify(
            &snapshot_key(c, RESERVE_DOMAIN).await?,
            proof.as_bytes(),
            &bytes,
        )
        .map_err(|_| invalid())?;
    } else {
        ensure(
            facts.get("reserveProof").is_none(),
            "冻结凭证与业务类型不符",
        )?;
    }
    // Older orders can have neither field. Never present unauthenticated
    // historical costs, or reuse a proof for another owner, case or order.
    if facts.get("feeCosts").is_some() || facts.get("feeProof").is_some() {
        ensure(
            row.get::<&str, _>("kind") == "order" && facts["feeCosts"].is_object(),
            "手续费与业务凭证不符",
        )?;
        let tag = facts
            .as_object_mut()
            .and_then(|o| o.remove("feeProof"))
            .ok_or_else(invalid)?;
        let bytes = hex::decode(tag.as_str().ok_or_else(invalid)?).map_err(|_| invalid())?;
        let data = evidence(
            row.get("ticket"),
            row.get("owner"),
            row.get("reference"),
            row.get("recorded"),
            &facts,
        );
        ring::hmac::verify(&snapshot_key(c, FEE_DOMAIN).await?, data.as_bytes(), &bytes)
            .map_err(|_| invalid())?;
    }
    Ok(facts)
}
pub async fn preview(
    State(app): State<App>,
    h: HeaderMap,
    Json(data): Json<Value>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    ensure(u.role == "customer", "仅顾客可从本人凭证发起咨询")?;
    let key: Reference = serde_json::from_value(data).map_err(|_| bad("业务凭证格式无效"))?;
    key.validate()?;
    if key.kind == "deposit_check" {
        auth::rate(&app, format!("deposit-check:{}", u.id), 60)?;
    }
    let current = key.current(&mut tx, &u.id).await?;
    if key.kind == "deposit_check" {
        ensure(current.is_some(), "请先在充币页领取该网络的专属地址")?;
    }
    let opened = key.open_ticket(&mut tx, &u.id).await?;
    ensure(
        current.is_some() || opened.is_some(),
        "没有可咨询的本人凭证",
    )?;
    if key.kind == "reserve" && opened.is_none() {
        ensure(
            current.as_ref().is_some_and(|v| v["state"] == "reserved"),
            "该笔冻结已结束，请刷新资产明细",
        )?;
    }
    let at_open = if let Some(row) = &opened {
        Some(snapshot(&mut tx, row).await?)
    } else {
        None
    };
    Ok(Json(
        json!({"owner":u.id,"key":key,"subject":key.subject(),"current":current,"initial":at_open,
        "ticket":opened.as_ref().map(|r|r.get::<&str,_>("ticket"))}),
    ))
}
pub async fn start(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    ensure(u.role == "customer", "仅顾客可从本人凭证发起咨询")?;
    let key: Reference =
        serde_json::from_value(v["receipt"].clone()).map_err(|_| bad("业务凭证格式无效"))?;
    key.validate()?;
    let body = text(v, "body", 3000)?;
    if let Some(opened) = key.open_ticket(c, &u.id).await? {
        if matches!(key.kind.as_str(), "reserve" | "order" | "deposit_check") {
            snapshot(c, &opened).await?;
        }
        let ticket = opened.get::<&str, _>("ticket");
        let seq = insert(c, ticket, &u.id, body).await?;
        return Ok(json!({"id":ticket,"seq":seq,"reused":true}));
    }
    let mut facts = key
        .current(c, &u.id)
        .await?
        .ok_or_else(|| bad("没有可咨询的本人凭证"))?;
    ensure(
        key.kind != "reserve" || facts["state"] == "reserved",
        "该笔冻结已结束，请刷新资产明细",
    )?;
    let ticket = new_ticket(c, u, key.subject(), body, "").await?;
    let recorded = now_ms();
    if key.kind == "reserve" {
        let data = evidence(&ticket, &u.id, &key.id, recorded, &facts);
        facts["reserveProof"] = json!(hex::encode(
            ring::hmac::sign(&snapshot_key(c, RESERVE_DOMAIN).await?, data.as_bytes()).as_ref()
        ));
    }
    if key.kind == "deposit_check" {
        let data = evidence(&ticket, &u.id, &key.id, recorded, &facts);
        facts["checkProof"] = json!(hex::encode(
            ring::hmac::sign(
                &snapshot_key(c, DEPOSIT_CHECK_DOMAIN).await?,
                data.as_bytes()
            )
            .as_ref()
        ));
    }
    if key.kind == "order" && facts["feeCosts"].is_object() {
        let data = evidence(&ticket, &u.id, &key.id, recorded, &facts);
        facts["feeProof"] = json!(hex::encode(
            ring::hmac::sign(&snapshot_key(c, FEE_DOMAIN).await?, data.as_bytes()).as_ref()
        ));
    }
    sqlx::query("INSERT INTO support_cases(ticket,owner,kind,reference,network,entry,open,snapshot,recorded) VALUES(?,?,?,?,?,?,1,?,?)")
        .bind(&ticket).bind(&u.id).bind(key.kind).bind(key.id).bind(key.network.unwrap_or_default()).bind(key.index.unwrap_or(-1)).bind(facts.to_string()).bind(recorded).execute(c).await?;
    Ok(json!({"id":ticket,"reused":false}))
}
pub async fn for_ticket(c: &mut SqliteConnection, t: &str, owner: &str) -> Result<Option<Value>> {
    let Some(r) = sqlx::query("SELECT * FROM support_cases WHERE ticket=? AND owner=?")
        .bind(t)
        .bind(owner)
        .fetch_optional(&mut *c)
        .await?
    else {
        return Ok(None);
    };
    let key = Reference::from_case(&r);
    let current = key.current(c, owner).await?;
    Ok(Some(
        json!({"key":key,"initial":snapshot(c,&r).await?,"current":current,"recordedAt":r.get::<i64,_>("recorded")}),
    ))
}

pub(super) async fn audit(c: &mut SqliteConnection) -> Result<i64> {
    let mut last = 0;
    let mut issues = 0;
    loop {
        let rows=sqlx::query("SELECT sc.*,sc.rowid ordinal,t.uid customer,t.state ticket_state,t.linked c2c FROM support_cases sc JOIN tickets t ON t.id=sc.ticket WHERE sc.rowid>? ORDER BY sc.rowid LIMIT 100")
            .bind(last).fetch_all(&mut *c).await?;
        if rows.is_empty() {
            return Ok(issues);
        }
        for r in rows {
            last = r.get("ordinal");
            let key = Reference::from_case(&r);
            let initial = snapshot(c, &r).await?;
            let owner = r.get::<&str, _>("owner");
            let source = key.lookup(c, owner, false).await?;
            let valid_settlement = initial["closeSettlement"].is_null()
                || (key.kind == "order"
                    && crate::perp_close::snapshot_matches(c, &key.id, &initial).await?);
            let valid_credit = initial["marginCondition"].is_null()
                || (key.kind == "order"
                    && crate::spot_conditions::credit::order_receipt(c, owner, &key.id, false)
                        .await?
                        .as_ref()
                        == Some(&initial["marginCondition"]));
            let valid_quote = initial["quoteOrder"].is_null()
                || (key.kind == "order"
                    && crate::trade::quote_market::detail(c, &key.id)
                        .await?
                        .as_ref()
                        == Some(&initial["quoteOrder"]));
            let valid_size = initial["balanceSizing"].is_null()
                || (key.kind == "order"
                    && crate::trade::balance_size::detail(c, &key.id)
                        .await?
                        .as_ref()
                        == Some(&initial["balanceSizing"]));
            let valid_drawing = initial["drawingOrigin"].is_null()
                || (key.kind == "order"
                    && order_records::drawings::detail(c, &key.id).await?.as_ref()
                        == Some(&initial["drawingOrigin"]));
            let valid = valid_quote
                && valid_drawing
                && valid_size
                && valid_settlement
                && valid_credit
                && key.validate().is_ok()
                && owner == r.get::<&str, _>("customer")
                && r.get::<&str, _>("c2c").is_empty()
                && r.get::<bool, _>("open") == (r.get::<&str, _>("ticket_state") == "open")
                && initial["state"].is_string()
                && initial["asset"].is_string()
                && initial["amount"].is_string()
                && match source {
                    Some(current) => {
                        [
                            "asset", "created", "network", "from", "to", "wallet", "side", "venue",
                        ]
                        .iter()
                        .all(|k| current[*k] == initial[*k])
                            && (!matches!(
                                key.kind.as_str(),
                                "convert"
                                    | "margin_topup"
                                    | "margin_call"
                                    | "xlan"
                                    | "wallet_pay"
                                    | "position_leverage"
                                    | "earn"
                                    | "position_guard"
                                    | "launchpool"
                                    | "xlan_drop"
                                    | "margin_exit"
                                    | "wallet_repay"
                                    | "margin_limit"
                                    | "margin_interest"
                                    | "vip"
                                    | "invite"
                                    | "position_reverse"
                                    | "position_reduce"
                                    | "convert_small"
                                    | "futures_income"
                                    | "trade_cooling"
                                    | "outbound"
                            ) || current == initial)
                            && (key.kind != "funding_cover" || current == initial || {
                                // An authorization may have settled after the ticket was opened.
                                let mut armed = current.clone();
                                armed["state"] = json!("armed");
                                armed["amount"] = json!("0");
                                for field in [
                                    "closedMs",
                                    "period",
                                    "periodState",
                                    "ratePercent",
                                    "mark",
                                    "expected",
                                    "debit",
                                    "credit",
                                ] {
                                    armed[field] = Value::Null;
                                }
                                armed == initial
                            })
                            && (key.kind != "disconnect"
                                || (current["amount"] == initial["amount"]
                                    && current["seconds"] == initial["seconds"]
                                    && (initial["state"] == "armed" || current == initial)))
                            && (key.kind != "exit_ladder"
                                || ["amount", "workingType", "levels"]
                                    .iter()
                                    .all(|k| current[*k] == initial[*k]))
                            && (key.kind != "pnl_target"
                                || ["source", "profit", "loss", "expiry"]
                                    .iter()
                                    .all(|k| current[*k] == initial[*k]))
                            && (key.kind != "scaled"
                                || ["lower", "upper", "parts", "intent"]
                                    .iter()
                                    .all(|k| current[*k] == initial[*k]))
                            && (key.kind != "spot_grid"
                                || ["lower", "upper", "grids", "rounds"]
                                    .iter()
                                    .all(|k| current[*k] == initial[*k]))
                            && (key.kind != "twap"
                                || ["parts", "intent", "price"]
                                    .iter()
                                    .all(|k| current[*k] == initial[*k]))
                            && (key.kind != "perp_condition"
                                || [
                                    "termsDigest",
                                    "workingType",
                                    "direction",
                                    "triggerPrice",
                                    "quantity",
                                    "leverage",
                                    "timeInForce",
                                    "price",
                                    "priceMatch",
                                    "protectionBps",
                                    "type",
                                    "reference",
                                ]
                                .iter()
                                .all(|k| current[*k] == initial[*k]))
                            && (key.kind != "reserve"
                                || (["source", "symbol"]
                                    .iter()
                                    .all(|k| current[*k] == initial[*k])
                                    && initial["state"] == "reserved"
                                    && initial["amount"]
                                        .as_str()
                                        .and_then(|v| fixed(v).ok())
                                        .is_some()))
                            && (key.kind != "deposit_check"
                                || (initial["txid"] == current["txid"]
                                    && initial["matched"].as_u64() <= current["matched"].as_u64()))
                            && (matches!(
                                key.kind.as_str(),
                                "order" | "reserve" | "funding_cover" | "deposit_check"
                            ) || current["amount"] == initial["amount"])
                            && (key.kind != "statement"
                                || ["kind", "account", "asset", "startDate", "endDate", "zone"]
                                    .iter()
                                    .all(|k| current["statement"][*k] == initial["statement"][*k]))
                    }
                    None => {
                        key.kind == "withdrawal"
                            && initial["state"] == "verify"
                            && !sqlx::query_scalar::<_, bool>(
                                "SELECT EXISTS(SELECT 1 FROM withdrawals WHERE id=?)",
                            )
                            .bind(&key.id)
                            .fetch_one(&mut *c)
                            .await?
                    }
                };
            issues += i64::from(!valid);
        }
    }
}
