use crate::{auth, core::*};
use axum::{
    Extension, Json, Router,
    extract::{Request, State},
    http::{HeaderMap, StatusCode, header::RETRY_AFTER},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};
use sqlx::{SqlitePool, sqlite::SqliteConnectOptions};
use std::sync::{
    Arc,
    atomic::{AtomicU64, AtomicUsize, Ordering},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

#[derive(Clone)]
pub struct Reports(Arc<Resources>);
struct Resources {
    readers: SqlitePool,
    slots: Arc<Semaphore>,
    capacity: usize,
    peak: AtomicUsize,
    admitted: AtomicU64,
    busy: AtomicU64,
}

impl Reports {
    pub async fn open(db: &SqlitePool) -> Result<Self> {
        let capacity = match std::env::var("EXCHANGE_AUDIT_READERS") {
            Err(std::env::VarError::NotPresent) => 2,
            value => value
                .ok()
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|n| (1..=8).contains(n))
                .ok_or_else(|| bad("EXCHANGE_AUDIT_READERS 须为 1 至 8 的整数"))?,
        };
        Self::with_capacity(db, capacity).await
    }
    async fn with_capacity(db: &SqlitePool, capacity: usize) -> Result<Self> {
        let options = SqliteConnectOptions::new()
            .filename(db.connect_options().get_filename())
            .read_only(true)
            .foreign_keys(true)
            .pragma("query_only", "ON");
        let readers = ledger_pool(capacity as u32).connect_with(options).await?;
        Ok(Self(Arc::new(Resources {
            readers,
            slots: Arc::new(Semaphore::new(capacity)),
            capacity,
            peak: AtomicUsize::new(0),
            admitted: AtomicU64::new(0),
            busy: AtomicU64::new(0),
        })))
    }
    pub fn stats(&self) -> Value {
        let r = &self.0;
        json!({"capacity":r.capacity,"inFlight":r.capacity-r.slots.available_permits(),
               "peak":r.peak.load(Ordering::Relaxed),"admitted":r.admitted.load(Ordering::Relaxed),
               "busy":r.busy.load(Ordering::Relaxed)})
    }
}

// Blocking SQLite readers retain a clone until the actual scan ends, including
// when the HTTP client disconnects before the blocking task completes.
pub type Lease = Extension<Arc<OwnedSemaphorePermit>>;

async fn admin(db: &SqlitePool, headers: &HeaderMap) -> Result<()> {
    let mut c = db.acquire().await?;
    auth::user(&mut c, headers).await?.admin()
}

#[derive(Clone)]
struct Admission {
    db: SqlitePool,
    reports: Reports,
    wal: crate::ledger_wal::Wal,
}

async fn admit(
    State(admission): State<Admission>,
    mut request: Request,
    next: Next,
) -> Result<Response> {
    let headers = request.headers().clone();
    admin(&admission.db, &headers).await?;
    let r = &admission.reports.0;
    if admission.wal.defer_audit() {
        let body = json!({"code":"AUDIT_BUSY","reason":"walCheckpoint","retryAfterMs":1000,
            "error":"账本正在回收写前日志，一秒后可刷新对账"});
        return Ok((
            StatusCode::TOO_MANY_REQUESTS,
            [(RETRY_AFTER, "1")],
            Json(body),
        )
            .into_response());
    }
    let Ok(permit) = r.slots.clone().try_acquire_owned() else {
        r.busy.fetch_add(1, Ordering::Relaxed);
        let body = json!({"code":"AUDIT_BUSY","retryAfterMs":1000,"error":"本进程对账名额已满，一秒后可刷新"});
        return Ok((
            StatusCode::TOO_MANY_REQUESTS,
            [(RETRY_AFTER, "1")],
            Json(body),
        )
            .into_response());
    };
    r.peak
        .fetch_max(r.capacity - r.slots.available_permits(), Ordering::Relaxed);
    r.admitted.fetch_add(1, Ordering::Relaxed);
    let permit = Arc::new(permit);
    request.extensions_mut().insert(permit.clone());
    let response = next.run(request).await;
    // A long WAL snapshot may predate an administrator's logout or device change.
    admin(&admission.db, &headers).await?;
    Ok(response)
}

pub fn routes(app: &App) -> Router {
    let admission = Admission {
        db: app.db.clone(),
        reports: app.audits.clone(),
        wal: app.wal.clone(),
    };
    let mut read_only = app.clone();
    read_only.db = app.audits.0.readers.clone();
    read_only.writer = read_only.db.clone();
    Router::new()
        .route(
            "/staff/auth/device-activity/audit",
            get(crate::auth::activity::audit::report),
        )
        .route(
            "/staff/account-protection/audit",
            get(crate::auth::protection::audit::report),
        )
        .route(
            "/orders/limits/audit",
            get(crate::order_limits::audit::report),
        )
        .route(
            "/spot/conditions/trailing/audit",
            get(crate::spot_conditions::trailing::audit::report),
        )
        .route(
            "/spot/conditions/pegs/audit",
            get(crate::spot_conditions::pegs::audit::audit),
        )
        .route("/orders/spot-peg/audit", get(crate::trade::spot_peg::audit))
        .route("/funding/reconciliation", get(crate::funding_audit::report))
        .route(
            "/positions/close-all/{id}/audit",
            get(crate::position_close_all::audit),
        )
        .route(
            "/orders/quote-market/audit",
            get(crate::trade::quote_market::audit),
        )
        .route(
            "/spot/settlements/audit",
            get(crate::spot_deliveries::audit),
        )
        .route(
            "/positions/settlements/audit",
            get(crate::perp_close::audit),
        )
        .route("/margin/reconciliation", get(crate::margin::audit::report))
        .route(
            "/margin/calls/audit",
            get(crate::margin::calls::audit::report),
        )
        .route(
            "/margin/topups/audit",
            get(crate::margin::topup::audit::report),
        )
        .route(
            "/margin/conditions/audit",
            get(crate::spot_conditions::credit::audit::report),
        )
        .route(
            "/spot/reductions/audit",
            get(crate::spot_conditions::reductions::audit),
        )
        .route(
            "/orders/prevented-matches/{id}/audit",
            get(crate::trade::prevention::audit),
        )
        .route(
            "/orders/cancel-all/{id}/audit",
            get(crate::order_cancellations::audit),
        )
        .route(
            "/positions/entry-exits/audit",
            get(crate::position_exits::entry::reports::audit),
        )
        .route(
            "/perp/conditions/audit",
            get(crate::perp_conditions::reports::audit),
        )
        .route(
            "/staff/positions/exit-coverage/audit",
            get(crate::position_exits::coverage::audit::report),
        )
        .route("/c2c/reconciliation", get(crate::c2c_reconcile::report))
        .route(
            "/withdrawals/reconciliation",
            get(crate::payout_audit::report),
        )
        .route("/fees/audit", get(crate::trade::commissions::audit::report))
        .route(
            "/insurance/audit",
            get(crate::perp_insurance::audit::report),
        )
        .route("/staff/convert/audit", get(crate::convert::audit::report))
        .route("/staff/ledger/audit", get(crate::ledger::report))
        .route_layer(middleware::from_fn_with_state(admission, admit))
        .with_state(read_only)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;
    use std::time::Duration;
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn active_reports_use_read_only_slots_and_revalidate_the_session_before_delivery() {
        let directory = tempfile::tempdir().unwrap();
        let options = SqliteConnectOptions::new()
            .filename(directory.path().join("test.sqlite3"))
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal);
        let db = ledger_pool(4).connect_with(options).await.unwrap();
        sqlx::raw_sql("CREATE TABLE users(id TEXT PRIMARY KEY, role TEXT, frozen INTEGER, banned INTEGER, merchant TEXT);
            CREATE TABLE account_devices(uid TEXT PRIMARY KEY, session_hash TEXT, device_hash TEXT);
            CREATE TABLE sessions(token TEXT PRIMARY KEY, uid TEXT, expires INTEGER);").execute(&db).await.unwrap();
        let device = "a".repeat(64);
        let mut creds = Vec::new();
        for (uid, role, ch) in [
            ("staff-a", "admin", "b"),
            ("staff-b", "admin", "c"),
            ("customer", "customer", "d"),
        ] {
            let token = ch.repeat(72);
            let mut headers = HeaderMap::new();
            headers.insert(
                "authorization",
                HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
            );
            headers.insert("x-device-key", HeaderValue::from_str(&device).unwrap());
            let key = auth::secret(&headers).unwrap();
            sqlx::query("INSERT INTO users VALUES(?,?,0,0,'none')")
                .bind(uid)
                .bind(role)
                .execute(&db)
                .await
                .unwrap();
            sqlx::query("INSERT INTO sessions VALUES(?,?,?)")
                .bind(&key)
                .bind(uid)
                .bind(now() + 3600)
                .execute(&db)
                .await
                .unwrap();
            sqlx::query("INSERT INTO account_devices VALUES(?,?,?)")
                .bind(uid)
                .bind(key)
                .bind(auth::device(&headers).unwrap())
                .execute(&db)
                .await
                .unwrap();
            creds.push(headers);
        }
        let reports = Reports::with_capacity(&db, 2).await.unwrap();
        let read = &reports.0.readers;
        assert_eq!(
            sqlx::query_scalar::<_, i64>("PRAGMA query_only")
                .fetch_one(read)
                .await
                .unwrap(),
            1
        );
        assert!(
            sqlx::query("UPDATE users SET frozen=0")
                .execute(read)
                .await
                .is_err()
        );
        let release = Arc::new(Semaphore::new(0));
        let (send, mut entered) = mpsc::unbounded_channel();
        let probe = {
            let release = release.clone();
            move |lease: Lease| {
                let (release, send) = (release.clone(), send.clone());
                async move {
                    send.send(lease.0).unwrap();
                    release.acquire().await.unwrap().forget();
                    "report"
                }
            }
        };
        let guard = Admission {
            db: db.clone(),
            reports: reports.clone(),
            wal: crate::ledger_wal::Wal::start(&db),
        };
        let router = Router::new()
            .route("/report", get(probe))
            .route_layer(middleware::from_fn_with_state(guard, admit));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/report", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let get = |i: usize| client.get(&url).headers(creds[i].clone()).send();
        let a = tokio::spawn(get(0));
        let b = tokio::spawn(get(1));
        let mut work = Vec::new();
        for _ in 0..2 {
            work.push(
                tokio::time::timeout(Duration::from_secs(3), entered.recv())
                    .await
                    .unwrap()
                    .unwrap(),
            );
        }
        assert_eq!(get(2).await.unwrap().status(), StatusCode::FORBIDDEN);
        let busy = get(1).await.unwrap();
        assert_eq!(busy.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(busy.headers()[RETRY_AFTER], "1");
        assert_eq!(busy.json::<Value>().await.unwrap()["code"], "AUDIT_BUSY");
        sqlx::query("DELETE FROM sessions WHERE uid='staff-a'")
            .execute(&db)
            .await
            .unwrap();
        release.add_permits(2);
        assert_eq!(a.await.unwrap().unwrap().status(), StatusCode::UNAUTHORIZED);
        assert_eq!(b.await.unwrap().unwrap().text().await.unwrap(), "report");
        // A scan dispatched to another worker still owns its slot after the HTTP future ends.
        assert_eq!(reports.stats()["inFlight"], 2);
        drop(work);
        assert_eq!(
            reports.stats(),
            json!({"capacity":2,"inFlight":0,"peak":2,"admitted":2,"busy":1})
        );
        server.abort();
    }
}
