use crate::{api, auth, core::*, merchant};
use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
use std::time::Duration;
pub mod hours;
use hours::Hours;

const TABLES: &str = "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN('c2c_shop_events','c2c_shop_status','c2c_shop_bookings','c2c_shop_jobs','c2c_shop_pauses')";
const EVIDENCE: &str = "SELECT EXISTS(SELECT 1 FROM commands WHERE json_type(result,'$.businessEvent')='object') OR EXISTS(SELECT 1 FROM sqlite_schema WHERE name='c2c_shop_order_guard')";
const BREAK_MS: i64 = 3_600_000;
const CHUNK: i64 = 32;

pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar(TABLES).fetch_one(&mut *c).await?;
    if n != 5 {
        ensure(
            n == 0
                && !sqlx::query_scalar::<_, bool>(EVIDENCE)
                    .fetch_one(&mut *c)
                    .await?,
            "商家营业与库存记录不完整，请核对备份",
        )?;
    }
    sqlx::raw_sql(include_str!("../c2c_business.sql"))
        .execute(c)
        .await?;
    Ok(())
}
fn conflict(s: &str) -> Error {
    Error(StatusCode::CONFLICT, s.to_owned())
}

#[derive(Default)]
struct Shop {
    event: i64,
    mode: Option<String>,
    due: Option<i64>,
    schedule: Option<Hours>,
    processing: bool,
}
impl Shop {
    fn mode(&self) -> &str {
        self.mode.as_deref().unwrap_or("open")
    }
    fn expired(&self, at: i64) -> bool {
        self.due.is_some_and(|d| d <= at)
    }
    async fn read(c: &mut SqliteConnection, owner: &str) -> Result<Self> {
        let row=sqlx::query("SELECT e.seq,e.mode,e.due_ms,e.schedule,EXISTS(SELECT 1 FROM c2c_shop_jobs j WHERE j.owner=s.owner) processing FROM c2c_shop_status s JOIN c2c_shop_events e ON e.seq=s.event WHERE s.owner=?").bind(owner).fetch_optional(c).await?;
        let Some(r) = row else {
            return Ok(Self::default());
        };
        let schedule = r
            .get::<Option<&str>, _>("schedule")
            .map(serde_json::from_str)
            .transpose()
            .map_err(|_| bad("营业时段数据无效"))?;
        Ok(Self {
            event: r.get("seq"),
            mode: Some(r.get("mode")),
            due: r.get("due_ms"),
            schedule,
            processing: r.get("processing"),
        })
    }
    fn effective(&self, at: i64) -> &str {
        if self.expired(at) {
            "closed"
        } else {
            self.mode()
        }
    }
    fn describe(&self, owner: &str, at: i64) -> Result<Value> {
        let (close, next) = self
            .schedule
            .as_ref()
            .map(|s| s.window(at))
            .transpose()?
            .unwrap_or((None, None));
        Ok(
            json!({"owner":owner,"revision":self.event.to_string(),"mode":self.effective(at),"dueMs":self.due,"schedule":self.schedule,
            "dueOffsetMinutes":self.due.map(|ms| Hours::offset_at(self.schedule.as_ref(),ms)).transpose()?,
            "processing":self.processing||self.expired(at),"serverTime":at,"windowEndsMs":close,"nextOpensMs":next}),
        )
    }
}
pub async fn allow(c: &mut SqliteConnection, owner: &str) -> Result<i64> {
    let row: Option<(i64, String, Option<i64>)> =
        sqlx::query_as("SELECT event,mode,due_ms FROM c2c_shop_status WHERE owner=?")
            .bind(owner)
            .fetch_optional(c)
            .await?;
    let Some((event, mode, due)) = row else {
        return Ok(0);
    };
    if mode != "open" || due.is_some_and(|t| t <= now_ms()) {
        return Err(conflict("商家已暂停接单，请重选营业中的广告"));
    }
    Ok(event)
}
pub async fn check_quote(c: &mut SqliteConnection, owner: &str, revision: i64) -> Result<()> {
    if allow(c, owner).await? != revision {
        return Err(conflict("商家营业状态已变更，请重新获取报价"));
    }
    Ok(())
}
pub async fn book(c: &mut SqliteConnection, order: &str, owner: &str) -> Result<()> {
    let revision = allow(c, owner).await?;
    if revision != 0 {
        let at = now_ms();
        let n=sqlx::query("INSERT INTO c2c_shop_bookings(order_id,event,accepted_ms) SELECT ?1,event,?2 FROM c2c_shop_status WHERE owner=?3 AND event=?4 AND mode='open' AND (due_ms IS NULL OR due_ms>?2)")
            .bind(order).bind(at).bind(owner).bind(revision).execute(c).await?.rows_affected();
        if n != 1 {
            return Err(conflict("本店营业时段已结束，请重选广告"));
        }
    }
    Ok(())
}
struct Transition<'a> {
    action: &'a str,
    mode: &'a str,
    at: i64,
    due: Option<i64>,
    schedule: Option<&'a Hours>,
    nonce: Option<&'a str>,
}
async fn append(
    c: &mut SqliteConnection,
    owner: &str,
    previous: i64,
    new: Transition<'_>,
) -> Result<Value> {
    let raw = new
        .schedule
        .map(serde_json::to_string)
        .transpose()
        .map_err(|_| bad("营业时段无法保存"))?;
    let at = now_ms().max(new.at);
    let seq=sqlx::query("INSERT INTO c2c_shop_events(owner,previous,action,mode,effective_ms,recorded_ms,due_ms,schedule,nonce) VALUES(?,?,?,?,?,?,?,?,?)")
        .bind(owner).bind((previous!=0).then_some(previous)).bind(new.action).bind(new.mode).bind(new.at).bind(at)
        .bind(new.due).bind(raw).bind(new.nonce).execute(c).await?.last_insert_rowid();
    Ok(
        json!({"revision":seq.to_string(),"previous":previous.to_string(),"owner":owner,"action":new.action,"mode":new.mode,
        "atMs":new.at,"dueMs":new.due,"schedule":new.schedule}),
    )
}
pub async fn change(c: &mut SqliteConnection, u: &User, v: &Value, nonce: &str) -> Result<Value> {
    u.active()?;
    ensure(
        u.role == "customer" && u.merchant == "approved",
        "请使用已审核的 U 商账户",
    )?;
    let action = choice(
        v,
        "action",
        &["break", "resume", "close", "open", "schedule"],
    )?;
    let shop = Shop::read(c, &u.id).await?;
    let at = now_ms();
    if shop.expired(at) || shop.processing {
        return Err(conflict("正在结算下架广告，请稍后刷新"));
    }
    if v["expected"].as_str() != Some(shop.event.to_string().as_str()) {
        return Err(conflict("营业状态已变化，请重新核对"));
    }
    let schedule = if action == "schedule" {
        ensure(v.get("schedule").is_some(), "请选择营业时段或全天手动营业")?;
        let new = Hours::parse(&v["schedule"])?;
        ensure(new != shop.schedule, "营业时段没有变化")?;
        new
    } else {
        ensure(v.get("schedule").is_none(), "调整营业时段请单独提交")?;
        shop.schedule.clone()
    };
    let end = schedule
        .as_ref()
        .map(|s| s.window(at))
        .transpose()?
        .and_then(|x| x.0);
    let within = schedule.is_none() || end.is_some();
    let (mode, due) = match action {
        "open" | "resume" => {
            ensure(
                shop.mode() == if action == "open" { "closed" } else { "break" },
                "请重新核对当前营业状态",
            )?;
            ensure(within, "当前不在设置的营业时段内")?;
            auth::protection::allow_outbound(c, &u.id).await?;
            merchant::ensure_bonded(c, &u.id).await?;
            ("open", end)
        }
        "break" => {
            ensure(shop.mode() == "open" && within, "当前不可开始休息")?;
            ("break", Some(end.unwrap_or(i64::MAX).min(at + BREAK_MS)))
        }
        "close" => {
            ensure(shop.mode() != "closed", "本店已经打烊")?;
            ("closed", None)
        }
        _ if shop.mode() == "closed" || !within => ("closed", None),
        _ if shop.mode() == "break" => (
            "break",
            Some(
                shop.due
                    .ok_or_else(|| bad("休息结束时间缺失"))?
                    .min(end.unwrap_or(i64::MAX)),
            ),
        ),
        _ => ("open", end),
    };
    let event = append(
        c,
        &u.id,
        shop.event,
        Transition {
            action,
            mode,
            at,
            due,
            schedule: schedule.as_ref(),
            nonce: Some(nonce),
        },
    )
    .await?;
    Ok(json!({"id":event["revision"],"businessEvent":event,"owner":u.id}))
}
pub async fn lookup(
    State(app): State<App>,
    h: HeaderMap,
    Json(v): Json<Value>,
) -> Result<Json<Value>> {
    ensure(v["kind"] == "c2c_business", "请选择营业操作")?;
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let r = api::committed(
        &mut tx,
        &u.id,
        api::command_nonce(&h)?,
        &digest(v.to_string().as_bytes()),
    )
    .await?;
    Ok(Json(json!({"owner":u.id,"item":r})))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    owner: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
}
pub async fn report(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<Page>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let owner = if let Some(id) = &q.owner {
        u.admin()?;
        ensure(uuid::Uuid::parse_str(id).is_ok(), "商家编号无效")?;
        id.as_str()
    } else {
        ensure(u.role == "customer", "请选择 U 商账户")?;
        &u.id
    };
    let at = now_ms();
    let shop = Shop::read(&mut tx, owner).await?;
    let limit = q.limit.unwrap_or(12);
    ensure(
        (1..=50).contains(&limit) && q.before.is_none_or(|x| x > 0),
        "营业记录分页参数无效",
    )?;
    let rows=sqlx::query("SELECT e.*,(SELECT count(*) FROM c2c_shop_pauses p WHERE p.event=e.seq) paused,
      (SELECT COALESCE(sum(-v.hold_delta),0) FROM c2c_shop_pauses p JOIN c2c_ad_changes v USING(listing,revision) WHERE p.event=e.seq) released
      FROM c2c_shop_events e WHERE e.owner=? AND e.seq<? ORDER BY e.seq DESC LIMIT ?")
        .bind(owner).bind(q.before.unwrap_or(i64::MAX)).bind(limit as i64+1).fetch_all(&mut *tx).await?;
    let mut result = shop.describe(owner, at)?;
    let (online,inventory):(i64,i64)=sqlx::query_as("SELECT count(*),COALESCE(sum(CASE a.side WHEN 'sell' THEN a.remaining ELSE 0 END),0) FROM c2c_ad_editions e JOIN ads a ON a.id=e.ad WHERE e.owner=? AND e.state='online'").bind(owner).fetch_one(&mut *tx).await?;
    result["onlineAds"] = json!(online);
    result["inventoryUSDT"] = json!(fmt(inventory));
    let items = rows
        .iter()
        .take(limit)
        .map(describe_event)
        .collect::<Result<Vec<_>>>()?;
    result["items"] = json!(items);
    result["next"] =
        json!((rows.len() > limit).then(|| rows[limit - 1].get::<i64, _>("seq").to_string()));
    Ok(Json(result))
}
fn describe_event(r: &SqliteRow) -> Result<Value> {
    let schedule = r
        .get::<Option<&str>, _>("schedule")
        .map(serde_json::from_str::<Hours>)
        .transpose()
        .map_err(|_| bad("营业记录时段无效"))?;
    let at: i64 = r.get("effective_ms");
    let due: Option<i64> = r.get("due_ms");
    let at_offset = Hours::offset_at(schedule.as_ref(), at)?;
    let due_offset = due
        .map(|ms| Hours::offset_at(schedule.as_ref(), ms))
        .transpose()?;
    Ok(
        json!({"revision":r.get::<i64,_>("seq").to_string(),"previous":r.get::<Option<i64>,_>("previous").unwrap_or(0).to_string(),
        "action":r.get::<&str,_>("action"),"mode":r.get::<&str,_>("mode"),"atMs":at,"atOffsetMinutes":at_offset,"recordedMs":r.get::<i64,_>("recorded_ms"),
        "dueMs":due,"dueOffsetMinutes":due_offset,"schedule":schedule,"pausedAds":r.get::<i64,_>("paused"),"releasedUSDT":fmt(r.get("released"))}),
    )
}
pub async fn public(c: &mut SqliteConnection, owner: &str, at: i64) -> Result<Option<Value>> {
    let s = Shop::read(c, owner).await?;
    if s.event == 0 {
        return Ok(None);
    }
    let offset = s
        .due
        .map(|ms| Hours::offset_at(s.schedule.as_ref(), ms))
        .transpose()?;
    Ok(Some(
        json!({"mode":s.effective(at),"dueMs":s.due,"dueOffsetMinutes":offset,"schedule":s.schedule}),
    ))
}
const WORK:&str="SELECT owner,event,kind FROM (
 SELECT owner,event,due_ms at,0 kind FROM c2c_shop_status WHERE due_ms<=?1
 UNION ALL SELECT owner,event,turn_ms,1 FROM c2c_shop_jobs WHERE turn_ms<=?1) ORDER BY at,owner LIMIT 1";
async fn next(app: &App) -> Result<bool> {
    let job: Option<(String, i64, i64)> = sqlx::query_as(WORK)
        .bind(now_ms())
        .fetch_optional(&app.db)
        .await?;
    let Some((owner, event, kind)) = job else {
        return Ok(false);
    };
    if let Err(error) = advance(app, &owner, event, kind).await {
        if kind == 0 {
            return Err(error);
        }
        // One listing with a failed release must not keep other shops at the back of the queue.
        sqlx::query("UPDATE c2c_shop_jobs SET turn_ms=? WHERE owner=? AND event=? AND turn_ms<=?")
            .bind(now_ms() + 1500)
            .bind(&owner)
            .bind(event)
            .bind(now_ms())
            .execute(&app.writer)
            .await?;
        eprintln!("商家广告暂停将重试 {owner} {}", error.1);
    }
    Ok(true)
}
async fn advance(app: &App, owner: &str, event: i64, kind: i64) -> Result<()> {
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    if kind == 0 {
        let at = now_ms();
        let s = Shop::read(&mut tx, owner).await?;
        if s.event != event || !s.expired(at) {
            return Ok(());
        }
        let action = if s.mode() == "break" {
            "break_end"
        } else {
            "hours_end"
        };
        append(
            &mut tx,
            owner,
            event,
            Transition {
                action,
                mode: "closed",
                at: s.due.unwrap(),
                due: None,
                schedule: s.schedule.as_ref(),
                nonce: None,
            },
        )
        .await?;
    } else {
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM c2c_shop_jobs WHERE owner=? AND event=?)",
        )
        .bind(owner)
        .bind(event)
        .fetch_one(&mut *tx)
        .await?;
        if !active {
            return Ok(());
        }
        // An account freeze or a merchant exit has priority over a voluntary pause and releases its own inventory.
        let restrict = crate::c2c_ad_cleanup::pending(&mut tx, owner).await?;
        let ads: Vec<String> = if restrict {
            Vec::new()
        } else {
            sqlx::query_scalar("SELECT ad FROM c2c_ad_editions WHERE owner=? AND state='online' ORDER BY seq LIMIT ?")
            .bind(owner).bind(CHUNK).fetch_all(&mut *tx).await?
        };
        for ad in &ads {
            crate::c2c_ads::shop_pause(&mut tx, owner, ad, event).await?;
        }
        if !restrict && ads.len() < CHUNK as usize {
            sqlx::query("DELETE FROM c2c_shop_jobs WHERE owner=? AND event=?")
                .bind(owner)
                .bind(event)
                .execute(&mut *tx)
                .await?;
        } else {
            sqlx::query("UPDATE c2c_shop_jobs SET turn_ms=? WHERE owner=?")
                .bind(now_ms() + if restrict { 250 } else { 1 })
                .bind(owner)
                .execute(&mut *tx)
                .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}
pub async fn worker(app: App) {
    loop {
        let delay = match next(&app).await {
            Ok(true) => 2,
            Ok(false) => 350,
            Err(e) => {
                eprintln!("商家营业下架将重试 {}", e.1);
                750
            }
        };
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
}

pub async fn audit(c: &mut SqliteConnection, mut emit: impl FnMut(Value)) -> Result<(i64, i64)> {
    use futures_util::TryStreamExt;
    let n: i64 = sqlx::query_scalar(TABLES).fetch_one(&mut *c).await?;
    if n != 5 {
        let missing = n != 0 || sqlx::query_scalar::<_, bool>(EVIDENCE).fetch_one(c).await?;
        if missing {
            emit(json!({"checks":["shop_records_missing"]}));
        }
        return Ok((0, i64::from(missing)));
    }
    let mut issues = 0;
    {
        let mut rows = sqlx::query(include_str!("c2c_business/checks.sql")).fetch(&mut *c);
        while let Some(r) = rows.try_next().await? {
            issues += 1;
            emit(json!({"user":r.get::<&str,_>("owner"),"checks":[r.get::<&str,_>("code")]}));
        }
    }
    let mut count = 0;
    let mut rows=sqlx::query("SELECT e.*,p.mode prior_mode,p.due_ms prior_due,p.schedule prior_schedule,c.result approval FROM c2c_shop_events e
      LEFT JOIN c2c_shop_events p ON p.seq=e.previous LEFT JOIN commands c ON c.uid=e.owner AND c.nonce=e.nonce ORDER BY e.seq").fetch(c);
    while let Some(r) = rows.try_next().await? {
        count += 1;
        let raw = r.get::<Option<&str>, _>("schedule");
        let check = (|| -> Option<bool> {
            let raw_value = match raw {
                Some(x) => serde_json::from_str(x).ok()?,
                None => Value::Null,
            };
            let schedule = Hours::parse(&raw_value).ok()?;
            let at: i64 = r.get("effective_ms");
            let before = r.get::<Option<&str>, _>("prior_mode").unwrap_or("open");
            let prior_due = r.get::<Option<i64>, _>("prior_due");
            let action: &str = r.get("action");
            let end = schedule
                .as_ref()
                .map(|s| s.window(at))
                .transpose()
                .ok()?
                .and_then(|x| x.0);
            let within = schedule.is_none() || end.is_some();
            let previous = r.get::<Option<i64>, _>("previous").unwrap_or(0);
            let (mode, due) = match action {
                "break" if before == "open" && within => {
                    ("break", Some((at + BREAK_MS).min(end.unwrap_or(i64::MAX))))
                }
                "open" if before == "closed" && within => ("open", end),
                "resume" if before == "break" && within => ("open", end),
                "close" if before != "closed" => ("closed", None),
                "schedule" if raw != r.get::<Option<&str>, _>("prior_schedule") => {
                    if before == "closed" || !within {
                        ("closed", None)
                    } else if before == "break" {
                        ("break", Some(prior_due?.min(end.unwrap_or(i64::MAX))))
                    } else {
                        ("open", end)
                    }
                }
                "hours_end" if before == "open" && prior_due == Some(at) => ("closed", None),
                "break_end" if before == "break" && prior_due == Some(at) => ("closed", None),
                _ => return Some(false),
            };
            let owner: &str = r.get("owner");
            let rev = r.get::<i64, _>("seq").to_string();
            if r.get::<Option<&str>, _>("nonce").is_some() {
                let approval: Value =
                    serde_json::from_str(r.get::<Option<&str>, _>("approval")?).ok()?;
                if approval["owner"] != owner
                    || approval["id"] != rev
                    || approval["businessEvent"]
                        != json!({"owner":owner,"revision":rev,"previous":previous.to_string(),"action":action,"mode":mode,"atMs":at,"dueMs":due,"schedule":schedule})
                    || prior_due.is_some_and(|d| d <= at)
                {
                    return Some(false);
                }
            }
            Some(
                r.get::<&str, _>("mode") == mode
                    && r.get::<Option<i64>, _>("due_ms") == due
                    && (action == "schedule" || raw == r.get::<Option<&str>, _>("prior_schedule")),
            )
        })();
        if check != Some(true) {
            issues += 1;
            emit(
                json!({"user":r.get::<&str,_>("owner"),"checks":["shop_schedule_or_authorization"]}),
            );
        }
    }
    Ok((count, issues))
}
