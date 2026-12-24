//! Personal account notifications are projections of the journal and order book.
//! The private stream negotiates read state separately from risk alerts.
use crate::{auth, core::*, order_fills};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};

type Reply = Result<Json<Value>>;
const CASH:&str="reason IN (
 '链上充值确认','原生币链上充值确认','ETH 历史尾数结转','链上提币申请','链上提币最终到账','提币退回资金账户',
 '领取隔离联调 USDT','领取隔离联调交易币','站内付款','站内收款','账户划出','账户划入',
 'C2C 买币到账','C2C 已放币','C2C 交易退回','C2C 商家保证金赔付到账','C2C 保证金赔付',
 'U 商保证金退回资金账户','闪兑到账','限价闪兑到账','逐仓借款','逐仓还款','逐仓结算转入',
 '永续资金费收入','永续资金费支出','资金费补足划入','合约自动追加保证金',
 '持币空投奖励','奖励池到期解锁','奖励池发奖','活期奖励到账','活期到期转回','活期赎回',
 'VIP成交返费','邀请成交返佣','好友交易返费','星澜币手续费奖励','星澜币抵扣销毁','星澜币抵扣返还'
)";
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n:i64=sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE name IN(
 'notice_epoch','notice_state','notice_seen','notice_cash_owner','notice_cash','notice_epoch_fixed','notice_epoch_keep',
 'notice_state_progress','notice_state_keep','notice_state_funds','notice_state_trades','notice_seen_guard','notice_seen_fixed','notice_seen_cleanup')")
 .fetch_one(&mut *c).await?;
    if n == 0 {
        let sql = include_str!("../notices.sql").replace("__CASH__", CASH);
        sqlx::raw_sql(&sql).execute(&mut *c).await?;
    } else {
        ensure(n == 14, "资金与成交通知记录不完整")?;
    }
    let epochs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM notice_epoch WHERE singleton=1")
        .fetch_one(c)
        .await?;
    ensure(epochs == 1, "缺少通知起点")
}
#[derive(Copy, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Lane {
    Funds,
    Trades,
}
impl Lane {
    fn name(self) -> &'static str {
        match self {
            Self::Funds => "funds",
            Self::Trades => "trades",
        }
    }
    fn parse(self, key: &str) -> Result<(i64, &str)> {
        let (s, side) = match self {
            Self::Funds => (key, ""),
            Self::Trades => key
                .split_once(':')
                .filter(|(_, side)| matches!(*side, "buy" | "sell"))
                .ok_or_else(|| bad("成交位置无效"))?,
        };
        let seq = sequence(s)?;
        ensure(seq > 0, "通知位置无效")?;
        Ok((seq, side))
    }
    async fn owns(self, c: &mut SqliteConnection, uid: &str, seq: i64, side: &str) -> Result<()> {
        let exists: bool = match self {
            Self::Funds => {
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM notice_cash WHERE uid=? AND seq=?)")
                    .bind(uid)
                    .bind(seq)
                    .fetch_one(c)
                    .await?
            }
            Self::Trades => {
                sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM account_ticks WHERE uid=? AND seq=? AND side=?)",
                )
                .bind(uid)
                .bind(seq)
                .bind(side)
                .fetch_one(c)
                .await?
            }
        };
        ensure(exists, "请在本人的通知列表核对原记录")
    }
}
fn sequence(raw: &str) -> Result<i64> {
    raw.parse::<i64>()
        .ok()
        .filter(|n| *n >= 0 && n.to_string() == raw)
        .ok_or_else(|| bad("通知位置无效"))
}
fn customer(u: &User) -> Result<()> {
    if u.role != "customer" || u.id == POOL {
        return Err(denied("仅限本人查看账户通知"));
    }
    Ok(())
}

// Bounded index probes for the header badge. No replay of historical fills
// and no writes on the matching or settlement path.
#[derive(Serialize)]
struct Status {
    revision: String,
    muted: bool,
    unread: bool,
    #[serde(skip)]
    through: i64,
}
#[derive(Serialize)]
pub(crate) struct Summary {
    funds: Status,
    trades: Status,
}
impl Summary {
    fn get(&self, lane: Lane) -> &Status {
        match lane {
            Lane::Funds => &self.funds,
            Lane::Trades => &self.trades,
        }
    }
}
pub(crate) async fn summary(c: &mut SqliteConnection, uid: &str) -> Result<Summary> {
    let r=sqlx::query("WITH prefs AS MATERIALIZED (
  SELECT MAX(e.funds,COALESCE(m.through_seq,0)) money,MAX(e.trades,COALESCE(t.through_seq,0)) fills,
   COALESCE(m.revision,0) mr,COALESCE(m.muted,0) mm,COALESCE(t.revision,0) tr,COALESCE(t.muted,0) tm
  FROM notice_epoch e LEFT JOIN notice_state m ON m.uid=?1 AND m.lane='funds'
  LEFT JOIN notice_state t ON t.uid=?1 AND t.lane='trades' WHERE e.singleton=1)
 SELECT prefs.*,
  EXISTS(SELECT 1 FROM notice_cash m WHERE m.uid=?1 AND m.seq>prefs.money AND NOT EXISTS(
    SELECT 1 FROM notice_seen s WHERE s.uid=?1 AND s.lane='funds' AND s.seq=m.seq AND s.side='')) mu,
  EXISTS(SELECT 1 FROM account_ticks t WHERE t.uid=?1 AND t.seq>prefs.fills AND NOT EXISTS(
    SELECT 1 FROM notice_seen s WHERE s.uid=?1 AND s.lane='trades' AND s.seq=t.seq AND s.side=t.side)) tu
 FROM prefs").bind(uid).fetch_one(c).await?;
    Ok(Summary {
        funds: Status {
            revision: r.get::<i64, _>("mr").to_string(),
            muted: r.get("mm"),
            unread: r.get("mu"),
            through: r.get("money"),
        },
        trades: Status {
            revision: r.get::<i64, _>("tr").to_string(),
            muted: r.get("tm"),
            unread: r.get("tu"),
            through: r.get("fills"),
        },
    })
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    lane: Lane,
    before: Option<String>,
    limit: Option<i64>,
    #[serde(default)]
    unread: bool,
}

pub async fn page(State(app): State<App>, h: HeaderMap, Query(q): Query<Page>) -> Reply {
    let limit = q.limit.unwrap_or(20);
    ensure((1..=50).contains(&limit), "每页支持 1 至 50 条通知")?;
    let (end, side) = q
        .before
        .as_deref()
        .map(|k| q.lane.parse(k))
        .transpose()?
        .unwrap_or((i64::MAX, ""));
    let mut tx = app.trade_reads.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    customer(&u)?;
    let s = summary(&mut tx, &u.id).await?;
    let cutoff = s.get(q.lane).through;
    let floor = if q.unread { cutoff } else { 0 };
    let only = if q.unread {
        " AND seen.seq IS NULL"
    } else {
        ""
    };
    let mut items = vec![];
    let mut more = false;
    if q.lane == Lane::Funds {
        let sql=format!("SELECT m.seq,m.asset,m.wallet,m.reason,m.created,m.ref,m.free_delta,m.held_delta,m.free_after,m.held_after,
     seen.seq IS NOT NULL was_seen,rf.original refund_original
     FROM notice_cash m LEFT JOIN notice_seen seen ON seen.uid=m.uid AND seen.lane='funds' AND seen.seq=m.seq AND seen.side=''
     LEFT JOIN pay_refunds rf ON m.reason IN ('站内付款','站内收款') AND rf.id=m.ref
     WHERE m.uid=?1 AND m.seq>?2 AND m.seq<=?3 {only} ORDER BY m.seq DESC LIMIT ?4");
        let cap = if q.before.is_some() { end - 1 } else { end };
        let rows = sqlx::query(&sql)
            .bind(&u.id)
            .bind(floor)
            .bind(cap)
            .bind(limit + 1)
            .fetch_all(&mut *tx)
            .await?;
        for r in rows {
            if items.len() >= limit as usize {
                more = true;
                break;
            }
            let seq: i64 = r.get("seq");
            let read = seq <= cutoff || r.get::<bool, _>("was_seen");
            let mut item = row(r);
            item.as_object_mut().unwrap().remove("was_seen");
            item["seq"] = json!(seq.to_string());
            items.push(json!({"key":seq.to_string(),"read":read,"item":item}));
        }
    } else {
        // Some imported trades contain both sides for one account. Preserve
        // (seq DESC,side ASC) at the cursor boundary even at page size one.
        let sql=format!("SELECT {} {},seen.seq IS NOT NULL was_seen {} {}
      LEFT JOIN notice_seen seen ON seen.uid=t.uid AND seen.lane='trades' AND seen.seq=t.seq AND seen.side=t.side
      WHERE t.uid=?1 AND t.seq>?2 AND t.seq<=?3 AND (t.seq<?3 OR t.side>?4) {only}
      ORDER BY t.seq DESC,t.side LIMIT ?5",
      order_fills::ACCOUNT_COLUMNS,order_fills::ACCOUNT_CLOSE_COLUMNS,order_fills::ACCOUNT_SOURCE,order_fills::ACCOUNT_FEES);
        let rows = sqlx::query(&sql)
            .bind(&u.id)
            .bind(floor)
            .bind(end)
            .bind(side)
            .bind(limit + 1)
            .fetch_all(&mut *tx)
            .await?;
        for r in rows {
            if items.len() >= limit as usize {
                more = true;
                break;
            }
            let seq: i64 = r.get("seq");
            let key = format!("{}:{}", seq, r.get::<&str, _>("side"));
            let read = seq <= cutoff || r.get::<bool, _>("was_seen");
            items.push(json!({"key":key,"read":read,"item":order_fills::account_detail(&r)}));
        }
    }
    let next = if more {
        items.last().map(|n| &n["key"])
    } else {
        None
    };
    Ok(Json(
        json!({"owner":u.id,"lane":q.lane,"summary":s,"items":items,"next":next,"unread":q.unread}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ack {
    owner: String,
    lane: Lane,
    key: String,
    through: bool,
}

pub async fn read(State(app): State<App>, h: HeaderMap, Json(q): Json<Ack>) -> Reply {
    let (seq, side) = q.lane.parse(&q.key)?;
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = auth::user(&mut tx, &h).await?;
    customer(&u)?;
    ensure(q.owner == u.id, "通知账户已变化")?;
    q.lane.owns(&mut tx, &u.id, seq, side).await?;
    let status = summary(&mut tx, &u.id).await?;
    let last = status.get(q.lane).through;
    if seq > last {
        let lane = q.lane.name();
        let seen: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM notice_seen WHERE uid=? AND lane=? AND seq=? AND side=?)",
        )
        .bind(&u.id)
        .bind(lane)
        .bind(seq)
        .bind(side)
        .fetch_one(&mut *tx)
        .await?;
        if q.through || !seen {
            sqlx::query("INSERT INTO notice_state(uid,lane,revision,through_seq) VALUES(?,?,1,?)
        ON CONFLICT(uid,lane) DO UPDATE SET revision=revision+1,through_seq=MAX(through_seq,excluded.through_seq)")
          .bind(&u.id).bind(lane).bind(if q.through{seq}else{0}).execute(&mut *tx).await?;
            if q.through {
                sqlx::query("DELETE FROM notice_seen WHERE uid=? AND lane=? AND seq<=?")
                    .bind(&u.id)
                    .bind(lane)
                    .bind(seq)
                    .execute(&mut *tx)
                    .await?;
            } else {
                sqlx::query("INSERT INTO notice_seen(uid,lane,seq,side) VALUES(?,?,?,?)")
                    .bind(&u.id)
                    .bind(lane)
                    .bind(seq)
                    .bind(side)
                    .execute(&mut *tx)
                    .await?;
            }
        }
    }
    let summary = summary(&mut tx, &u.id).await?;
    tx.commit().await?;
    Ok(Json(
        json!({"owner":u.id,"lane":q.lane,"key":q.key,"through":q.through,"summary":summary}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Preference {
    owner: String,
    lane: Lane,
    revision: String,
    muted: bool,
}
pub async fn preference(State(app): State<App>, h: HeaderMap, Json(q): Json<Preference>) -> Reply {
    let expected = sequence(&q.revision)?;
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = auth::user(&mut tx, &h).await?;
    customer(&u)?;
    ensure(q.owner == u.id, "通知账户已变化")?;
    let status = summary(&mut tx, &u.id).await?;
    let prior = status.get(q.lane);
    if q.muted != prior.muted {
        ensure(
            expected.to_string() == prior.revision,
            "通知状态已变化，请刷新后重试",
        )?;
        sqlx::query(
            "INSERT INTO notice_state(uid,lane,revision,muted) VALUES(?,?,1,?)
     ON CONFLICT(uid,lane) DO UPDATE SET revision=revision+1,muted=excluded.muted",
        )
        .bind(&u.id)
        .bind(q.lane.name())
        .bind(q.muted)
        .execute(&mut *tx)
        .await?;
    }
    let summary = summary(&mut tx, &u.id).await?;
    tx.commit().await?;
    Ok(Json(json!({"owner":u.id,"lane":q.lane,"summary":summary})))
}
