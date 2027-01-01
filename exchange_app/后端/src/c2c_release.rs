use crate::{api, auth, core::*};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use rand::{Rng, rngs::OsRng};
use ring::hmac;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

const VALID_FOR: i64 = 600;
const RESEND_AFTER: i64 = 45;
const MAX_ATTEMPTS: i64 = 5;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Challenge {
    order: String,
}

async fn terms(c: &mut SqliteConnection, seller: &User, order: &str) -> Result<SqliteRow> {
    seller.active()?;
    crate::auth::protection::allow_outbound(c, &seller.id).await?;
    ensure(order.len() == 36, "订单编号无效")?;
    let r = sqlx::query(
        "SELECT o.id,o.buyer,o.seller,o.quantity,o.fiat,o.method,o.state,
         CASE WHEN i.voided_ms IS NULL THEN i.revision END incoming_revision,i.voided_ms incoming_void,CASE WHEN i.voided_ms IS NULL THEN i.reference END incoming_ref, t.review short_review,t.revision short_revision,t.original_amount short_original,t.supplement short_received,
         x.excess,b.banned OR b.frozen AS restricted,EXISTS(SELECT 1 FROM account_authenticators f WHERE f.uid=o.seller) authenticator_required,d.email,d.generation,d.device_hash,d.session_hash
         FROM p2p_orders o JOIN users b ON b.id=o.buyer JOIN account_devices d ON d.uid=o.seller
         LEFT JOIN c2c_incoming i ON i.order_id=o.id AND i.revision=(SELECT revision FROM c2c_incoming WHERE order_id=o.id ORDER BY revision DESC LIMIT 1)
         LEFT JOIN c2c_overpayments x ON x.order_id=i.order_id AND x.revision=i.revision AND i.voided_ms IS NULL
         LEFT JOIN c2c_shortfall_release_terms t ON t.order_id=o.id WHERE o.id=? AND o.seller=?",
    )
    .bind(order)
    .bind(&seller.id)
    .fetch_optional(c)
    .await?
    .ok_or_else(|| bad("请选择本人待放币卖单"))?;
    ensure(
        r.get::<&str, _>("state") == "paid" && !r.get::<bool, _>("restricted"),
        "订单当前不可放币，请查看托管进度",
    )?;
    ensure(
        r.get::<Option<i64>, _>("incoming_void").is_none()
            || r.get::<Option<i64>, _>("short_review").is_some(),
        "原到账记录已撤回，请先核对并登记正确入账，或从本单发起申诉",
    )?;
    Ok(r)
}

fn binding(app: &App, r: &SqliteRow, nonce: &str) -> Vec<u8> {
    let mut terms = json!([
        "c2c-release-terms-v1",
        r.get::<&str, _>("id"),
        nonce,
        r.get::<&str, _>("seller"),
        r.get::<&str, _>("buyer"),
        r.get::<i64, _>("quantity"),
        r.get::<i64, _>("fiat"),
        r.get::<&str, _>("method"),
        r.get::<&str, _>("email"),
        r.get::<i64, _>("generation"),
        r.get::<&str, _>("device_hash"),
        r.get::<&str, _>("session_hash")
    ]);
    if let Some(revision) = r.get::<Option<i64>, _>("incoming_revision") {
        // Unlinked and legacy orders keep their original authorization terms.
        terms.as_array_mut().expect("terms array").push(json!([
            "seller-incoming-v1",
            revision,
            r.get::<&str, _>("incoming_ref")
        ]));
    }
    if let Some(x) = short_terms(r) {
        terms
            .as_array_mut()
            .unwrap()
            .push(json!(["shortfall-v1", x]));
    }
    if let Some(excess) = r.get::<Option<i64>, _>("excess") {
        terms
            .as_array_mut()
            .unwrap()
            .push(json!(["overpayment-v1", excess]));
    }
    hmac::sign(&app.market_cursor_key, terms.to_string().as_bytes())
        .as_ref()
        .to_vec()
}
fn payload(binding: &[u8], id: &str, code: &str) -> Vec<u8> {
    [
        b"c2c-release-code-v1\0".as_slice(),
        binding,
        id.as_bytes(),
        code.as_bytes(),
    ]
    .concat()
}
fn tail(reference: &str) -> &str {
    // Incoming references are canonical ASCII.
    reference
        .get(reference.len().saturating_sub(4)..)
        .unwrap_or("")
}
fn short_terms(r: &SqliteRow) -> Option<Value> {
    r.get::<Option<i64>,_>("short_review").map(|review|json!({"review":review.to_string(),"revision":r.get::<i64,_>("short_revision"),"original":fmt(r.get("short_original")),"supplement":fmt(r.get("short_received"))}))
}
fn response(r: &SqliteRow, id: &str, expiry: i64, resend: i64) -> Json<Value> {
    let email = r.get::<&str, _>("email");
    let (local, domain) = email.split_once('@').unwrap_or(("", email));
    let mail = format!("{}***@{}", local.chars().next().unwrap_or('*'), domain);
    Json(
        json!({"authenticatorRequired":r.get::<bool,_>("authenticator_required"),"shortfall":short_terms(r),"overpayment":r.get::<Option<i64>,_>("excess").map(|e|crate::c2c_incoming::excess_terms(r.get("fiat"),e)),"order":r.get::<&str,_>("id"),"challenge":id,"expires":expiry,"resendAt":resend,"serverNow":now(),"email":mail,
        "incomingRevision":r.get::<Option<i64>,_>("incoming_revision"),"incomingTail":r.get::<Option<&str>,_>("incoming_ref").map(tail),"quantity":fmt(r.get("quantity")),"fiat":fmt(r.get("fiat")),"method":r.get::<&str,_>("method")}),
    )
}
pub async fn challenge(
    State(app): State<App>,
    h: HeaderMap,
    Json(q): Json<Challenge>,
) -> Result<Json<Value>> {
    let nonce = api::command_nonce(&h)?;
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = auth::user(&mut tx, &h).await?;
    let r = terms(&mut tx, &u, &q.order).await?;
    let used: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM commands WHERE uid=? AND nonce=?)")
            .bind(&u.id)
            .bind(nonce)
            .fetch_one(&mut *tx)
            .await?;
    ensure(!used, "此操作已有结果，请核对原回执")?;
    if app.mail.mode() == "unconfigured" {
        return Err(unavailable("尚未配置邮箱投递，请联系平台服务人员"));
    }
    let t = now();
    let signature = binding(&app, &r, nonce);
    let recent=sqlx::query("SELECT id,nonce,binding,created,expires,status,attempts FROM c2c_release_challenges
        WHERE seller=? AND order_id=? AND created>? AND status<>'failed' ORDER BY created DESC,rowid DESC LIMIT 1")
        .bind(&u.id).bind(&q.order).bind(t-RESEND_AFTER).fetch_optional(&mut *tx).await?;
    if let Some(existing) = recent {
        if existing.get::<&str, _>("nonce") == nonce
            && existing.get::<Vec<u8>, _>("binding") == signature
            && existing.get::<&str, _>("status") == "ready"
            && existing.get::<i64, _>("attempts") < MAX_ATTEMPTS
        {
            return Ok(response(
                &r,
                existing.get("id"),
                existing.get("expires"),
                existing.get::<i64, _>("created") + RESEND_AFTER,
            ));
        }
        return Err(Error(
            StatusCode::TOO_MANY_REQUESTS,
            "本单验证码请求过于频繁，请稍后重试".into(),
        ));
    }
    let issued: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM c2c_release_challenges WHERE seller=? AND order_id=? AND created>?",
    )
    .bind(&u.id)
    .bind(&q.order)
    .bind(t - 3600)
    .fetch_one(&mut *tx)
    .await?;
    if issued >= 10 {
        return Err(Error(
            StatusCode::TOO_MANY_REQUESTS,
            "本单验证邮件已达每小时上限".into(),
        ));
    }
    // Expired authorizations have no accounting role. Keep cleanup bounded under load.
    sqlx::query("DELETE FROM c2c_release_challenges WHERE rowid IN (SELECT rowid FROM c2c_release_challenges WHERE expires<? ORDER BY expires LIMIT 64)")
        .bind(t-3600).execute(&mut *tx).await?;
    sqlx::query("UPDATE c2c_release_challenges SET status='superseded' WHERE seller=? AND order_id=? AND status='sending'")
        .bind(&u.id).bind(&q.order).execute(&mut *tx).await?;
    let cid = id();
    let code = format!("{:08}", OsRng.gen_range(0..100_000_000u32));
    let mac = hmac::sign(&app.market_cursor_key, &payload(&signature, &cid, &code));
    sqlx::query("INSERT INTO c2c_release_challenges(id,seller,order_id,nonce,session_hash,binding,mac,created,expires,status)
        VALUES(?,?,?,?,?,?,?,?,?,'sending')").bind(&cid).bind(&u.id).bind(&q.order).bind(nonce).bind(r.get::<&str,_>("session_hash"))
        .bind(&signature).bind(mac.as_ref()).bind(t).bind(t+VALID_FOR).execute(&mut *tx).await?;
    tx.commit().await?;
    let method = match r.get::<&str, _>("method") {
        name @ ("支付宝" | "微信支付" | "微信" | "银行卡") => name,
        _ => "订单约定通道",
    };
    let mut summary = format!(
        "订单 {}\r\n放币 {} USDT\r\n应核实到账 {} CNY（{}）\r\n买方账户 {}",
        q.order,
        fmt(r.get("quantity")),
        fmt(r.get("fiat")),
        method,
        r.get::<&str, _>("buyer")
    );
    if let Some(reference) = r.get::<Option<&str>, _>("incoming_ref") {
        summary.push_str(&format!(
            "\r\n卖方核对的到账记录第 {} 版，流水尾号 {}",
            r.get::<i64, _>("incoming_revision"),
            tail(reference)
        ));
    }
    if let Some(s) = short_terms(&r) {
        summary.push_str(&format!(
            "\r\n少付核收 · 原收 {} CNY，补收 {} CNY，案件 {} 第 {} 版",
            s["original"].as_str().unwrap(),
            s["supplement"].as_str().unwrap(),
            s["review"].as_str().unwrap(),
            s["revision"]
        ));
    }
    if let Some(excess) = r.get::<Option<i64>, _>("excess") {
        summary.push_str(&format!("\r\n卖方登记实收 {} CNY，多付 {} CNY。按订单原数量放币后，双方需在本单售后核对原路退差额。",
            fmt(r.get::<i64,_>("fiat")+excess),fmt(excess)));
    }
    let sent = app
        .mail
        .release(&app, &cid, r.get("email"), &summary, &code)
        .await;
    if let Err(error) = sent {
        sqlx::query(
            "UPDATE c2c_release_challenges SET status='failed' WHERE id=? AND status='sending'",
        )
        .bind(&cid)
        .execute(&app.writer)
        .await?;
        return Err(error);
    }
    // Only supersede a delivered code once its replacement is delivered. Recheck
    // the initiating session and the escrow under the writer after SMTP I/O.
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let confirmation = async {
        let current = auth::user(&mut tx, &h).await?;
        let current_terms = terms(&mut tx, &current, &q.order).await?;
        ensure(
            binding(&app, &current_terms, nonce) == signature,
            "账户或订单已变更，请重新核对",
        )
    }
    .await;
    if let Err(e) = confirmation {
        if e.0.is_client_error() {
            sqlx::query("UPDATE c2c_release_challenges SET status='superseded' WHERE id=? AND status='sending'")
                .bind(&cid).execute(&mut *tx).await?;
            tx.commit().await?;
        }
        return Err(e);
    }
    let changed=sqlx::query("UPDATE c2c_release_challenges SET status='ready' WHERE id=? AND status='sending' AND expires>?
        AND NOT EXISTS(SELECT 1 FROM commands WHERE uid=? AND nonce=?)")
        .bind(&cid).bind(now()).bind(&u.id).bind(nonce).execute(&mut *tx).await?.rows_affected();
    ensure(changed == 1, "本次授权已结束，请核对订单回执")?;
    sqlx::query("UPDATE c2c_release_challenges SET status='superseded' WHERE seller=? AND order_id=? AND id<>? AND status='ready'")
        .bind(&u.id).bind(&q.order).bind(&cid).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(response(&r, &cid, t + VALID_FOR, t + RESEND_AFTER))
}

pub struct Authorization {
    seller: String,
    order: String,
    pub incoming_revision: Option<i64>,
}
impl Authorization {
    pub fn matches(&self, seller: &str, order: &str) -> bool {
        self.seller == seller && self.order == order
    }
}

// A rejected attempt is committed by the caller before returning its business error.
// Successful consumption and the escrow settlement commit in the same transaction.
pub async fn verify(
    c: &mut SqliteConnection,
    app: &App,
    u: &User,
    order: &str,
    nonce: &str,
    input: &Value,
) -> Result<Option<Authorization>> {
    let r = terms(c, u, order).await?;
    if let Some(e) = r.get::<Option<i64>, _>("excess") {
        ensure(
            input["overpayment"] == crate::c2c_incoming::excess_terms(r.get("fiat"), e),
            "放币前请核对本笔多付款与原路退款差额",
        )?;
    } else {
        ensure(
            input["overpayment"].is_null(),
            "到账记录已更新，请重新核对本单",
        )?;
    }
    let Some(cid) = input["challenge"].as_str().filter(|x| x.len() == 36) else {
        return Ok(None);
    };
    let expected = binding(app, &r, nonce);
    let row=sqlx::query("SELECT mac FROM c2c_release_challenges WHERE id=? AND seller=? AND order_id=? AND nonce=? AND session_hash=?
        AND binding=? AND status='ready' AND attempts<? AND expires>?")
        .bind(cid).bind(&u.id).bind(order).bind(nonce).bind(r.get::<&str,_>("session_hash")).bind(&expected)
        .bind(MAX_ATTEMPTS).bind(now()).fetch_optional(&mut *c).await?;
    let Some(proof) = row else { return Ok(None) };
    let code = input["code"].as_str().unwrap_or("");
    let valid = code.len() == 8
        && code.bytes().all(|b| b.is_ascii_digit())
        && hmac::verify(
            &app.market_cursor_key,
            &payload(&expected, cid, code),
            proof.get("mac"),
        )
        .is_ok();
    if !valid {
        sqlx::query("UPDATE c2c_release_challenges SET attempts=attempts+1 WHERE id=?")
            .bind(cid)
            .execute(c)
            .await?;
        return Ok(None);
    }
    sqlx::query("UPDATE c2c_release_challenges SET status='used' WHERE id=?")
        .bind(cid)
        .execute(&mut *c)
        .await?;
    if r.get::<Option<i64>, _>("excess").is_some() {
        let updated=sqlx::query("UPDATE c2c_overpayments SET challenge=? WHERE order_id=? AND revision=? AND challenge IS NULL")
            .bind(cid).bind(order).bind(r.get::<i64,_>("incoming_revision")).execute(&mut *c).await?;
        ensure(
            updated.rows_affected() == 1,
            "本笔多付记录已变更，请重新核对",
        )?;
    }
    if let Some(review) = r.get::<Option<i64>, _>("short_review") {
        sqlx::query("INSERT INTO c2c_shortfall_releases(order_id,review,revision,challenge) VALUES(?,?,?,?)").bind(order).bind(review).bind(r.get::<i64,_>("short_revision")).bind(cid).execute(c).await?;
    }
    Ok(Some(Authorization {
        seller: u.id.clone(),
        order: order.to_owned(),
        incoming_revision: r.get("incoming_revision"),
    }))
}
