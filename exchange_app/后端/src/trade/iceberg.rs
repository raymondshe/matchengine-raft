//! Native, fully reserved spot and isolated-margin iceberg orders.
//! A refill changes the public peak and time priority, never the wallet hold.
use super::{Order, Policy};
use crate::core::*;
use rusqlite::Connection as Db;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
pub const LIMIT: i64 = 10;
const OBJECTS: &str = "SELECT COUNT(*) FROM sqlite_schema WHERE type='table' AND name IN ('iceberg_receipts','iceberg_refills')";
const COLUMNS: &str = "SELECT COUNT(*) FROM pragma_table_xinfo('orders') WHERE name IN ('iceberg_qty','iceberg_turn','book_left')";
pub async fn install(c: &mut SqliteConnection, marker: i64) -> Result<()> {
    let tables: i64 = sqlx::query_scalar(OBJECTS).fetch_one(&mut *c).await?;
    let columns: i64 = sqlx::query_scalar(COLUMNS).fetch_one(&mut *c).await?;
    if columns == 0 && tables == 0 && marker & crate::ledger::ICEBERGS == 0 {
        sqlx::raw_sql("ALTER TABLE orders ADD COLUMN iceberg_qty INTEGER NOT NULL DEFAULT 0 CHECK (iceberg_qty>=0);
        ALTER TABLE orders ADD COLUMN iceberg_turn INTEGER NOT NULL DEFAULT 0 CHECK (iceberg_turn>=0);
        ALTER TABLE orders ADD COLUMN book_left INTEGER GENERATED ALWAYS AS
          (CASE WHEN iceberg_qty=0 THEN remaining ELSE MIN(remaining,iceberg_qty-(quantity-remaining)%iceberg_qty) END) VIRTUAL;
        DROP TRIGGER IF EXISTS depth_new;
        DROP TRIGGER IF EXISTS depth_remove;
        DROP TRIGGER IF EXISTS depth_edit;
        DROP TRIGGER IF EXISTS depth_access;").execute(&mut *c).await?;
    } else {
        ensure(
            columns == 3 && tables == 2,
            "冰山委托记录或盘口结构缺失，请核对完整账本",
        )?;
        let n:i64=sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_schema WHERE type='trigger' AND name IN ('depth_new','depth_remove','depth_edit','depth_access') AND instr(sql,'book_left')>0").fetch_one(&mut *c).await?;
        let present: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='depth_levels')",
        )
        .fetch_one(&mut *c)
        .await?;
        ensure((!present && n == 0) || n == 4, "请先恢复冰山盘口展示规则")?;
    }
    let priority:i64=sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_schema WHERE type='index' AND name IN ('match_ask_priority','match_bid_priority') AND instr(sql,'iceberg_turn')>0").fetch_one(&mut *c).await?;
    if priority != 2 {
        sqlx::raw_sql("DROP INDEX IF EXISTS match_ask_priority; DROP INDEX IF EXISTS match_bid_priority;
        CREATE INDEX match_ask_priority ON orders(venue,symbol,side,price,COALESCE(queue_anchor,seq),iceberg_turn,amend_seq) WHERE state='open';
        CREATE INDEX match_bid_priority ON orders(venue,symbol,side,price DESC,COALESCE(queue_anchor,seq),iceberg_turn,amend_seq) WHERE state='open';").execute(&mut *c).await?;
    }
    sqlx::raw_sql(include_str!("../../iceberg.sql"))
        .execute(c)
        .await?;
    Ok(())
}
pub fn command_kind<'a>(v: &Value, raw: &'a str) -> Result<&'a str> {
    if raw == "iceberg_order" {
        ensure(v["icebergQty"].is_string(), "请输入冰山委托单次展示量")?;
        Ok("order")
    } else {
        ensure(v.get("icebergQty").is_none(), "请使用冰山委托提交展示量")?;
        Ok(raw)
    }
}
pub(super) fn peak(v: &Value, policy: Policy, qty: i64, price: i64) -> Result<i64> {
    if v.get("icebergQty").is_none() {
        return Ok(0);
    }
    ensure(
        v["venue"] == "spot"
            && matches!(policy, Policy::Rest | Policy::Maker)
            && v.get("followUp").is_none()
            && v.get("entryExit").is_none()
            && v.get("pegPriceType").is_none(),
        "冰山委托仅支持现货或逐仓的固定限价单，可选 GTC、GTD 或只挂单",
    )?;
    let peak = number(v, "icebergQty")?;
    validate(base(v)?, qty, peak, price)?;
    Ok(peak)
}
fn validate(symbol: &str, qty: i64, peak: i64, price: i64) -> Result<()> {
    ensure(peak > 0 && peak < qty, "展示量须小于委托总量")?;
    super::order_steps("spot", symbol, price, peak)?;
    ensure(
        (qty - 1) / peak < LIMIT,
        "冰山委托最多分 10 段，请提高展示量",
    )?;
    ensure(
        notional(peak, price)? >= 5 * SCALE,
        "单次展示金额至少 5 USDT",
    )?;
    Ok(())
}
impl Order {
    pub(super) fn visible(&self) -> i64 {
        displayed(self.total, self.peak, self.left)
    }
}
fn displayed(total: i64, peak: i64, left: i64) -> i64 {
    if peak == 0 {
        left
    } else {
        left.min(peak - (total - left) % peak)
    }
}
// Save once per exhausted portion. A single self-trade decrement may skip
// several portions. It moves the residual to the tail once, without printing.
pub(super) async fn refill(
    c: &mut SqliteConnection,
    o: &Order,
    removed: i64,
    fill: Option<i64>,
    stp: Option<i64>,
    at: i64,
) -> Result<()> {
    if o.peak == 0 || o.left == 0 || removed == 0 {
        return Ok(());
    }
    let used = o.total - o.left;
    if used / o.peak == (used - removed) / o.peak {
        return Ok(());
    }
    let turn=sqlx::query("INSERT INTO iceberg_refills(order_id,part,anchor,at_ms,before_qty,remaining,visible,prevented,fill_seq,stp_seq)
      SELECT ?,?,MAX(seq),?,?,?,?,?,?,? FROM orders")
      .bind(&o.id).bind(1+used/o.peak).bind(at).bind(o.left+removed).bind(o.left).bind(o.visible()).bind(o.prevented).bind(fill).bind(stp)
      .execute(&mut *c).await?.last_insert_rowid();
    let written=sqlx::query("UPDATE orders SET queue_anchor=(SELECT anchor FROM iceberg_refills WHERE seq=?),iceberg_turn=?
       WHERE id=? AND state='open' AND remaining=? AND book_left=? AND iceberg_qty=? AND stp_prevented=?")
       .bind(turn).bind(turn).bind(&o.id).bind(o.left).bind(o.visible()).bind(o.peak).bind(o.prevented).execute(c).await?.rows_affected();
    ensure(written == 1, "冰山委托补量与剩余委托不符")
}
pub fn summary(row: &SqliteRow) -> Value {
    let (qty, peak, left): (i64, i64, i64) = (
        row.get("quantity"),
        row.get("iceberg_qty"),
        row.get("remaining"),
    );
    if peak <= 0 {
        return Value::Null;
    }
    let total = 1 + (qty - 1) / peak;
    let active = row.get::<&str, _>("state") == "open";
    let visible = if active {
        displayed(qty, peak, left)
    } else {
        0
    };
    json!({"icebergQty":fmt(peak),"visibleQty":fmt(visible),"hiddenQty":fmt(if active{left-visible}else{0}),"part":(1+(qty-left)/peak).min(total),"parts":total})
}
pub async fn register(
    c: &mut SqliteConnection,
    owner: &str,
    nonce: &str,
    fingerprint: &str,
    result: &mut Value,
) -> Result<()> {
    let oid = text(result, "id", 64)?;
    let row = sqlx::query("SELECT * FROM orders WHERE id=? AND uid=? AND iceberg_qty>0")
        .bind(oid)
        .bind(owner)
        .fetch_one(&mut *c)
        .await?;
    sqlx::query("INSERT INTO iceberg_receipts(order_id,uid,nonce,fingerprint,symbol,wallet,side,price,quantity,peak,policy,created)
        SELECT id,uid,?,?,symbol,wallet,side,price,quantity,iceberg_qty,time_in_force,created FROM orders WHERE id=?")
        .bind(nonce).bind(fingerprint).bind(oid).execute(c).await?;
    result["iceberg"] = summary(&row);
    Ok(())
}
pub async fn refills(c: &mut SqliteConnection, order: &str) -> Result<Value> {
    let rows = sqlx::query("SELECT * FROM iceberg_refills WHERE order_id=? ORDER BY part")
        .bind(order)
        .fetch_all(c)
        .await?;
    Ok(Value::Array(rows.iter().map(|r|json!({"part":r.get::<i64,_>("part"),"atMs":r.get::<i64,_>("at_ms"),"visibleQty":fmt(r.get("visible")),"remaining":fmt(r.get("remaining")),
      "fill":r.get::<Option<i64>,_>("fill_seq").map(|n|n.to_string()),"prevention":r.get::<Option<i64>,_>("stp_seq").map(|n|n.to_string())})).collect()))
}
pub fn ledger(db: &Db) -> Result<(i64, i64, bool)> {
    let tables: i64 = db.query_row(OBJECTS, [], |r| r.get(0))?;
    let columns: i64 = db.query_row(COLUMNS, [], |r| r.get(0))?;
    if tables == 0 && columns == 0 {
        let mark: i64 = db.query_row("PRAGMA application_id", [], |r| r.get(0))?;
        return Ok((0, 0, mark & crate::ledger::ICEBERGS == 0));
    }
    if tables != 2 || columns != 3 {
        return Ok((0, 0, false));
    }
    let (count, events): (i64, i64) = db.query_row(
        "SELECT (SELECT COUNT(*) FROM iceberg_receipts),(SELECT COUNT(*) FROM iceberg_refills)",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let mut valid = db.query_row(include_str!("iceberg_audit.sql"), [], |r| {
        r.get::<_, bool>(0)
    })?;
    let mut sql=db.prepare("SELECT i.symbol,i.price,i.quantity,i.peak,json_extract(c.result,'$.iceberg.icebergQty') FROM iceberg_receipts i JOIN commands c USING(uid,nonce)")?;
    let mut rows = sql.query([])?;
    while let Some(r) = rows.next()? {
        let peak = r.get(3)?;
        valid &= validate(&r.get::<_, String>(0)?, r.get(2)?, peak, r.get(1)?).is_ok()
            && r.get::<_, Option<String>>(4)?.as_deref() == Some(&fmt(peak));
    }
    Ok((count, events, valid))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn each_public_portion_shrinks_then_replenishes() {
        for peak in 1..100 {
            for q in peak + 1..=peak * 10 {
                let mut left = q;
                while left > 0 {
                    let show = displayed(q, peak, left);
                    assert!(show > 0 && show <= peak && show <= left);
                    if show > 1 {
                        assert_eq!(displayed(q, peak, left - 1), show - 1)
                    }
                    left -= show;
                }
                assert_eq!(displayed(q, peak, 0), 0);
            }
        }
    }
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    scope: Option<String>,
    uid: Option<String>,
    id: Option<String>,
    symbol: Option<String>,
    market: Option<String>,
    state: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
}
pub async fn list(
    axum::extract::State(app): axum::extract::State<App>,
    h: axum::http::HeaderMap,
    axum::extract::Query(q): axum::extract::Query<Filter>,
) -> Result<axum::Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = crate::auth::user(&mut tx, &h).await?;
    let scope = q.scope.as_deref().unwrap_or("mine");
    let owner = match scope {
        "platform" => {
            u.admin()?;
            q.uid.as_deref().unwrap_or("")
        }
        "mine" if u.role == "customer" && q.uid.as_deref().is_none_or(|id| id == u.id) => &u.id,
        _ => return Err(denied("仅可读取本人的冰山委托")),
    };
    let limit = q.limit.unwrap_or(20);
    ensure(
        (1..=40).contains(&limit) && owner.len() <= 64 && q.before.is_none_or(|n| n > 0),
        "冰山委托查询参数无效",
    )?;
    let mut sql = sqlx::QueryBuilder::<sqlx::Sqlite>::new(crate::order_records::REPORT);
    sql.push(" WHERE o.iceberg_qty>0 AND o.seq<")
        .push_bind(q.before.unwrap_or(i64::MAX));
    if !owner.is_empty() {
        sql.push(" AND o.uid=").push_bind(owner);
    }
    if let Some(id) = &q.id {
        ensure(id.len() == 36, "请填写完整委托编号")?;
        sql.push(" AND o.id=").push_bind(id);
    }
    if let Some(s) = &q.symbol {
        ensure(BASES.contains(&s.as_str()), "交易对无效")?;
        sql.push(" AND o.symbol=").push_bind(s);
    }
    if let Some(m) = &q.market {
        sql.push(match m.as_str() {
            "spot" => " AND o.wallet='spot'",
            "margin" => " AND o.wallet='margin:'||o.symbol",
            _ => return Err(bad("市场无效")),
        });
    }
    if let Some(s) = &q.state {
        sql.push(match s.as_str() {
            "open" => " AND o.state='open'",
            "ended" => " AND o.state<>'open'",
            _ => return Err(bad("委托状态无效")),
        });
    }
    sql.push(" ORDER BY o.seq DESC LIMIT ")
        .push_bind(limit as i64 + 1);
    let rows = sql.build().fetch_all(&mut *tx).await?;
    let mut items = Vec::new();
    for r in rows.iter().take(limit) {
        let mut d = crate::order_records::details(r)?;
        d["owner"] = json!(r.get::<&str, _>("uid"));
        if let Some(id) = &q.id {
            d["iceberg"]["refills"] = refills(&mut tx, id).await?;
        }
        items.push(d);
    }
    let next = if rows.len() > limit {
        items.last().map(|d| d["seq"].clone())
    } else {
        None
    };
    tx.commit().await?;
    Ok(axum::Json(
        json!({"scope":scope,"reader":u.id,"items":items,"next":next}),
    ))
}
