use super::*;
use axum::{
    http::header::{CACHE_CONTROL, RETRY_AFTER},
    response::{IntoResponse, Response},
};

const WINDOW: i64 = 300;
const OBJECTS: &str = "SELECT count(*) FROM sqlite_schema WHERE name IN (
    'auth_request_policy','auth_request_windows','auth_request_expiry','auth_request_first',
    'auth_request_next','auth_request_keep_active')";
const BLOCKED: &str = "SELECT w.period FROM auth_request_windows w
    JOIN auth_request_policy p ON p.scope=w.scope
    WHERE w.scope=? AND w.subject=? AND w.period>=? AND w.used>=p.maximum";
const TAKE: &str = "INSERT INTO auth_request_windows(scope,subject,period,used) VALUES(?,?,?,1)
    ON CONFLICT(scope,subject) DO UPDATE SET period=max(period,excluded.period),
    used=CASE WHEN period<excluded.period THEN 1 ELSE used+1 END
    WHERE period<excluded.period OR used<(SELECT maximum FROM auth_request_policy WHERE scope=excluded.scope)";

pub(crate) async fn install(c: &mut SqliteConnection) -> Result<()> {
    let objects: i64 = sqlx::query_scalar(OBJECTS).fetch_one(&mut *c).await?;
    if objects == 0 {
        sqlx::raw_sql(include_str!("../../auth_request_limits.sql"))
            .execute(&mut *c)
            .await?;
    } else {
        ensure(objects == 6, "登录限额数据或约束缺失，请核对账本备份")?;
    }
    Ok(())
}

pub type AuthResult<T> = std::result::Result<T, Failure>;
pub enum Failure {
    Other(Error),
    Wait { until: i64, message: &'static str },
}
impl From<Error> for Failure {
    fn from(e: Error) -> Self {
        Self::Other(e)
    }
}
impl From<sqlx::Error> for Failure {
    fn from(e: sqlx::Error) -> Self {
        Self::Other(e.into())
    }
}
impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        match self {
            Self::Other(e) => e.into_response(),
            Self::Wait { until, message } => {
                let retry_at = until.saturating_mul(1000);
                let delay = (retry_at - now_ms()).max(1);
                (
                    StatusCode::TOO_MANY_REQUESTS,
                    [(RETRY_AFTER, ((delay+999)/1000).to_string()), (CACHE_CONTROL, "no-store".into())],
                    Json(json!({"error":message,"code":"AUTH_RETRY_LATER","retryAfterMs":delay,"retryAtMs":retry_at})),
                ).into_response()
            }
        }
    }
}
fn wait_for_window(period: i64) -> Failure {
    Failure::Wait {
        until: (period + 1) * WINDOW,
        message: "验证请求已达本时段限额，请稍后重试",
    }
}

struct Bucket {
    scope: &'static str,
    subject: hmac::Tag,
}
impl Bucket {
    fn new(app: &App, scope: &'static str, name: &str) -> Self {
        let mut mac = hmac::Context::with_key(&app.market_cursor_key);
        mac.update(b"auth-request-window-v1\0");
        mac.update(scope.as_bytes());
        mac.update(b"\0");
        mac.update(name.as_bytes());
        Self {
            scope,
            subject: mac.sign(),
        }
    }
}

pub(super) async fn source(app: &App, ip: SocketAddr, scope: &'static str) -> AuthResult<()> {
    admit(
        app,
        Bucket::new(app, scope, &ip.ip().to_canonical().to_string()),
        None,
    )
    .await
}
pub(super) async fn password(app: &App, ip: SocketAddr, name: &str) -> AuthResult<()> {
    let source = Bucket::new(app, "password_source", &ip.ip().to_canonical().to_string());
    admit(
        app,
        source,
        Some(Bucket::new(app, "password_account", name)),
    )
    .await
}
pub(super) async fn protection_proof(app: &App, ip: SocketAddr, challenge: &str) -> AuthResult<()> {
    if challenge.len() != 36 {
        return Err(code_error().into());
    }
    let source = Bucket::new(
        app,
        "protection_source",
        &ip.ip().to_canonical().to_string(),
    );
    admit(
        app,
        source,
        Some(Bucket::new(app, "protection_challenge", challenge)),
    )
    .await
}
async fn admit(app: &App, source: Bucket, account: Option<Bucket>) -> AuthResult<()> {
    // Once a network has spent its allowance its requests need only a WAL reader.
    let full: Option<i64> = sqlx::query_scalar(BLOCKED)
        .bind(source.scope)
        .bind(source.subject.as_ref())
        .bind(now() / WINDOW)
        .fetch_optional(&app.db)
        .await?;
    if let Some(period) = full {
        return Err(wait_for_window(period));
    }

    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let period = now() / WINDOW;
    for bucket in std::iter::once(source).chain(account) {
        let taken = sqlx::query(TAKE)
            .bind(bucket.scope)
            .bind(bucket.subject.as_ref())
            .bind(period)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if taken == 0 {
            let full: i64 = sqlx::query_scalar(BLOCKED)
                .bind(bucket.scope)
                .bind(bucket.subject.as_ref())
                .bind(period)
                .fetch_one(&mut *tx)
                .await?;
            // An exhausted account still consumes one allowance from its submitting network.
            tx.commit().await?;
            return Err(wait_for_window(full));
        }
    }
    sqlx::query(
        "DELETE FROM auth_request_windows WHERE (scope,subject) IN
        (SELECT scope,subject FROM auth_request_windows WHERE period<? ORDER BY period LIMIT 32)",
    )
    .bind(period)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn desk(State(app): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    user(&mut tx, &h).await?.admin()?;
    let period = now() / WINDOW;
    let rows = sqlx::query("SELECT p.scope,p.maximum,count(w.subject) subjects,coalesce(sum(w.used),0) admitted,
        count(CASE WHEN w.used>=p.maximum THEN 1 END) exhausted
        FROM auth_request_policy p LEFT JOIN auth_request_windows w ON w.scope=p.scope AND w.period=?
        GROUP BY p.scope,p.maximum ORDER BY p.scope")
        .bind(period).fetch_all(&mut *tx).await?;
    let items: Vec<_> = rows
        .iter()
        .map(|r| {
            json!({"scope":r.get::<&str,_>("scope"),
        "limit":r.get::<i64,_>("maximum"),"subjects":r.get::<i64,_>("subjects"),
        "admitted":r.get::<i64,_>("admitted"),"exhausted":r.get::<i64,_>("exhausted")})
        })
        .collect();
    tx.commit().await?;
    Ok(Json(
        json!({"windowSeconds":WINDOW,"startMs":period*WINDOW*1000,"endMs":(period+1)*WINDOW*1000,"items":items}),
    ))
}
