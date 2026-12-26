//! Single-cutoff authorization. Sweep at most the customer's actual gross
//! funding shortfall, without borrowing, converting, or spending incoming fees.
use crate::{auth, core::*, perp_funding, trade};
use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use ring::hmac;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
mod evidence;
mod pages;
pub use evidence::{install, ledger};
pub use pages::{history, status, support_card};

type Reply = Result<Json<Value>>;
const ARM: &str = "funding_cover";
const STOP: &str = "stop_funding_cover";
const OUT: &str = "资金费补足划出";
const IN: &str = "资金费补足划入";
const TTL: i64 = 60_000;

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Spec {
    symbol: String,
    ends_ms: i64,
    source: String,
    cap: String,
    keep: String,
    previous: String,
}
// The live sampler can still use the current slot only if it has not run yet.
// Once the remaining slots cannot reach 90%, a new grant has no use.
fn reachable(end: i64, last_slot: i64, samples: i64, at: i64) -> bool {
    let step = perp_funding::STEP;
    let next = (last_slot + step).max(at - at % step);
    samples + (end - next).max(0) / step >= perp_funding::REQUIRED
}
impl Spec {
    fn check(&self) -> Result<(i64, i64)> {
        ensure(
            BASES.contains(&self.symbol.as_str())
                && matches!(self.source.as_str(), "funding" | "spot"),
            "请选择资金或现货账户及合约",
        )?;
        ensure(
            self.cap.len() <= 20 && self.keep.len() <= 20 && self.previous.len() <= 36,
            "请核对授权参数",
        )?;
        let cap = fixed(&self.cap)?;
        let keep = nonnegative_fixed(&self.keep)?;
        ensure(
            fmt(cap) == self.cap && fmt(keep) == self.keep,
            "请使用标准十进制金额",
        )?;
        Ok((cap, keep))
    }
    async fn current(&self, c: &mut SqliteConnection, owner: &str) -> Result<i64> {
        self.check()?;
        let (end, slot, samples): (i64, i64, i64) = sqlx::query_as(
            "SELECT ends_ms,last_slot,samples FROM perp_funding_windows WHERE symbol=?",
        )
        .bind(&self.symbol)
        .fetch_one(&mut *c)
        .await?;
        let (key, active) = head(c, owner, &self.symbol).await?;
        let at = now_ms();
        ensure(
            end == self.ends_ms && (end - perp_funding::INTERVAL..end).contains(&at),
            "结算周期已变化，请刷新",
        )?;
        ensure(
            reachable(end, slot, samples, at),
            "本期有效采样不足，将免收资金费，无需授权",
        )?;
        ensure(
            key == self.previous && !active,
            "该合约的补足授权已变化，请刷新",
        )?;
        generation(c, owner).await
    }
}

async fn head(c: &mut SqliteConnection, owner: &str, symbol: &str) -> Result<(String, bool)> {
    Ok(sqlx::query_as("SELECT g.id,r.cover IS NULL FROM funding_covers g LEFT JOIN funding_cover_results r ON r.cover=g.id
    WHERE g.uid=? AND g.symbol=? ORDER BY g.seq DESC LIMIT 1").bind(owner).bind(symbol).fetch_optional(c).await?.unwrap_or_default())
}
async fn generation(c: &mut SqliteConnection, uid: &str) -> Result<i64> {
    sqlx::query_scalar("SELECT generation FROM account_devices WHERE uid=? AND device_hash<>''")
        .bind(uid)
        .fetch_optional(c)
        .await?
        .ok_or_else(|| bad("请先完成设备绑定"))
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Terms {
    id: String,
    owner: String,
    generation: i64,
    issued_ms: i64,
    expires_ms: i64,
    spec: Spec,
}
impl Terms {
    fn seal(&self, a: &App, h: &HeaderMap) -> Result<Vec<u8>> {
        serde_json::to_vec(&("funding-cover/1", a.environment(), auth::secret(h)?, self))
            .map_err(|_| bad("授权试算参数错误"))
    }
    fn valid_at(&self, at: i64) -> bool {
        self.issued_ms > 0
            && self.expires_ms == self.issued_ms.saturating_add(TTL).min(self.spec.ends_ms)
            && (self.issued_ms..self.expires_ms).contains(&at)
    }
}
pub async fn preview(State(a): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let mut tx = a.trade_reads.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    u.active()?;
    ensure(u.role == "customer", "仅顾客本人可授权")?;
    auth::rate(&a, format!("funding-cover-preview:{}", u.id), 40)?;
    let spec: Spec = serde_json::from_value(v).map_err(|_| bad("请核对资金费补足设置"))?;
    let generation = spec.current(&mut tx, &u.id).await?;
    let free = balance(&mut tx, &u.id, &spec.source, "USDT").await?.0;
    let at = now_ms();
    let terms = Terms {
        id: id(),
        owner: u.id,
        generation,
        issued_ms: at,
        expires_ms: spec.ends_ms.min(at + TTL),
        spec,
    };
    ensure(terms.valid_at(at), "请等待结束当前结算")?;
    let stamp = hex::encode(hmac::sign(&a.market_cursor_key, &terms.seal(&a, &h)?).as_ref());
    let (cap, keep) = terms.spec.check()?;
    Ok(Json(
        json!({"terms":terms,"stamp":stamp,"serverMs":at,"free":fmt(free),"usable":fmt(cap.min((free-keep).max(0)))}),
    ))
}

fn acknowledgement(uid: &str, id: &str, symbol: &str, end: i64, kind: &str, at: i64) -> Value {
    json!({"cover":id,"owner":uid,"symbol":symbol,"endsMs":end,"operation":kind,"atMs":at})
}
pub async fn command(
    a: &App,
    c: &mut SqliteConnection,
    u: &User,
    h: &HeaderMap,
    v: &Value,
    nonce: &str,
) -> Result<Value> {
    ensure(u.role == "customer", "仅顾客本人可操作")?;
    if v["kind"] == STOP {
        let key = text(v, "cover", 36)?;
        ensure(
            v == &json!({"kind":STOP,"owner":u.id,"cover":key}),
            "撤销账户不一致",
        )?;
        let (symbol, end): (String, i64) = sqlx::query_as(
            "SELECT symbol,ends_ms FROM funding_covers g WHERE g.id=? AND uid=?
            AND NOT EXISTS(SELECT 1 FROM funding_cover_results WHERE cover=g.id)",
        )
        .bind(key)
        .bind(&u.id)
        .fetch_optional(&mut *c)
        .await?
        .ok_or_else(|| bad("该授权已结束或不存在"))?;
        let at = now_ms();
        ensure(at < end, "已到结算时间，无法撤销")?;
        sqlx::query("INSERT INTO funding_cover_results(cover,closed_ms,state,stop_nonce,amount) VALUES(?,?,'stopped',?,0)")
            .bind(key).bind(at).bind(nonce).execute(&mut *c).await?;
        audit(c, &u.id, STOP, key, &symbol).await?;
        return Ok(acknowledgement(&u.id, key, &symbol, end, STOP, at));
    }
    u.active()?;
    let terms: Terms =
        serde_json::from_value(v["terms"].clone()).map_err(|_| bad("请重新试算补足设置"))?;
    let stamp = text(v, "stamp", 64)?;
    ensure(
        terms.owner == u.id
            && v == &json!({"kind":ARM,"terms":terms,"stamp":stamp})
            && hmac::verify(
                &a.market_cursor_key,
                &terms.seal(a, h)?,
                &hex::decode(stamp).unwrap_or_default(),
            )
            .is_ok(),
        "授权与账户、设备会话或内容不一致",
    )?;
    let spec = &terms.spec;
    ensure(
        spec.current(c, &u.id).await? == terms.generation,
        "设备授权已变化",
    )?;
    let (cap, keep) = spec.check()?;
    let at = now_ms();
    ensure(terms.valid_at(at), "补足确认已到期，请重新核对")?;
    sqlx::query("INSERT INTO funding_covers(id,uid,symbol,ends_ms,source,cap,keep_free,generation,armed_ms,nonce,intent)
      VALUES(?,?,?,?,?,?,?,?,?,?,?)")
       .bind(&terms.id).bind(&u.id).bind(&spec.symbol).bind(spec.ends_ms).bind(&spec.source)
       .bind(cap).bind(keep).bind(terms.generation).bind(at).bind(nonce).bind(v.to_string()).execute(&mut *c).await?;
    audit(c, &u.id, ARM, &terms.id, &spec.symbol).await?;
    Ok(acknowledgement(
        &u.id,
        &terms.id,
        &spec.symbol,
        spec.ends_ms,
        ARM,
        at,
    ))
}

pub async fn resolve(State(app): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let nonce = crate::api::command_nonce(&h)?;
    let hash = digest(v.to_string().as_bytes());
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let session = auth::command_session(&mut *tx, &h, nonce).await?;
    let u = session.user;
    ensure(
        u.role == "customer"
            && ((v["kind"] == ARM && v["terms"]["owner"] == u.id)
                || (v["kind"] == STOP && v["owner"] == u.id)),
        "仅能核对本人的补足授权或撤销",
    )?;
    let dead = format!("funding-cover-abandoned/{hash}");
    let item = match session.record {
        Some((k, _)) if k == dead => None,
        Some((k, b)) => Some(crate::api::stored_result(&k, &b, &hash)?),
        None => {
            auth::rate(&app, format!("funding-cover-resolve:{}", u.id), 60)?;
            sqlx::query("INSERT INTO commands(uid,nonce,fingerprint,result) VALUES(?,?,?,'null')")
                .bind(&u.id)
                .bind(nonce)
                .bind(dead)
                .execute(&mut *tx)
                .await?;
            None
        }
    };
    tx.commit().await?;
    Ok(Json(
        json!({"owner":u.id,"operation":nonce,"status":if item.is_some(){"posted"}else{"abandoned"},"item":item}),
    ))
}
#[derive(Clone, Copy)]
struct Basis {
    waived: bool,
    restricted: bool,
    changed: bool,
    expected: i128,
    source: i64,
    futures: i64,
    keep: i64,
    cap: i64,
}
impl Basis {
    fn draw(self) -> (&'static str, i64) {
        if self.waived {
            return ("waived", 0);
        }
        if self.restricted {
            return ("blocked", 0);
        }
        if self.changed {
            return ("device", 0);
        }
        if self.expected == 0 {
            return ("no_charge", 0);
        }
        let gap = self.expected - i128::from(self.futures);
        if gap <= 0 {
            return ("sufficient", 0);
        }
        let limit = (self.source - self.keep)
            .max(0)
            .min(self.cap)
            .min(i64::MAX - self.futures);
        let amount = gap.min(i128::from(limit)) as i64;
        if amount == 0 {
            ("empty", 0)
        } else if i128::from(amount) < gap {
            ("partial", amount)
        } else {
            ("covered", amount)
        }
    }
}
// The exact same per-lot truncation and eligibility cutoff as funding_settlement.
// Compute and transfer before post() takes its snapshot of opening free balances.
pub async fn settle(
    c: &mut SqliteConnection,
    period: i64,
    symbol: &str,
    end: i64,
    at: i64,
    inputs: Option<(i64, i64)>,
) -> Result<()> {
    let mut after = 0i64;
    loop {
        let rows=sqlx::query("SELECT g.*,u.banned OR u.frozen OR u.role<>'customer' restricted,
            COALESCE(d.generation,-1) current_generation
            FROM funding_covers g LEFT JOIN funding_cover_results r ON r.cover=g.id
            JOIN users u ON u.id=g.uid LEFT JOIN account_devices d ON d.uid=g.uid AND d.device_hash<>''
            WHERE g.symbol=? AND g.ends_ms=? AND g.seq>? AND r.cover IS NULL ORDER BY g.seq LIMIT 100")
        .bind(symbol).bind(end).bind(after).fetch_all(&mut *c).await?;
        if rows.is_empty() {
            break;
        }
        for g in rows {
            after = g.get("seq");
            let key = g.get::<&str, _>("id");
            let owner = g.get::<&str, _>("uid");
            let wallet = g.get::<&str, _>("source");
            let (expected, current) = if let Some((rate, mark)) = inputs {
                let who = if rate >= 0 { "buyer" } else { "seller" };
                let sql = format!(
                    "SELECT quantity FROM contracts WHERE state='open' AND {who}=? AND symbol=? AND created<?"
                );
                use futures_util::TryStreamExt;
                let mut lots = sqlx::query_scalar::<_, i64>(&sql)
                    .bind(owner)
                    .bind(symbol)
                    .bind(end / 1000)
                    .fetch(&mut *c);
                let mut sum = 0i128;
                while let Some(q) = lots.try_next().await? {
                    sum += i128::from(perp_funding::fee(q, mark, rate)?)
                }
                (sum, g.get::<i64, _>("current_generation"))
            } else {
                (0, g.get("current_generation"))
            };
            let b = Basis {
                waived: inputs.is_none(),
                expected,
                restricted: g.get("restricted"),
                changed: g.get::<i64, _>("generation") != current,
                source: balance(c, owner, wallet, "USDT").await?.0,
                futures: balance(c, owner, "futures", "USDT").await?.0,
                keep: g.get("keep_free"),
                cap: g.get("cap"),
            };
            let (state, n) = b.draw();
            let through: i64 = sqlx::query_scalar("SELECT coalesce(max(seq),0) FROM movements")
                .fetch_one(&mut *c)
                .await?;
            let debit = change_recorded(c, owner, wallet, "USDT", (-n, 0), key, OUT).await?;
            let credit = change_recorded(c, owner, "futures", "USDT", (n, 0), key, IN).await?;
            sqlx::query("INSERT INTO funding_cover_results(cover,closed_ms,state,period,through_seq,source_before,futures_before,expected,restricted,generation,amount,debit,credit)
                VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)")
                .bind(key).bind(at).bind(state).bind(period).bind(through).bind(b.source).bind(b.futures)
                .bind(expected.to_string()).bind(b.restricted).bind(current).bind(n).bind(debit).bind(credit).execute(&mut *c).await?;
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn admission_stops_when_even_the_last_sample_cannot_reach_coverage() {
        let end = 8 * perp_funding::INTERVAL;
        let slot = end - perp_funding::STEP;
        let min = perp_funding::REQUIRED;
        assert!(reachable(end, slot - perp_funding::STEP, min - 1, slot + 1));
        assert!(!reachable(end, slot, min - 1, slot + 1));
        assert!(!reachable(end, 0, min - 2, slot + 1));
        assert!(reachable(end, slot, min, end - 1));
        assert!(reachable(end, 0, 0, end - perp_funding::INTERVAL));
    }

    #[test]
    fn no_unrequested_sweep_or_use_of_reserved_cash() {
        let b = Basis {
            waived: false,
            restricted: false,
            changed: false,
            expected: 15,
            source: 14,
            futures: 3,
            cap: 12,
            keep: 2,
        };
        assert_eq!(b.draw(), ("covered", 12));
        assert_eq!(Basis { cap: 8, ..b }.draw(), ("partial", 8));
        assert_eq!(Basis { keep: 24, ..b }.draw(), ("empty", 0));
        assert_eq!(Basis { futures: 15, ..b }.draw(), ("sufficient", 0));
        assert_eq!(
            Basis {
                restricted: true,
                ..b
            }
            .draw(),
            ("blocked", 0)
        );
        assert_eq!(Basis { changed: true, ..b }.draw(), ("device", 0));
        assert_eq!(Basis { waived: true, ..b }.draw(), ("waived", 0));
        assert_eq!(
            Basis {
                futures: i64::MAX - 2,
                expected: i128::from(i64::MAX) + 32,
                ..b
            }
            .draw(),
            ("partial", 2)
        );
    }
    // Test-only clock driver for tests/test_funding_cover.py. Run inside a
    // disposable fixture created by fixture.Instance, never in a live service.
    #[tokio::test]
    #[ignore = "requires a private signed HTTP ledger fixture"]
    async fn cross_fixture_cutoff() {
        use sqlx::Connection;
        let dir = std::env::current_dir().unwrap().canonicalize().unwrap();
        assert!(
            dir.file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("exchange-qa-")
        );
        assert_eq!(
            dir.parent().unwrap(),
            std::env::temp_dir().canonicalize().unwrap()
        );
        let path = dir.join("exchange.sqlite3");
        assert!(path.is_file() && !path.is_symlink());
        let end = std::fs::read_to_string(dir.join("funding-cover.test"))
            .unwrap()
            .parse::<i64>()
            .unwrap();
        assert_eq!(end % perp_funding::INTERVAL, 0);
        let mut db = SqliteConnection::connect(path.to_str().unwrap())
            .await
            .unwrap();
        let mut tx = db.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let present: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM funding_covers WHERE ends_ms=?)")
                .bind(end)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        assert!(present);
        perp_funding::advance(&mut tx, end + 25).await.unwrap();
        assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM funding_covers g LEFT JOIN funding_cover_results r ON r.cover=g.id WHERE g.ends_ms=? AND r.cover IS NULL").bind(end).fetch_one(&mut *tx).await.unwrap(),0);
        tx.commit().await.unwrap();
    }
}
