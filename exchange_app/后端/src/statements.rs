use crate::{api, auth, core::*};
use axum::{
    Json,
    body::{Body, Bytes},
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::Response,
};
use chrono::{Datelike, NaiveDate};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

mod generate;
pub use generate::worker;
type Reply = Result<Json<Value>>;

const MONTHLY_LIMIT: i64 = 15;
const BEIJING: i64 = 8 * 3600;
const DAY: i64 = 86400;
const RETENTION_MS: i64 = 7 * DAY * 1000;

#[derive(Default, Clone, Copy, Deserialize, Serialize)]
enum Zone {
    #[default]
    #[serde(rename = "UTC+8")]
    Beijing,
    #[serde(rename = "UTC")]
    Utc,
}
impl Zone {
    fn default_zone(&self) -> bool {
        matches!(self, Self::Beijing)
    }
    fn offset(self) -> i64 {
        if self.default_zone() { BEIJING } else { 0 }
    }
    fn today(self, at: i64) -> NaiveDate {
        chrono::DateTime::from_timestamp(at / 1000 + self.offset(), 0)
            .unwrap()
            .date_naive()
    }
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Terms {
    kind: String,
    start_date: String,
    end_date: String,
    #[serde(default)]
    account: Option<String>,
    #[serde(default)]
    asset: Option<String>,
    #[serde(default)]
    notify_email: bool,
    // Keep canonical request bytes and idempotent retries for legacy exports.
    #[serde(default, skip_serializing_if = "Zone::default_zone")]
    zone: Zone,
}
fn midnight(date: NaiveDate, zone: Zone) -> i64 {
    date.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp() - zone.offset()
}
impl Terms {
    fn period(&self, at: i64) -> Result<(i64, i64)> {
        let parse = |s: &str| {
            NaiveDate::parse_from_str(s, "%Y-%m-%d")
                .ok()
                .filter(|day| day.year() >= 1970 && day.to_string() == s)
                .ok_or_else(|| bad("日期应为年-月-日"))
        };
        let start = parse(&self.start_date)?;
        let end = parse(&self.end_date)?;
        ensure(
            start <= end && end <= self.zone.today(at) && (end - start).num_days() < 366,
            "每份账单可选截至今天的 1 至 366 个自然日",
        )?;
        ensure(
            matches!(self.kind.as_str(), "ledger" | "trades"),
            "账单类型无效",
        )?;
        if let Some(account) = self.account.as_deref() {
            ensure(
                matches!(account, "spot" | "margin" | "futures")
                    || crate::margin::Market::wallet(account).is_some()
                    || (self.kind == "ledger"
                        && matches!(
                            account,
                            "funding"
                                | "withdrawal"
                                | "merchant_bond"
                                | "earn"
                                | "earn_budget"
                                | "xlan_pool"
                                | "convert_inventory"
                                | "lending"
                        )),
                "账户与账单类型不符",
            )?;
        }
        if let Some(asset) = self.asset.as_deref() {
            ensure(
                BASES.contains(&asset)
                    || (self.kind == "ledger" && matches!(asset, "USDT" | "XLAN")),
                "币种或交易对无效",
            )?;
        }
        Ok((midnight(start, self.zone), midnight(end, self.zone) + DAY))
    }
    fn name(&self, id: &str) -> String {
        format!(
            "exchange-{}-{}-{}-{id}.csv",
            self.kind, self.start_date, self.end_date
        )
    }
}
fn terms(row: &SqliteRow) -> Result<Terms> {
    serde_json::from_str(row.get("terms")).map_err(|_| bad("账单申请记录不完整"))
}
fn describe(r: &SqliteRow, at: i64) -> Result<Value> {
    let terms = terms(r)?;
    let expires = r.get::<Option<i64>, _>("expires_ms");
    let state = if expires.is_some_and(|e| e <= at) {
        "expired"
    } else {
        r.get("state")
    };
    let id: &str = r.get("id");
    Ok(
        json!({"id":id,"terms":terms,"filename":terms.name(id),"state":state,
        "createdMs":r.get::<i64,_>("created_ms"),"readyMs":r.get::<Option<i64>,_>("ready_ms"),"expiresMs":expires,
        "rows":r.get::<i64,_>("rows_written").to_string(),"bytes":r.get::<i64,_>("byte_count").to_string()}),
    )
}
async fn used(c: &mut SqliteConnection, uid: &str, at: i64) -> Result<i64> {
    // Selecting UTC does not reset the shared calendar-month export quota.
    let month = midnight(Zone::Beijing.today(at).with_day(1).unwrap(), Zone::Beijing) * 1000;
    Ok(
        sqlx::query_scalar("SELECT COUNT(*) FROM account_statements WHERE uid=? AND created_ms>=?")
            .bind(uid)
            .bind(month)
            .fetch_one(c)
            .await?,
    )
}
pub async fn create(State(a): State<App>, h: HeaderMap, Json(form): Json<Terms>) -> Reply {
    let key = api::command_nonce(&h)?;
    let at = now_ms();
    let (start, end) = form.period(at)?;
    let body = serde_json::to_string(&form).map_err(|_| bad("账单筛选无效"))?;
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = auth::user(&mut tx, &h).await?;
    ensure(u.role == "customer", "请使用顾客账户生成个人账单")?;
    if let Some(row) = sqlx::query("SELECT * FROM account_statements WHERE uid=? AND request_key=?")
        .bind(&u.id)
        .bind(key)
        .fetch_optional(&mut *tx)
        .await?
    {
        ensure(
            row.get::<&str, _>("terms") == body,
            "操作编号已用于其他账单",
        )?;
        return Ok(Json(json!({"owner":u.id,"item":describe(&row,at)?})));
    }
    if used(&mut tx, &u.id, at).await? >= MONTHLY_LIMIT {
        return Err(Error(
            StatusCode::TOO_MANY_REQUESTS,
            "本月 15 份账单额度已用完，可下载已有账单".into(),
        ));
    }
    let watermark_sql = if form.kind == "ledger" {
        "SELECT COALESCE(MAX(seq),0) FROM movements WHERE uid=?"
    } else {
        "SELECT COALESCE(MAX(seq),0) FROM account_ticks WHERE uid=?"
    };
    let watermark: i64 = sqlx::query_scalar(watermark_sql)
        .bind(&u.id)
        .fetch_one(&mut *tx)
        .await?;
    let row=sqlx::query("INSERT INTO account_statements(id,uid,request_key,terms,kind,start_sec,end_sec,watermark,cursor_sec,created_ms,next_ms) VALUES(?,?,?,?,?,?,?,?,?,?,?) RETURNING *")
        .bind(id()).bind(&u.id).bind(key).bind(body).bind(&form.kind).bind(start).bind(end)
        .bind(watermark).bind(start-1).bind(at).bind(at).fetch_one(&mut *tx).await?;
    if form.kind == "trades" {
        sqlx::query("INSERT INTO statement_pending_fees SELECT ?,seq FROM bnb_fee_fills WHERE uid=? AND state='pending' AND fill_seq<=?")
            .bind(row.get::<i64,_>("seq")).bind(&u.id).bind(watermark).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(Json(json!({"owner":u.id,"item":describe(&row,at)?})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    before: Option<i64>,
    limit: Option<i64>,
}
pub async fn history(State(a): State<App>, h: HeaderMap, Query(q): Query<Page>) -> Reply {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    ensure(u.role == "customer", "请使用顾客账户查看个人账单")?;
    list(&mut tx, &u.id, q).await
}
pub async fn staff_history(
    State(a): State<App>,
    h: HeaderMap,
    Path(owner): Path<String>,
    Query(q): Query<Page>,
) -> Reply {
    let mut tx = a.db.begin().await?;
    auth::user(&mut tx, &h).await?.admin()?;
    ensure(
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM users WHERE id=? AND role='customer')",
        )
        .bind(&owner)
        .fetch_one(&mut *tx)
        .await?,
        "顾客账户不存在",
    )?;
    list(&mut tx, &owner, q).await
}
async fn list(c: &mut SqliteConnection, owner: &str, q: Page) -> Reply {
    let limit = q.limit.unwrap_or(10);
    ensure(
        (1..=50).contains(&limit) && q.before.is_none_or(|b| b > 0),
        "账单分页位置或数量无效",
    )?;
    let rows = sqlx::query(
        "SELECT * FROM account_statements WHERE uid=? AND seq<? ORDER BY seq DESC LIMIT ?",
    )
    .bind(owner)
    .bind(q.before.unwrap_or(i64::MAX))
    .bind(limit + 1)
    .fetch_all(&mut *c)
    .await?;
    let at = now_ms();
    let n = used(c, owner, at).await?;
    let items = rows
        .iter()
        .take(limit as usize)
        .map(|r| describe(r, at))
        .collect::<Result<Vec<_>>>()?;
    let next = (rows.len() > limit as usize)
        .then(|| rows[limit as usize - 1].get::<i64, _>("seq").to_string());
    Ok(Json(
        json!({"owner":owner,"items":items,"next":next,"used":n,"monthlyLimit":MONTHLY_LIMIT,"today":Zone::Beijing.today(at).to_string(),"utcToday":Zone::Utc.today(at).to_string()}),
    ))
}

pub(crate) async fn support_card(
    c: &mut SqliteConnection,
    owner: &str,
    id: &str,
) -> Result<Option<Value>> {
    let Some(row) = sqlx::query("SELECT * FROM account_statements WHERE uid=? AND id=?")
        .bind(owner)
        .bind(id)
        .fetch_optional(c)
        .await?
    else {
        return Ok(None);
    };
    let item = describe(&row, now_ms())?;
    let t = &item["terms"];
    Ok(Some(
        json!({"asset":"份","amount":"1","state":item["state"],"created":row.get::<i64,_>("created_ms")/1000,
        "statement":{"kind":t["kind"],"account":t["account"],"asset":t["asset"],"startDate":t["startDate"],
        "endDate":t["endDate"],"zone":t["zone"],"rows":item["rows"],"readyMs":item["readyMs"],"expiresMs":item["expiresMs"]}}),
    ))
}

pub async fn download(
    State(a): State<App>,
    h: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response> {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let r = sqlx::query("SELECT * FROM account_statements WHERE uid=? AND id=?")
        .bind(&u.id)
        .bind(&id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| Error(StatusCode::NOT_FOUND, "找不到这份个人账单".into()))?;
    let expires = r.get::<Option<i64>, _>("expires_ms");
    if expires.is_some_and(|e| e <= now_ms()) || r.get::<&str, _>("state") == "expired" {
        return Err(Error(StatusCode::GONE, "账单下载已过期，可重新申请".into()));
    }
    if r.get::<&str, _>("state") != "ready" {
        return Err(Error(
            StatusCode::CONFLICT,
            "账单尚未生成，请查看导出记录".into(),
        ));
    }
    let report = r.get::<i64, _>("seq");
    let parts = r.get::<i64, _>("parts");
    let length = r.get::<i64, _>("byte_count");
    let filename = terms(&r)?.name(&id);
    tx.commit().await?;
    let stream = futures_util::stream::try_unfold(
        (a.db, h, 0_i64),
        move |(db, headers, part)| async move {
            if part == parts {
                return Ok(None);
            }
            let mut read = db.begin().await.map_err(std::io::Error::other)?;
            let user = auth::user(&mut read, &headers)
                .await
                .map_err(|_| std::io::Error::other("账单下载会话已失效"))?;
            let (blob, expected):(Vec<u8>,String)=sqlx::query_as("SELECT p.data,p.sha256 FROM statement_csv_parts p JOIN account_statements s ON s.seq=p.statement WHERE p.statement=? AND p.part=? AND s.uid=? AND s.state='ready' AND s.expires_ms>?")
            .bind(report).bind(part).bind(&user.id).bind(now_ms()).fetch_one(&mut *read).await.map_err(std::io::Error::other)?;
            read.commit().await.map_err(std::io::Error::other)?;
            if digest(&blob) != expected {
                return Err(std::io::Error::other("账单文件校验失败，请重新生成"));
            }
            Ok::<_, std::io::Error>(Some((Bytes::from(blob), (db, headers, part + 1))))
        },
    );
    Response::builder()
        .header(header::CONTENT_TYPE, "text/csv; charset=utf-8")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{filename}\""),
        )
        .header(header::CONTENT_LENGTH, length)
        .header(header::CACHE_CONTROL, "private, no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(Body::from_stream(stream))
        .map_err(|_| unavailable("账单下载暂时不可用"))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn original_form_and_explicit_beijing_have_identical_request_keys() {
        let body = r#"{"kind":"ledger","startDate":"2024-02-29","endDate":"2024-03-01","account":null,"asset":null,"notifyEmail":false}"#;
        let mut data = serde_json::from_str::<Value>(body).unwrap();
        for zone in [None, Some("UTC+8")] {
            if let Some(zone) = zone {
                data["zone"] = json!(zone);
            }
            let t: Terms = serde_json::from_value(data.clone()).unwrap();
            assert_eq!(serde_json::to_string(&t).unwrap(), body);
        }
        data["zone"] = json!("UTC-8");
        assert!(serde_json::from_value::<Terms>(data).is_err());
    }
    #[test]
    fn timezone_affects_endpoints_and_today_at_local_midnight() {
        let mut t:Terms=serde_json::from_value(json!({"kind":"ledger","startDate":"2024-02-29","endDate":"2024-02-29","notifyEmail":false})).unwrap();
        let start = midnight(NaiveDate::from_ymd_opt(2024, 2, 29).unwrap(), Zone::Beijing);
        assert_eq!(t.period(start * 1000).unwrap(), (start, start + DAY));
        t.zone = Zone::Utc;
        assert!(t.period((start + BEIJING) * 1000 - 1).is_err());
        assert_eq!(
            t.period((start + BEIJING) * 1000).unwrap(),
            (start + BEIJING, start + BEIJING + DAY)
        );
    }
}
