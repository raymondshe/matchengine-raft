use super::*;
use data_encoding::BASE32_NOPAD;
use sqlx::Connection;
use subtle::ConstantTimeEq;

mod keys;
mod manage;
pub use keys::Keys;
pub use manage::{enable, receipt, remove, reset, setup};

const WINDOW: i64 = 300;
const ATTEMPTS: i64 = 5;
const ISSUER: &str = "Exchange Pro";

pub async fn status(c: &mut SqliteConnection, owner: &str) -> Result<Value> {
    let enabled: Option<i64> =
        sqlx::query_scalar("SELECT enabled_ms FROM account_authenticators WHERE uid=?")
            .bind(owner)
            .fetch_optional(c)
            .await?;
    Ok(json!({"enabled":enabled.is_some(),"enabledMs":enabled}))
}

pub async fn enabled(c: &mut SqliteConnection, owner: &str) -> Result<bool> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM account_authenticators WHERE uid=?)")
            .bind(owner)
            .fetch_one(c)
            .await?,
    )
}

fn locked(since: i64, failures: i64) -> Option<Error> {
    let left = since + WINDOW - now();
    (failures >= ATTEMPTS && left > 0).then(|| {
        Error(
            StatusCode::TOO_MANY_REQUESTS,
            format!("验证次数已达上限，请在 {left} 秒后重试"),
        )
    })
}
async fn failure(c: &mut SqliteConnection, owner: &str) -> Result<Error> {
    let (start,count):(i64,i64)=sqlx::query_as("UPDATE account_authenticators SET
        failed_since=CASE WHEN failed_since<=?2-?3 THEN ?2 ELSE failed_since END,
        failures=CASE WHEN failed_since<=?2-?3 THEN 1 ELSE failures+1 END WHERE uid=?1 RETURNING failed_since,failures")
        .bind(owner).bind(now()).bind(WINDOW).fetch_one(c).await?;
    Ok(locked(start, count)
        .unwrap_or_else(|| bad("验证凭据无效或已使用，请核对验证器时间或恢复凭据")))
}

/// Called in the same writer transaction as the protected action. A rejected
/// proof commits only the failed-attempt counter. A business rollback also
/// rolls back a successfully reserved time step.
pub async fn check(
    c: &mut SqliteConnection,
    app: &App,
    owner: &str,
    code: &str,
) -> Result<Option<Error>> {
    let row: Option<(String, i64, i64, i64)> = sqlx::query_as(
        "SELECT enrollment,last_step,failed_since,failures FROM account_authenticators WHERE uid=?",
    )
    .bind(owner)
    .fetch_optional(&mut *c)
    .await?;
    let Some((enrollment, after, since, failures)) = row else {
        return Ok(None);
    };
    if let Some(e) = locked(since, failures) {
        return Ok(Some(e));
    }
    if code.is_empty() {
        return Ok(Some(Error(
            StatusCode::PRECONDITION_REQUIRED,
            "此账户已绑定验证器，请输入六位动态码".into(),
        )));
    }
    let master = app.authenticator_keys.get(c, false).await?;
    let key = keys::derive(master, "totp", owner, &enrollment);
    let Some(step) = keys::valid_step(key.as_ref(), code, now(), after) else {
        return Ok(Some(failure(c, owner).await?));
    };
    let n=sqlx::query("UPDATE account_authenticators SET last_step=?,failed_since=0,failures=0 WHERE uid=? AND last_step<?")
        .bind(step).bind(owner).bind(step).execute(c).await?.rows_affected();
    ensure(n == 1, "动态码已使用，请等待下一组")?;
    Ok(None)
}

// A correct email proof can be retried with the next TOTP without requesting
// a second email. Invalid email attempts still count, even before a factor is shown.
pub(super) async fn mail_first(
    c: &mut SqliteConnection,
    a: &App,
    q: &Login,
    purpose: &str,
    email: &str,
    device: &str,
    who: Option<(&str, i64)>,
) -> Result<bool> {
    let mut proof = c.begin().await?;
    let ok = super::verify(&mut proof, a, q, purpose, email, device, who).await?;
    if ok {
        proof.rollback().await?
    } else {
        proof.commit().await?
    }
    Ok(ok)
}

fn recovery_hash(owner: &str, key: &str) -> String {
    let normalized = key.replace(['-', ' '], "").to_ascii_uppercase();
    digest(format!("exchange-authenticator-recovery-v1/{owner}/{normalized}").as_bytes())
}
