use crate::{core::*, order_fills, order_records, position_pages};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};

mod sequence {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};
    pub fn serialize<S: Serializer>(v: &i64, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&v.to_string())
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
        let raw = String::deserialize(d)?;
        raw.parse::<i64>()
            .ok()
            .filter(|n| *n >= 0 && n.to_string() == raw)
            .ok_or_else(|| D::Error::custom("invalid account cursor"))
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
struct Revision(#[serde(with = "sequence")] i64);
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Cursor {
    #[serde(with = "sequence")]
    orders: i64,
    #[serde(with = "sequence")]
    movements: i64,
    #[serde(with = "sequence")]
    fills: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    c2c: Option<Revision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    risk: Option<Revision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notices: Option<Revision>,
}
impl Cursor {
    pub(super) fn negotiated(mut self, other: Self) -> Self {
        if other.notices.is_none() {
            self.notices = None;
        }
        if other.risk.is_none() {
            self.risk = None;
        }
        if other.c2c.is_none() {
            self.c2c = None;
        }
        self
    }
}
#[derive(Clone, Eq, PartialEq)]
pub(super) struct Head {
    pub binding: Option<String>,
    pub device: Option<String>,
    pub cursor: Cursor,
}
pub(super) async fn heads(
    c: &mut SqliteConnection,
    owners: &[&str],
) -> Result<Vec<(String, Head)>> {
    Ok(sqlx::query(include_str!("heads.sql"))
        .bind(json!(owners).to_string())
        .bind(now())
        .fetch_all(c)
        .await?
        .into_iter()
        .map(|r| {
            (
                r.get("uid"),
                Head {
                    binding: r.get("token"),
                    device: r.get("device_hash"),
                    cursor: Cursor {
                        orders: r.get("orders"),
                        movements: r.get("movements"),
                        fills: r.get("fills"),
                        notices: Some(Revision(r.get("notices"))),
                        risk: Some(Revision(r.get("risk"))),
                        c2c: Some(Revision(r.get("c2c"))),
                    },
                },
            )
        })
        .collect())
}
pub(super) async fn head(c: &mut SqliteConnection, uid: &str) -> Result<Head> {
    Ok(heads(c, &[uid]).await?.pop().expect("one input row").1)
}

async fn executions(
    c: &mut SqliteConnection,
    uid: &str,
    after: i64,
    limit: i64,
) -> Result<Vec<Value>> {
    let sql = format!(
        "SELECT {} {} {} WHERE t.uid=? AND t.seq>? ORDER BY t.seq DESC,t.side LIMIT ?",
        order_fills::ACCOUNT_COLUMNS,
        order_fills::ACCOUNT_SOURCE,
        order_fills::ACCOUNT_FEES
    );
    Ok(sqlx::query(&sql)
        .bind(uid)
        .bind(after)
        .bind(limit)
        .fetch_all(c)
        .await?
        .iter()
        .map(order_fills::account_execution)
        .collect())
}
async fn reports(
    c: &mut SqliteConnection,
    uid: &str,
    after: i64,
    limit: i64,
) -> Result<Vec<Value>> {
    let rows=sqlx::query("SELECT CAST(e.revision AS TEXT) revision,o.id AS \"order\",o.wallet,o.symbol,o.side,
       e.state,e.quantity,e.remaining,e.prevented AS stp_prevented,e.price FROM account_order_events e
       CROSS JOIN orders o WHERE e.uid=? AND e.revision>? AND o.seq=e.order_seq AND o.uid=e.uid
       ORDER BY e.revision DESC LIMIT ?").bind(uid).bind(after).bind(limit).fetch_all(c).await?;
    Ok(rows.into_iter().map(row).collect())
}
pub(crate) async fn snapshot(
    c: &mut SqliteConnection,
    uid: &str,
    c2c: bool,
    risk: bool,
    notices: bool,
) -> Result<Value> {
    let mut cursor = head(c, uid).await?.cursor;
    if !notices {
        cursor.notices = None;
    }
    if !risk {
        cursor.risk = None;
    }
    if !c2c {
        cursor.c2c = None;
    }
    let mut feed = json!({"owner":uid,"cursor":cursor,"executions":executions(c,uid,0,24).await?,
        "latestOrder":reports(c,uid,0,1).await?.pop()});
    if notices {
        feed["notices"] = json!(crate::notices::summary(c, uid).await?);
    }
    if c2c {
        feed["c2cActivity"] = crate::c2c_activity::summary(c, uid, None).await?;
    }
    Ok(feed)
}
const UPDATED_ORDERS: &str = concat!(
    "WITH visible AS MATERIALIZED (SELECT DISTINCT order_seq AS seq FROM account_order_events WHERE uid=?1 AND revision>?2) ",
    "SELECT o.*,g.plan AS grid_id,g.cell AS grid_cell,z.batch AS scaled_id,z.level AS scaled_level FROM visible v CROSS JOIN account_order_details o ",
    "LEFT JOIN spot_grid_legs g ON g.child=o.id LEFT JOIN scaled_legs z ON z.child=o.id WHERE o.seq=v.seq AND o.uid=?1 ORDER BY o.seq DESC"
);
pub(super) async fn changes(
    app: &App,
    c: &mut SqliteConnection,
    uid: &str,
    from: Cursor,
    to: Cursor,
) -> Result<Value> {
    let reset = || json!({"event":"reset","owner":uid,"cursor":to});
    if from.orders > to.orders
        || from.movements > to.movements
        || from.fills > to.fills
        || to.orders - from.orders > 256
    {
        return Ok(reset());
    }
    let mut msg = json!({"event":"update","owner":uid,"from":from,"cursor":to});
    if let (Some(start), Some(end)) = (from.notices, to.notices) {
        if start.0 > end.0 {
            return Ok(reset());
        }
        if start != end || from.fills != to.fills || from.movements != to.movements {
            msg["notices"] = json!(crate::notices::summary(c, uid).await?);
        }
    }
    if let (Some(start), Some(end)) = (from.risk, to.risk) {
        if start.0 > end.0 {
            return Ok(reset());
        }
        if start != end {
            msg["marginCallUnread"] = json!(crate::margin::calls::unread(c, uid).await?);
            msg["positionGuardUnread"] =
                json!(crate::position_margin::guard::unread(c, uid).await?);
        }
    }
    if let (Some(start), Some(end)) = (from.c2c, to.c2c) {
        if start.0 > end.0 {
            return Ok(reset());
        }
        if start != end {
            msg["c2cActivity"] = crate::c2c_activity::summary(c, uid, Some(start.0)).await?;
        }
    }
    if (from.orders, from.movements, from.fills) == (to.orders, to.movements, to.fills) {
        return Ok(msg);
    }
    if from.fills != to.fills {
        let items = executions(c, uid, from.fills, 129).await?;
        if items.len() > 128 {
            return Ok(reset());
        }
        msg["executions"] = json!(items);
    }
    if from.orders != to.orders {
        let events = reports(c, uid, from.orders, 256).await?;
        if events.len() as i64 != to.orders - from.orders {
            return Ok(reset());
        }
        msg["orderReports"] = json!(events);
        let mut orders: Vec<_> = sqlx::query(UPDATED_ORDERS)
            .bind(uid)
            .bind(from.orders)
            .fetch_all(&mut *c)
            .await?
            .into_iter()
            .map(row)
            .collect();
        order_records::format_deadlines(&mut orders);
        msg["orders"] = json!(orders);
    }
    if from.movements != to.movements {
        msg["wallets"] = json!(
            list(
                c,
                "SELECT wallet,asset,free,held FROM wallets WHERE uid=? ORDER BY wallet,asset",
                &[uid]
            )
            .await?
        );
        msg["movements"]=json!(sqlx::query("SELECT *,CAST(seq AS TEXT) AS stream_seq FROM movements WHERE uid=? AND seq>? ORDER BY seq DESC LIMIT 100")
            .bind(uid).bind(from.movements).fetch_all(&mut *c).await?.into_iter().map(row).collect::<Vec<_>>());
    }
    let versions=list(c,"SELECT wallet,symbol,CAST(revision AS TEXT) revision FROM account_chart_versions WHERE uid=?",&[uid]).await?;
    msg["positionSummary"] = position_pages::summary(app, c, uid, &versions).await?;
    msg["chartVersions"] = json!(versions);
    Ok(msg)
}
