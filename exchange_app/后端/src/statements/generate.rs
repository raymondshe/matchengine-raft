use super::*;
use crate::order_fills;
use sqlx::{QueryBuilder, Sqlite};
use std::time::Duration;

const PAGE: i64 = 256;
const LEDGER: &[&str] = &[
    "账户UID",
    "时间(UTC+8)",
    "钱包",
    "资产",
    "业务类型",
    "可用变动",
    "冻结变动",
    "变动后可用",
    "变动后冻结",
    "流水编号",
    "业务编号",
];
const TRADES: &[&str] = &[
    "账户UID",
    "成交时间(UTC+8)",
    "钱包",
    "交易对",
    "方向",
    "用途",
    "成交角色",
    "价格(USDT)",
    "成交数量",
    "成交额(USDT)",
    "实付手续费",
    "手续费资产",
    "免收手续费",
    "免收资产",
    "手续费状态",
    "已实现盈亏(USDT)",
    "成交编号",
    "委托编号",
    "星澜币变动(XLAN)",
    "抵扣返还",
    "返还资产",
    "星澜币凭证",
    "VIP等级",
    "VIP返费",
    "VIP返费资产",
    "VIP凭证",
    "好友返费",
    "好友返费资产",
    "好友返费状态",
    "邀请返费凭证",
];

fn numeric(s: &str) -> bool {
    let value = s.strip_prefix('-').unwrap_or(s);
    let (whole, fraction) = value.split_once('.').unwrap_or((value, "0"));
    !whole.is_empty()
        && !fraction.is_empty()
        && whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
}
fn csv_line<'a>(out: &mut String, fields: impl IntoIterator<Item = &'a str>) {
    for (i, s) in fields.into_iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push('"');
        // A quoted text field can still be evaluated as a formula by spreadsheet programs.
        if !numeric(s)
            && (s.starts_with(['\t', '\r', '\n'])
                || s.trim_start()
                    .starts_with(['=', '+', '-', '@', '＝', '＋', '－', '＠']))
        {
            out.push('\'');
        }
        for ch in s.chars() {
            if ch == '"' {
                out.push('"');
            }
            out.push(ch);
        }
        out.push('"');
    }
    out.push_str("\r\n");
}
fn time(sec: i64, ms: Option<i64>, zone: Zone) -> Result<String> {
    let stamp = sec
        .checked_add(zone.offset())
        .and_then(|s| chrono::DateTime::from_timestamp(s, 0))
        .ok_or_else(|| bad("流水时间超出范围"))?;
    let mut value = stamp.format("%Y-%m-%d %H:%M:%S").to_string();
    if let Some(n) = ms {
        value.push_str(&format!(".{n:03}"));
    }
    Ok(value)
}
fn wallet(name: &str) -> String {
    match name {
        "spot" => "现货账户".into(),
        "funding" => "资金账户".into(),
        "earn" => "活期赚币".into(),
        "earn_budget" => "活期奖励专户".into(),
        "futures" => "合约账户".into(),
        "withdrawal" => "提币冻结".into(),
        "merchant_bond" => "U 商履约保证金".into(),
        w if w.starts_with("margin:") => format!("{} 逐仓", &w[7..]),
        w => w.into(),
    }
}
fn ledger_line(out: &mut String, r: &SqliteRow, uid: &str, zone: Zone) -> Result<()> {
    csv_line(
        out,
        [
            uid,
            &time(r.get("created"), None, zone)?,
            &wallet(r.get("wallet")),
            r.get("asset"),
            r.get("reason"),
            &fmt(r.get("free_delta")),
            &fmt(r.get("held_delta")),
            &fmt(r.get("free_after")),
            &fmt(r.get("held_after")),
            &r.get::<i64, _>("seq").to_string(),
            r.get("ref"),
        ],
    );
    Ok(())
}
fn trade_line(
    out: &mut String,
    r: &SqliteRow,
    uid: &str,
    zone: Zone,
    extended: bool,
) -> Result<()> {
    let side = r.get::<&str, _>("side");
    let fill = order_fills::account_execution(r);
    let base = crate::trade::commissions::asset_for(r.get("venue"), side, r.get("symbol"));
    let (mut paid, mut asset, mut waived, mut waived_asset, mut status) =
        (String::new(), "", String::new(), "", "缺少历史凭证");
    if let Some(amount) = r.get::<Option<i64>, _>("paid") {
        paid = fmt(amount);
        asset = base;
        waived = fmt(r.get("waived"));
        waived_asset = base;
        status = if r.get::<bool, _>("pending_at_request") {
            "BNB 抵扣待结算"
        } else {
            match r.get::<Option<&str>, _>("bnb_state") {
                Some("applied") => {
                    paid = fmt(r.get("bnb_amount"));
                    asset = "BNB";
                    "BNB 已抵扣"
                }
                Some("standard") => "按原币种收取",
                Some("pending") => "BNB 抵扣待结算",
                _ => "已核对",
            }
        };
    }
    let purpose = if r.get::<&str, _>("venue") == "spot" {
        "现货成交"
    } else if r.get::<&str, _>("intent") == "close" {
        "平仓"
    } else {
        "开仓"
    };
    let role = match fill["role"].as_str() {
        Some("maker") => "挂单",
        Some("taker") => "吃单",
        _ => "",
    };
    let pnl = r
        .get::<Option<i64>, _>("realized_pnl")
        .map(fmt)
        .unwrap_or_default();
    let frozen = r.get::<bool, _>("pending_at_request");
    let details = if frozen {
        &Value::Null
    } else {
        &fill["commission"]
    };
    let label = match details["invite"]["state"].as_str() {
        Some("credited") => "已到账",
        Some("zero") => "未分配",
        Some("excluded") => "不符合条件",
        Some("dust") => "低于入账精度",
        _ => "",
    };
    csv_line(
        out,
        [
            uid,
            &time(r.get("created"), r.get("subsecond_ms"), zone)?,
            &wallet(r.get("wallet")),
            &format!("{}/USDT", r.get::<&str, _>("symbol")),
            if side == "buy" { "买入" } else { "卖出" },
            purpose,
            role,
            fill["price"].as_str().unwrap(),
            fill["quantity"].as_str().unwrap(),
            fill["amount"].as_str().unwrap(),
            &paid,
            asset,
            &waived,
            waived_asset,
            status,
            &pnl,
            fill["seq"].as_str().unwrap(),
            r.get("id"),
            fill["commission"]["xlan"]["delta"].as_str().unwrap_or(""),
            fill["commission"]["xlan"]["refund"].as_str().unwrap_or(""),
            if r.get::<Option<i64>, _>("xlan_refund")
                .is_some_and(|n| n > 0)
            {
                base
            } else {
                ""
            },
            fill["commission"]["xlan"]["id"].as_str().unwrap_or(""),
            &r.get::<Option<i64>, _>("vip_level")
                .map(|n| n.to_string())
                .unwrap_or_default(),
            details["vip"]["amount"].as_str().unwrap_or(""),
            details["vip"]["asset"].as_str().unwrap_or(""),
            fill["commission"]["vip"]["id"].as_str().unwrap_or(""),
            details["invite"]["amount"].as_str().unwrap_or(""),
            details["invite"]["asset"].as_str().unwrap_or(""),
            label,
            details["invite"]["id"].as_str().unwrap_or(""),
        ]
        .into_iter()
        .take(if extended {
            TRADES.len()
        } else {
            TRADES.len() - 4
        }),
    );
    Ok(())
}

async fn items(c: &mut SqliteConnection, job: &SqliteRow, terms: &Terms) -> Result<Vec<SqliteRow>> {
    let reads_fills = terms.kind == "trades";
    let mut q = QueryBuilder::<Sqlite>::new("SELECT ");
    let alias = if reads_fills {
        q.push(order_fills::ACCOUNT_COLUMNS)
            .push(order_fills::ACCOUNT_CLOSE_COLUMNS)
            .push(",t.created,EXISTS(SELECT 1 FROM statement_pending_fees p WHERE p.statement=")
            .push_bind(job.get::<i64, _>("seq"))
            .push(" AND p.fee=bp.bnb_id) pending_at_request")
            .push(order_fills::ACCOUNT_SOURCE)
            .push(order_fills::ACCOUNT_FEES);
        "t"
    } else {
        q.push("m.* FROM movements m");
        "m"
    };
    q.push(" WHERE ")
        .push(alias)
        .push(".uid=")
        .push_bind(job.get::<String, _>("uid"))
        .push(" AND ")
        .push(alias)
        .push(".created>=")
        .push_bind(job.get::<i64, _>("start_sec"))
        .push(" AND ")
        .push(alias)
        .push(".created<")
        .push_bind(job.get::<i64, _>("end_sec"))
        .push(" AND ")
        .push(alias)
        .push(".seq<=")
        .push_bind(job.get::<i64, _>("watermark"));
    if let Some(account) = &terms.account {
        q.push(" AND ").push(alias).push(".wallet");
        if account == "margin" {
            q.push(" GLOB 'margin:*'");
        } else {
            q.push("=").push_bind(account.clone());
        }
    }
    if let Some(asset) = &terms.asset {
        q.push(if reads_fills {
            " AND t.symbol="
        } else {
            " AND m.asset="
        })
        .push_bind(asset.clone());
    }
    q.push(if reads_fills {
        " AND (t.created,t.seq,t.side)>("
    } else {
        " AND (m.created,m.seq)>("
    })
    .push_bind(job.get::<i64, _>("cursor_sec"))
    .push(",")
    .push_bind(job.get::<i64, _>("cursor_seq"));
    if reads_fills {
        q.push(",").push_bind(job.get::<String, _>("cursor_side"));
    }
    q.push(if reads_fills {
        ") ORDER BY t.created,t.seq,t.side LIMIT "
    } else {
        ") ORDER BY m.created,m.seq LIMIT "
    })
    .push_bind(PAGE);
    Ok(q.build().fetch_all(c).await?)
}
async fn append(a: &App, job: &SqliteRow) -> Result<()> {
    let report = job.get::<i64, _>("seq");
    let part = job.get::<i64, _>("parts");
    let uid = job.get::<&str, _>("uid");
    let form = terms(job)?;
    let rows = {
        let mut c = a.trade_reads.acquire().await?;
        items(&mut c, job, &form).await?
    };
    let ledger = form.kind == "ledger";
    // Resume any already-started export using the header committed in part 0.
    let extended=ledger||part==0||sqlx::query_scalar::<_,bool>(
        "SELECT instr(substr(CAST(data AS TEXT),1,1024),'邀请返费凭证')>0 FROM statement_csv_parts WHERE statement=? AND part=0"
    ).bind(report).fetch_one(&a.trade_reads).await?;
    let mut out = String::new();
    if part == 0 {
        out.push('\u{feff}');
        csv_line(
            &mut out,
            if ledger { LEDGER } else { TRADES }
                .iter()
                .map(|&name| match (form.zone, name) {
                    (Zone::Utc, "时间(UTC+8)") => "时间(UTC)",
                    (Zone::Utc, "成交时间(UTC+8)") => "成交时间(UTC)",
                    _ => name,
                }),
        );
    }
    for r in &rows {
        if ledger {
            ledger_line(&mut out, r, uid, form.zone)?;
        } else {
            trade_line(&mut out, r, uid, form.zone, extended)?;
        }
    }
    let mut sec = job.get::<i64, _>("cursor_sec");
    let mut seq = job.get::<i64, _>("cursor_seq");
    let mut side = job.get::<&str, _>("cursor_side");
    if let Some(last) = rows.last() {
        sec = last.get("created");
        seq = last.get("seq");
        if !ledger {
            side = last.get("side");
        }
    }
    let done = rows.len() < PAGE as usize;
    let at = now_ms();
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let updated=sqlx::query("UPDATE account_statements SET cursor_sec=?,cursor_seq=?,cursor_side=?,parts=parts+?,rows_written=rows_written+?,byte_count=byte_count+?,next_ms=?,state=?,ready_ms=?,expires_ms=? WHERE seq=? AND state='generating' AND parts=?")
        .bind(sec).bind(seq).bind(side).bind(!out.is_empty()).bind(rows.len() as i64).bind(out.len() as i64).bind(at)
        .bind(if done {"ready"} else {"generating"}).bind(done.then_some(at)).bind(done.then_some(at+RETENTION_MS))
        .bind(report).bind(part).execute(&mut *tx).await?;
    if updated.rows_affected() == 0 {
        return Ok(());
    }
    if !out.is_empty() {
        sqlx::query("INSERT INTO statement_csv_parts VALUES(?,?,?,?)")
            .bind(report)
            .bind(part)
            .bind(digest(out.as_bytes()))
            .bind(out.into_bytes())
            .execute(&mut *tx)
            .await?;
    }
    if done {
        sqlx::query("DELETE FROM statement_pending_fees WHERE statement=?")
            .bind(report)
            .execute(&mut *tx)
            .await?;
        if form.notify_email {
            sqlx::query("INSERT INTO statement_ready_mail(seq,mail_id,ready_ms) VALUES(?,?,?)")
                .bind(report)
                .bind(id())
                .bind(at)
                .execute(&mut *tx)
                .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}
async fn step(a: &App) -> Result<bool> {
    let at = now_ms();
    if let Some(report)=sqlx::query_scalar::<_,i64>("SELECT seq FROM account_statements WHERE state='ready' AND expires_ms<=? UNION ALL SELECT seq FROM account_statements WHERE state='failed' AND purged=0 LIMIT 1")
        .bind(at).fetch_optional(&a.db).await? {
        let mut tx=a.writer.begin_with("BEGIN IMMEDIATE").await?;
        // Retire expired content in small writes even when a report spans millions of rows.
        let n=sqlx::query("DELETE FROM statement_csv_parts WHERE statement=?1 AND part IN (SELECT part FROM statement_csv_parts WHERE statement=?1 ORDER BY part LIMIT 16)")
            .bind(report).execute(&mut *tx).await?.rows_affected();
        if n<16 {
            sqlx::query("UPDATE account_statements SET purged=1,state=CASE state WHEN 'ready' THEN 'expired' ELSE state END WHERE seq=?").bind(report).execute(&mut *tx).await?;
            sqlx::query("DELETE FROM statement_pending_fees WHERE statement=?").bind(report).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        // Continue to the generation queue so cleanup cannot starve new statements.
        if n>0 {tokio::task::yield_now().await;}
    }
    let job=sqlx::query("SELECT * FROM account_statements WHERE state='generating' AND next_ms<=? ORDER BY next_ms,seq LIMIT 1")
        .bind(at).fetch_optional(&a.db).await?;
    let Some(job) = job else {
        return Ok(false);
    };
    if let Err(e) = append(a, &job).await {
        let state = if e.0.is_client_error() {
            "failed"
        } else {
            "generating"
        };
        sqlx::query("UPDATE account_statements SET state=?,next_ms=? WHERE seq=? AND state='generating' AND parts=?")
            .bind(state).bind(at+10000).bind(job.get::<i64,_>("seq")).bind(job.get::<i64,_>("parts")).execute(&a.writer).await?;
        return Err(e);
    }
    Ok(true)
}
pub async fn worker(a: App) {
    loop {
        let delay = match step(&a).await {
            Ok(true) => 4,
            Ok(false) => 900,
            Err(e) => {
                eprintln!("个人账单生成：{}", e.1);
                1000
            }
        };
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
}
