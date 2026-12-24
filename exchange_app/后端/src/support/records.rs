use super::*;
use crate::auth;
use axum::{
    Json,
    extract::{Query, State, rejection::QueryRejection},
    http::HeaderMap,
};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Records {
    #[serde(rename = "type")]
    kind: String,
    reference: Option<String>,
    before: Option<String>,
    limit: Option<usize>,
}
pub async fn records(
    State(app): State<App>,
    h: HeaderMap,
    params: std::result::Result<Query<Records>, QueryRejection>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    ensure(u.role == "customer", "仅可从本人的业务记录发起咨询")?;
    let Query(q) = params.map_err(|_| bad("业务记录查询参数无效"))?;
    let size = q.limit.unwrap_or(20);
    ensure((1..=100).contains(&size), "业务记录页大小无效")?;
    let search = q.reference.as_deref().unwrap_or("");
    ensure(
        search.len() <= 128
            && search
                .bytes()
                .all(|v| v.is_ascii_alphanumeric() || matches!(v, b'-' | b'_' | b':')),
        "请输入完整业务编号或交易哈希",
    )?;
    let audience = format!("records/{}/{}", q.kind, search);
    let (water, before) = if let Some(b) = &q.before {
        inbox::parse(&app.market_cursor_key, &u, &audience, b)?
    } else {
        (i64::MAX, i64::MAX)
    };
    let (table, fields, filter, key_col) = match q.kind.as_str() {
        "outbound" => (
            "outbound_rules",
            "seq,id,'' network,-1 entry,asset,revision*100000000 amount,action state,created,'funding' wallet",
            "uid=?1",
            "id",
        ),
        "invite" => (
            "invite_credits",
            "seq,id,'' network,-1 entry,asset,amount,state,at_ms/1000 created,'funding' wallet",
            "uid=?1",
            "id",
        ),
        "pnl_target" => (
            "pnl_targets",
            "seq,id,'' network,-1 entry,'份' asset,100000000 amount,state,created_ms/1000 created,'futures' wallet",
            "uid=?1",
            "id",
        ),
        "deposit_check" | "reserve" => ("", "", "", ""), // multi-source query below
        "scaled" => (
            "scaled_summary",
            "seq,id,'' network,-1 entry,symbol asset,quantity amount,state,created_ms/1000 created,wallet",
            "uid=?1",
            "id",
        ),
        "spot_grid" => (
            "spot_grids",
            "seq,id,'' network,-1 entry,symbol asset,quantity amount,state,created_ms/1000 created,'spot' wallet",
            "uid=?1",
            "id",
        ),
        "twap" => (
            "twap_plans",
            "seq,id,'' network,-1 entry,symbol asset,quantity amount,state,created_ms/1000 created,wallet",
            "uid=?1",
            "id",
        ),
        "trade_cooling" => (
            "trade_cooling",
            "seq,id,'' network,-1 entry,'天' asset,days*100000000 amount,market state,started_ms/1000 created,'' wallet",
            "uid=?1",
            "id",
        ),
        "futures_income" => (
            "movements",
            "seq,CAST(seq AS TEXT) id,'' network,-1 entry,asset,free_delta+held_delta amount,CASE WHEN free_delta+held_delta>0 THEN 'income' ELSE 'expense' END state,created,wallet",
            "uid=?1 AND wallet='futures' AND asset IN ('USDT','BNB') AND free_delta<>-held_delta AND reason IN ('逐仓合约盈亏结算','永续资金费支出','永续资金费收入','成交手续费','BNB抵扣成交手续费','强平保险基金到账')",
            "seq",
        ),
        "convert_small" => (
            "small_batches",
            "seq,id,'' network,-1 entry,target asset,receive amount,'converted' state,booked_ms/1000 created,'spot' wallet",
            "owner=?1",
            "id",
        ),
        "position_reverse" => (
            "position_reversals",
            "seq,id,'' network,-1 entry,symbol asset,quantity amount,direction state,created_ms/1000 created,'futures' wallet",
            "uid=?1",
            "id",
        ),
        "position_reduce" => (
            "position_reductions",
            "seq,id,'' network,-1 entry,symbol asset,quantity amount,direction state,created_ms/1000 created,'futures' wallet",
            "uid=?1",
            "id",
        ),
        "vip" => (
            "(SELECT v.seq,v.id,v.uid,r.asset,r.refund amount,v.tier,v.at_ms FROM vip_entries v JOIN vip_rebates r ON r.id=v.id)",
            "seq,id,'' network,-1 entry,asset,amount,CASE WHEN amount>0 THEN 'credited' WHEN tier=0 THEN 'counted' ELSE 'dust' END state,at_ms/1000 created,'funding' wallet",
            "uid=?1",
            "id",
        ),
        "disconnect" => (
            "disconnect_guards",
            "seq,id,'' network,-1 entry,'MULTI' asset,size*100000000 amount,state,start_ms/1000 created,'trading' wallet",
            "uid=?1",
            "id",
        ),
        "exit_ladder" => (
            "exit_plans p",
            "seq,id,'' network,-1 entry,symbol asset,(SELECT SUM(quantity) FROM exit_plans z WHERE z.ladder=p.id AND z.contract_id=p.contract_id) amount,CASE WHEN EXISTS(SELECT 1 FROM exit_plans z WHERE z.ladder=p.id AND z.state='armed') THEN 'armed' ELSE 'ended' END state,created_ms/1000 created,'futures' wallet",
            "uid=?1 AND ladder=id",
            "id",
        ),
        "funding_cover" => (
            "(SELECT g.*,r.state,r.amount moved FROM funding_covers g LEFT JOIN funding_cover_results r ON r.cover=g.id)",
            "seq,id,'' network,-1 entry,'USDT' asset,COALESCE(moved,0) amount,COALESCE(state,'armed') state,armed_ms/1000 created,'futures' wallet",
            "uid=?1",
            "id",
        ),
        "margin_limit" => (
            "margin_limits",
            "seq,id,'' network,-1 entry,symbol asset,factor*50000000 amount,CASE WHEN factor<previous THEN 'lowered' ELSE 'raised' END state,changed_ms/1000 created,'margin:'||symbol wallet",
            "uid=?1",
            "id",
        ),
        "margin_interest" => (
            "margin_loan_events",
            "seq,reference id,'' network,-1 entry,asset,amount,action state,created,'margin:'||symbol wallet",
            "uid=?1",
            "reference",
        ),
        "wallet_repay" => (
            "margin_repay_batches",
            "seq,id,'' network,-1 entry,'MULTI' asset,size*100000000 amount,CASE WHEN size=json_extract(receipt,'$.cleared') THEN 'cleared' ELSE 'paid' END state,at_ms/1000 created,'margin' wallet",
            "uid=?1",
            "id",
        ),
        "margin_exit" => (
            "margin_exits",
            "seq,id,'' network,-1 entry,symbol asset,0 amount,CASE WHEN json_extract(receipt,'$.mode')='close' THEN 'closed' ELSE 'repaid' END state,created_ms/1000 created,'margin:'||symbol wallet",
            "uid=?1",
            "id",
        ),
        "launchpool" => (
            "(SELECT e.seq,e.id,e.uid,e.action,e.at_ms,p.asset,e.paid,e.delta FROM launch_events e JOIN launch_pools p ON p.id=e.pool)",
            "seq,id,'' network,-1 entry,CASE WHEN action='settle' THEN asset ELSE 'XLAN' END asset,CASE WHEN action='settle' THEN paid ELSE abs(delta) END amount,action state,at_ms/1000 created,CASE WHEN action='settle' THEN 'spot' ELSE 'funding' END wallet",
            "uid=?1 AND action IN('stake','redeem','settle')",
            "id",
        ),
        "xlan_drop" => (
            "(SELECT r.seq,r.id,r.uid,r.amount,r.created_ms,d.asset FROM xlan_drop_receipts r JOIN xlan_drops d ON d.id=r.campaign)",
            "seq,id,'' network,-1 entry,asset,amount,CASE WHEN amount=0 THEN 'dust' ELSE 'credited' END state,created_ms/1000 created,'spot' wallet",
            "uid=?1",
            "id",
        ),
        "position_guard" => (
            "perp_guard_events",
            "seq,id,'' network,-1 entry,symbol asset,mark amount,state,created_ms/1000 created,'futures' wallet",
            "uid=?1",
            "id",
        ),
        "earn" => (
            "(SELECT e.seq,e.id,e.uid,p.asset,e.amount,e.reward,e.op,e.created FROM earn_events e JOIN earn_products p ON p.id=e.product)",
            "seq,id,'' network,-1 entry,asset,CASE WHEN op IN ('reward','collect') THEN reward ELSE amount END amount,op state,created,'earn' wallet",
            "uid=?1",
            "id",
        ),
        "position_leverage" => (
            "position_leverage_changes",
            "seq,ref id,'' network,-1 entry,'USDT' asset,abs(margin_after-margin_before) amount,'adjusted' state,created_ms/1000 created,'futures' wallet",
            "uid=?1",
            "ref",
        ),
        "wallet_pay" => (
            "(SELECT r.seq,r.id,r.sender,r.recipient,p.asset,p.amount,r.created,x.original FROM pay_receipts r JOIN pay_requests p ON p.id=r.id LEFT JOIN pay_refunds x ON x.id=r.id)",
            "seq,id,'' network,-1 entry,asset,amount,CASE WHEN original IS NOT NULL THEN CASE WHEN sender=?1 THEN 'refunded' ELSE 'refund_credit' END WHEN sender=?1 THEN 'sent' ELSE 'received' END state,created,'funding' wallet",
            "(sender=?1 OR recipient=?1)",
            "id",
        ),
        "xlan" => (
            "xlan_settlements",
            "seq,id,'' network,-1 entry,'XLAN' asset,abs(delta) amount,status state,at_ms/1000 created,'funding' wallet",
            "uid=?1",
            "id",
        ),
        "statement" => (
            "account_statements",
            "seq,id,'' network,-1 entry,'份' asset,100000000 amount,CASE WHEN expires_ms<=CAST(unixepoch('subsec')*1000 AS INTEGER) THEN 'expired' ELSE state END state,created_ms/1000 created,COALESCE(json_extract(terms,'$.account'),'全部账户') wallet",
            "uid=?1",
            "id",
        ),
        "margin_call" => (
            "margin_call_notices",
            "seq,id,'' network,-1 entry,'USDT' asset,mark amount,event state,created_ms/1000 created,('margin:'||symbol) wallet",
            "uid=?1",
            "id",
        ),
        "margin_topup" => (
            "margin_topups",
            "seq,id,'' network,-1 entry,CASE WHEN quote_paid=0 AND base_paid>0 THEN symbol ELSE 'USDT' END asset,CASE WHEN quote_paid=0 THEN base_paid ELSE quote_paid END amount,status state,created_ms/1000 created,('margin:'||symbol) wallet",
            "uid=?1",
            "id",
        ),
        "perp_condition" => (
            "perp_conditional_orders",
            "seq,id,'' network,-1 entry,symbol asset,quantity amount,state,created_ms/1000 created,'futures' wallet",
            "uid=?1",
            "id",
        ),
        "convert" => (
            "convert_fills",
            "seq,id,'' network,-1 entry,target asset,receive amount,'converted' state,booked_ms/1000 created,receive_wallet wallet",
            "owner=?1",
            "id",
        ),
        "order" => (
            "orders",
            "seq,id,'' network,-1 entry,symbol asset,quantity amount,state,created,wallet",
            "uid=?1",
            "id",
        ),
        "liquidation" => (
            "perp_liquidations",
            "seq, contract id",
            "(buyer=?1 OR seller=?1)",
            "contract",
        ),
        "withdrawal" => (
            "withdrawals",
            "seq,id,network,-1 entry,asset,amount,state,created,'funding' wallet",
            "uid=?1",
            "id",
        ),
        "transfer" => (
            "movements",
            "seq,ref id,'' network,-1 entry,asset,-free_delta amount,'transferred' state,created,wallet",
            "uid=?1 AND reason='账户划出'",
            "ref",
        ),
        "deposit" => (
            "support_deposits",
            "seq,owner,reference id,network,entry",
            "owner=?1",
            "reference",
        ),
        _ => return Err(bad("请选择业务记录类型")),
    };
    // Exact transfer lookups use the same partial index as the two-leg journal reconciliation.
    let filter = if q.kind == "transfer" && !search.is_empty() {
        "uid=?1 AND reason='账户划出' AND reason IN ('账户划出','账户划入')"
    } else {
        filter
    };
    let locate = if search.is_empty() {
        String::new()
    } else {
        format!(" AND {key_col}=?4")
    };
    let select = format!(
        "SELECT {fields} FROM {table} WHERE {filter}{locate} AND seq<?2 ORDER BY seq DESC LIMIT ?3"
    );
    let sql = if q.kind == "deposit_check" {
        // The latest case per reference appears once, even if a prior thread was closed.
        let matching = if search.is_empty() {
            ""
        } else {
            " AND (sc.reference=?4 OR json_extract(sc.snapshot,'$.txid')=?4)"
        };
        format!("SELECT sc.rowid seq, sc.reference id, sc.recorded/1000 created FROM support_cases sc
          WHERE sc.owner=?1 AND sc.kind='deposit_check' AND sc.rowid<?2{matching}
          AND NOT EXISTS(SELECT 1 FROM support_cases recent WHERE recent.owner=?1 AND recent.kind='deposit_check'
             AND recent.reference=sc.reference AND recent.rowid>sc.rowid)
          ORDER BY sc.rowid DESC LIMIT ?3")
    } else if q.kind == "reserve" {
        crate::portfolio::record_query(!search.is_empty())
    } else if q.kind == "liquidation" {
        let pin = if search.is_empty() {
            ""
        } else {
            " AND contract=?4"
        };
        format!("WITH owned AS (SELECT seq,contract FROM perp_liquidation_owners WHERE uid=?1 AND seq<?2{pin} ORDER BY seq DESC LIMIT ?3)
            SELECT p.seq,c.id,'' network,-1 entry,c.symbol asset,c.quantity amount,c.state,c.closed created,'futures' wallet
            FROM owned p CROSS JOIN contracts c ON c.id=p.contract ORDER BY p.seq DESC")
    } else if q.kind == "deposit" {
        format!("WITH page AS MATERIALIZED ({select}) SELECT p.seq,p.id,p.network,p.entry,COALESCE(d.asset,n.asset) asset,COALESCE(d.amount,n.amount) amount,CASE WHEN d.amount IS NULL THEN 'remainder' ELSE 'credited' END state,COALESCE(d.created,n.created) created,'funding' wallet
            FROM page p LEFT JOIN deposits d ON (d.network,d.txid,d.idx,d.uid)=(p.network,p.id,p.entry,p.owner)
            LEFT JOIN native_deposit_receipts n ON (n.network,n.txid,n.idx,n.uid)=(p.network,p.id,p.entry,p.owner) WHERE d.asset IS NOT NULL OR n.asset IS NOT NULL ORDER BY p.seq DESC")
    } else {
        select
    };
    let mut query = sqlx::query(&sql)
        .bind(&u.id)
        .bind(before)
        .bind((size + 1) as i64);
    if !search.is_empty() {
        query = query.bind(search)
    }
    let rows = query.fetch_all(&mut *tx).await?;
    let first = rows.first().map_or(0, |r| r.get::<i64, _>("seq"));
    let next = (rows.len() > size).then(|| {
        inbox::cursor(
            &app.market_cursor_key,
            &u,
            &audience,
            if q.before.is_some() { water } else { first },
            rows[size - 1].get("seq"),
        )
    });
    if q.kind == "deposit_check" {
        let mut items = Vec::new();
        for row in rows.iter().take(size) {
            let id = row.get::<&str, _>("id");
            let f = deposit_check::card(&mut tx, &u.id, id)
                .await?
                .ok_or_else(|| bad("充值查询记录与本人账户不符"))?;
            items.push(json!({"key":{"type":"deposit_check","id":id},"asset":f["asset"],"wallet":"funding",
             "amount":f["amount"],"state":f["state"],"created":row.get::<i64,_>("created"),"network":f["network"]}));
        }
        return Ok(Json(
            json!({"owner":u.id,"type":q.kind,"reference":search,"items":items,"next":next}),
        ));
    }
    let items:Vec<_>=rows.iter().take(size).map(|r|{
        let mut key=json!({"type":q.kind,"id":r.get::<&str,_>("id")});
        if q.kind=="deposit"{key["network"]=json!(r.get::<&str,_>("network"));key["index"]=json!(r.get::<i64,_>("entry"));}
        json!({"key":key,"asset":r.get::<&str,_>("asset"),"amount":fmt(r.get("amount")),"state":r.get::<&str,_>("state"),"created":r.get::<i64,_>("created"),"wallet":r.get::<&str,_>("wallet"),"network":r.get::<&str,_>("network")})
    }).collect();
    Ok(Json(
        json!({"owner":u.id,"type":q.kind,"reference":search,"items":items,"next":next}),
    ))
}
