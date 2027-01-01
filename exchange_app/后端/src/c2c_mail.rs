use crate::core::*;
use futures_util::future::join_all;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};
use std::time::Duration;
pub async fn appeal_receipts(
    c: &mut SqliteConnection,
    seq: i64,
    uid: &str,
    inspect: bool,
) -> Result<Vec<Value>> {
    let rows=sqlx::query("SELECT n.event,n.state,n.attempts,n.delivered_ms,n.transport,
        CASE n.recipient WHEN o.buyer THEN 'buyer' ELSE 'seller' END party
        FROM c2c_appeal_notices n JOIN c2c_reviews r ON r.seq=n.review JOIN p2p_orders o ON o.id=r.order_id
        WHERE n.review=? AND (n.recipient=? OR ?) ORDER BY n.seq").bind(seq).bind(uid).bind(inspect).fetch_all(c).await?;
    Ok(rows.iter().map(|r|json!({"event":r.get::<&str,_>("event"),"state":r.get::<&str,_>("state"),
        "party":r.get::<&str,_>("party"),"attempts":r.get::<i64,_>("attempts"),"deliveredMs":r.get::<Option<i64>,_>("delivered_ms"),"transport":r.get::<Option<&str>,_>("transport")})).collect())
}

#[derive(Clone, Copy)]
enum Topic {
    Statement,
    DeviceActivity,
    MarginCall,
    Appeal,
    Cancellation,
    Release,
}

struct Queue {
    topic: Topic,
    due: String,
    claim: String,
    skip: String,
    success: String,
    retry: String,
}
impl Queue {
    fn new(topic: Topic) -> Self {
        let (table, index) = match topic {
            Topic::Statement => ("statement_ready_mail", "statement_mail_due"),
            Topic::DeviceActivity => ("device_change_mail", "device_change_mail_due"),
            Topic::MarginCall => ("margin_call_delivery", "margin_call_mail_due"),
            Topic::Release => ("c2c_release_notices", "c2c_release_mail_due"),
            Topic::Appeal => ("c2c_appeal_notices", "c2c_appeal_mail_due"),
            Topic::Cancellation => ("c2c_cancel_notices", "c2c_cancel_mail_due"),
        };
        let due = format!(
            "SELECT seq FROM {table} INDEXED BY {index} WHERE state IN ('queued','sending') AND ready_ms<=? ORDER BY ready_ms,seq LIMIT 1"
        );
        Self {
            topic,
            claim: format!(
                "UPDATE {table} SET state='sending',attempts=attempts+1,lease=?,ready_ms=? WHERE seq=({due}) RETURNING seq"
            ),
            skip: format!("UPDATE {table} SET state=?,lease=NULL WHERE seq=? AND lease=?"),
            success: format!(
                "UPDATE {table} SET state='sent',lease=NULL,delivered_ms=?,transport=? WHERE seq=? AND lease=?"
            ),
            retry: format!(
                "UPDATE {table} SET state=CASE state WHEN 'obsolete' THEN 'obsolete' ELSE 'queued' END,lease=NULL,ready_ms=? WHERE seq=? AND lease=?"
            ),
            due,
        }
    }

    fn job(&self) -> &'static str {
        match self.topic {
            Topic::Statement => "SELECT m.mail_id,m.attempts,s.kind event,s.seq record,s.id order_id,d.email,
                (s.state='ready' AND s.expires_ms>CAST(unixepoch('subsec')*1000 AS INTEGER) AND u.banned=0) current
                FROM statement_ready_mail m JOIN account_statements s ON s.seq=m.seq JOIN users u ON u.id=s.uid
                LEFT JOIN account_devices d ON d.uid=s.uid WHERE m.seq=?",
            Topic::DeviceActivity=>"SELECT m.mail_id,m.attempts,m.created_ms,m.email,a.action event,a.seq record,'' order_id,1 current,x.peer_ip,u.role<>'customer' staff
                FROM device_change_mail m JOIN device_audit a ON a.seq=m.seq JOIN users u ON u.id=a.uid
                LEFT JOIN device_event_context x ON x.event=m.seq WHERE m.seq=?",
            Topic::MarginCall => "SELECT n.id mail_id,n.event,m.attempts,n.seq record,n.symbol order_id,d.email,
                   NOT EXISTS(SELECT 1 FROM margin_call_notices t WHERE t.uid=n.uid AND t.symbol=n.symbol AND t.seq>n.seq) current
                   FROM margin_call_delivery m JOIN margin_call_notices n ON n.seq=m.seq LEFT JOIN account_devices d ON d.uid=n.uid WHERE m.seq=?",
            Topic::Release => "SELECT n.mail_id,n.event,n.attempts,n.period record,n.order_id,d.email,(w.ended IS NULL AND o.state='paid') current
                FROM c2c_release_notices n JOIN c2c_release_periods w ON w.seq=n.period JOIN p2p_orders o ON o.id=n.order_id LEFT JOIN account_devices d ON d.uid=n.recipient WHERE n.seq=?",
            Topic::Appeal => "SELECT n.mail_id,n.event,n.attempts,n.review AS record,r.order_id,d.email,1 AS current
                FROM c2c_appeal_notices n JOIN c2c_reviews r ON r.seq=n.review LEFT JOIN account_devices d ON d.uid=n.recipient WHERE n.seq=?",
            Topic::Cancellation => "SELECT n.mail_id,n.event,n.attempts,n.request AS record,r.order_id,d.email,
                (n.event<>'confirm' OR (r.state='waiting' AND r.due_ms>CAST(unixepoch('subsec')*1000 AS INTEGER))) AS current
                FROM c2c_cancel_notices n JOIN c2c_cancellations r ON r.seq=n.request LEFT JOIN account_devices d ON d.uid=n.recipient WHERE n.seq=?",
        }
    }

    fn message(&self, job: &sqlx::sqlite::SqliteRow) -> Result<(&'static str, String)> {
        let event = job.get::<&str, _>("event");
        let order = job.get::<&str, _>("order_id");
        let record = job.get::<i64, _>("record");
        let (subject, label, update) = match self.topic {
            Topic::Statement => {
                let label = if event == "ledger" {
                    "资产流水"
                } else {
                    "成交明细"
                };
                return Ok((
                    "个人账单已生成",
                    format!(
                        "你申请的{label}账单已生成。请在受信设备打开「订单中心 → 导出账单 → 导出记录」保存文件。账单自生成之日起可下载七天。\r\n\r\n账单编号 {order}"
                    ),
                ));
            }
            Topic::DeviceActivity => {
                return crate::auth::activity::email(
                    event,
                    record,
                    job.get("created_ms"),
                    job.get("peer_ip"),
                    job.get("staff"),
                );
            }
            Topic::MarginCall => {
                let label = match event {
                    "call" => "逐仓资产负债比预警",
                    "liquidation" => "逐仓已触及强平线",
                    _ => return Err(bad("风险通知类型无效")),
                };
                return Ok((
                    label,
                    format!(
                        "你的 {order}/USDT 逐仓曾触及风险通知条件。请在受信设备打开「通知 → 逐仓风险」，核对采样时间、当前资产和处理进度。\r\n\r\n通知 #{record}"
                    ),
                ));
            }
            Topic::Release => (
                "C2C 卖方核收提醒",
                "核收记录",
                match event {
                    "paid" => {
                        "买方已标记付款。请从「C2C 交易大厅 → 我的订单 → 待我核收」查看原单，在本人收款账户核实足额到账后再放币。"
                    }
                    "resumed" => "本单已从申诉恢复至待核收。请在原单核对最新状态与实际到账记录。",
                    "remind" => {
                        "买方已请求核实本单进度。请从待核收订单查看，核对本人收款账户。资金是否到账以收款账户记录为准。"
                    }
                    _ => return Err(bad("核收通知类型无效")),
                },
            ),
            Topic::Appeal => (
                "C2C 申诉进度",
                "托管申诉",
                match event {
                    "reply" => {
                        "交易对方已发起托管申诉。请在「C2C 交易大厅 → 我的订单 → 待我回应」查看回复截止时间并回应。"
                    }
                    "agreement" => {
                        "交易对方回复已达成一致。请在「我的订单 → 待我回应」核对本单协商结果。"
                    }
                    "staff" => "本单申诉已转客服核验。可以从订单复核页面联系接待人员或提交凭证。",
                    "withdrawn" => {
                        "发起人已撤回本轮托管申诉。请在原订单查看当前付款状态和 USDT 托管进度。"
                    }
                    "settled" => "本轮托管申诉已结案。请在原订单的回执中核对裁决与本金流水。",
                    _ => return Err(bad("申诉通知类型无效")),
                },
            ),
            Topic::Cancellation => (
                "C2C 取消进度",
                "取消申请",
                match event {
                    "confirm" => {
                        "买方申请取消本单。请打开「C2C 交易大厅 → 我的订单 → 待确认取消」，核对当前状态、收款情况与确认截止时间。如已收款，请从订单发起申诉。"
                    }
                    "accepted" => {
                        "卖方同意了本单的取消申请。请打开原订单回执，核对托管 USDT 的去向。"
                    }
                    "automatic" => {
                        "取消申请的卖方确认期限已过，订单已取消。请打开原订单回执查看结算记录。"
                    }
                    "withdrawn" => "买方已撤回取消申请。请打开原订单核对当前付款状态。",
                    _ => return Err(bad("取消通知类型无效")),
                },
            ),
        };
        Ok((
            subject,
            format!(
                "{update}\r\n\r\n订单 {order}\r\n{label} #{record}\r\n请在交易平台的受信设备上查看订单。"
            ),
        ))
    }
}

// Reclaim expired leases with the same Message-ID. The network call is outside the
// writer transaction and delivery status never participates in the escrow decision.
async fn deliver(app: &App, queue: &Queue) -> Result<bool> {
    let time = now_ms();
    let due: Option<i64> = sqlx::query_scalar(&queue.due)
        .bind(time)
        .fetch_optional(&app.db)
        .await?;
    if due.is_none() {
        return Ok(false);
    }
    let lease = id();
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let claimed: Option<i64> = sqlx::query_scalar(&queue.claim)
        .bind(&lease)
        .bind(time + 45_000)
        .bind(time)
        .fetch_optional(&mut *tx)
        .await?;
    let Some(seq) = claimed else {
        tx.commit().await?;
        return Ok(false);
    };
    let job = sqlx::query(queue.job())
        .bind(seq)
        .fetch_one(&mut *tx)
        .await?;
    let mail_id: &str = job.get("mail_id");
    let email = job.get::<Option<&str>, _>("email");
    let skip = if !job.get::<bool, _>("current") {
        Some("obsolete")
    } else if email.is_none() {
        Some("unbound")
    } else {
        None
    };
    if let Some(state) = skip {
        sqlx::query(&queue.skip)
            .bind(state)
            .bind(seq)
            .bind(&lease)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Ok(true);
    }
    let (subject, body) = queue.message(&job)?;
    let email = email.unwrap_or_default();
    let prepared = crate::auth::mail_code::prepare_queued(&mut tx, app, mail_id, email, body).await;
    if matches!(&prepared,Err(e) if e.0==axum::http::StatusCode::CONFLICT) {
        sqlx::query(&queue.skip)
            .bind("obsolete")
            .bind(seq)
            .bind(&lease)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Ok(true);
    }
    tx.commit().await?;
    let delivered = match prepared {
        Ok(body) => matches!(
            tokio::time::timeout(
                Duration::from_secs(30),
                app.mail.transmit(mail_id, email, subject, body)
            )
            .await,
            Ok(Ok(()))
        ),
        Err(_) => false,
    };
    if delivered {
        sqlx::query(&queue.success)
            .bind(now_ms())
            .bind(app.mail.mode())
            .bind(seq)
            .bind(&lease)
            .execute(&app.writer)
            .await?;
    } else {
        let exponent = job.get::<i64, _>("attempts").saturating_sub(1).clamp(0, 6) as u32;
        let retry = (5_000_i64 << exponent).min(300_000);
        sqlx::query(&queue.retry)
            .bind(now_ms() + retry)
            .bind(seq)
            .bind(&lease)
            .execute(&app.writer)
            .await?;
    }
    Ok(true)
}

pub async fn worker(app: App) {
    if app.mail.mode() == "unconfigured" {
        return;
    }
    let queues = [
        Queue::new(Topic::Appeal),
        Queue::new(Topic::Cancellation),
        Queue::new(Topic::Release),
        Queue::new(Topic::MarginCall),
        Queue::new(Topic::DeviceActivity),
        Queue::new(Topic::Statement),
    ];
    join_all((0..4).map(|i| run(&app, &queues, i % queues.len()))).await;
}

async fn run(app: &App, queues: &[Queue], mut first: usize) {
    loop {
        let mut result = Ok(false);
        for offset in 0..queues.len() {
            result = deliver(app, &queues[(first + offset) % queues.len()]).await;
            if !matches!(result, Ok(false)) {
                break;
            }
        }
        first = (first + 1) % queues.len();
        let delay = match result {
            Ok(true) => 1,
            Ok(false) => 800,
            Err(e) => {
                eprintln!("业务邮件队列: {}", e.1);
                1000
            }
        };
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
}
