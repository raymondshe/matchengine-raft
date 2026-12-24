use super::{
    action_mail::{Binding, Issue},
    *,
};
use crate::api;
use ring::aead;
use zeroize::Zeroizing;

const PURPOSE: &str = "email_identity";
const DOMAIN: &str = "exchange-email-identity-v1";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Terms {
    revision: i64,
    new_code: String,
}

impl Terms {
    fn validate(&self) -> Result<()> {
        let b = self.new_code.as_bytes();
        let types = [
            b.iter().any(u8::is_ascii_uppercase),
            b.iter().any(u8::is_ascii_lowercase),
            b.iter().any(u8::is_ascii_digit),
            b.contains(&b'_'),
        ];
        ensure(
            self.revision >= 0
                && (6..=8).contains(&b.len())
                && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
                && types.iter().filter(|v| **v).count() >= 3,
            "防钓鱼码须为 6 至 8 位，并含大写字母、小写字母、数字、下划线中的至少三类",
        )
    }
}

fn status_value(revision: i64, at: Option<i64>) -> Value {
    json!({"enabled":revision>0,"revision":revision,"changedMs":at})
}
pub async fn status(c: &mut SqliteConnection, uid: &str) -> Result<Value> {
    let current: Option<(i64, i64)> =
        sqlx::query_as("SELECT revision,changed_ms FROM account_mail_codes WHERE uid=?")
            .bind(uid)
            .fetch_optional(c)
            .await?;
    Ok(match current {
        Some((v, t)) => status_value(v, Some(t)),
        None => status_value(0, None),
    })
}

pub(super) async fn discrepancies(c: &mut SqliteConnection) -> Result<i64> {
    let format: i64 = sqlx::query_scalar("PRAGMA application_id")
        .fetch_one(&mut *c)
        .await?;
    if format & crate::ledger::MAIL_IDENTITY == 0 {
        return Ok(0);
    }
    let objects:i64=sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE name IN
        ('account_mail_codes','mail_code_changes','mail_code_pending','mail_code_head_retain','mail_code_head_version',
         'mail_code_change_retain','mail_code_change_immutable','mail_code_device_done','mail_code_statement_done',
         'mail_code_appeal_done','mail_code_cancel_done','mail_code_release_done','mail_code_margin_done')")
        .fetch_one(&mut *c).await?;
    if objects != 13 {
        return Ok(13 - objects);
    }
    Ok(sqlx::query_scalar("WITH versions AS (
        SELECT uid,MAX(revision) last,COUNT(*) n FROM mail_code_changes GROUP BY uid)
        SELECT (SELECT count(*) FROM versions v LEFT JOIN account_mail_codes m ON m.uid=v.uid
            WHERE m.uid IS NULL OR v.last<>m.revision OR v.n<>v.last)
        +(SELECT count(*) FROM account_mail_codes m WHERE NOT EXISTS (
            SELECT 1 FROM mail_code_changes h WHERE h.uid=m.uid AND h.revision=m.revision AND h.at_ms=m.changed_ms))
        +(SELECT count(*) FROM mail_code_changes h LEFT JOIN device_audit a ON a.seq=h.event
            WHERE a.seq IS NULL OR a.uid<>h.uid OR a.at_ms<>h.at_ms
             OR a.action<>CASE h.revision WHEN 1 THEN 'mail_code_enable' ELSE 'mail_code_change' END)
        +(SELECT count(*) FROM device_audit a WHERE a.action IN ('mail_code_enable','mail_code_change')
            AND NOT EXISTS(SELECT 1 FROM mail_code_changes h WHERE h.event=a.seq))
        +(SELECT count(*) FROM mail_code_pending p WHERE p.uid IS NOT NULL AND NOT EXISTS (
            SELECT 1 FROM mail_code_changes h WHERE h.uid=p.uid AND h.revision=p.revision))
        +(SELECT EXISTS(SELECT 1 FROM account_mail_codes) AND NOT EXISTS(SELECT 1 FROM authenticator_authority))")
        .fetch_one(c).await?)
}
fn unavailable_code() -> Error {
    unavailable("无法核对邮件防钓鱼码，请联系平台核对账本及安全密钥")
}
fn encryption_key(master: &hmac::Key, uid: &str) -> Result<aead::LessSafeKey> {
    let key = hmac::sign(master, format!("{DOMAIN}/encryption/{uid}").as_bytes());
    Ok(aead::LessSafeKey::new(
        aead::UnboundKey::new(&aead::AES_256_GCM, key.as_ref()).map_err(|_| unavailable_code())?,
    ))
}
fn associated(uid: &str, revision: i64) -> aead::Aad<String> {
    aead::Aad::from(format!("{DOMAIN}/{uid}/{revision}"))
}
fn encrypt(
    master: &hmac::Key,
    uid: &str,
    revision: i64,
    code: &str,
) -> Result<([u8; 12], Vec<u8>)> {
    let mut iv = [0; 12];
    OsRng.fill_bytes(&mut iv);
    let mut sealed = code.as_bytes().to_vec();
    encryption_key(master, uid)?
        .seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(iv),
            associated(uid, revision),
            &mut sealed,
        )
        .map_err(|_| unavailable_code())?;
    Ok((iv, sealed))
}

// A readable code is only materialized for delivery to the bound mailbox.
type Seal = (String, i64, Vec<u8>, Vec<u8>);
const RECIPIENT: &str = "SELECT m.uid,m.revision,m.iv,m.sealed FROM account_devices d
    JOIN account_mail_codes m ON m.uid=d.uid WHERE d.email=?";
pub(crate) struct MailBody(String);
impl MailBody {
    pub(crate) fn into_string(self) -> String {
        self.0
    }
}
async fn render(
    c: &mut SqliteConnection,
    app: &App,
    seal: Option<Seal>,
    body: String,
) -> Result<MailBody> {
    let Some((uid, rev, iv, ciphertext)) = seal else {
        return Ok(MailBody(body));
    };
    let key = app.authenticator_keys.get(c, false).await?;
    let mut raw = Zeroizing::new(ciphertext);
    let code = encryption_key(key, &uid)?
        .open_in_place(
            aead::Nonce::try_assume_unique_for_key(&iv).map_err(|_| unavailable_code())?,
            associated(&uid, rev),
            &mut raw,
        )
        .map_err(|_| unavailable_code())?;
    let code = std::str::from_utf8(code).map_err(|_| unavailable_code())?;
    Ok(MailBody(format!(
        "交易所 Pro · 邮件防钓鱼码 {code}\r\n\r\n{body}"
    )))
}

pub(crate) async fn prepare(app: &App, email: &str, body: String) -> Result<MailBody> {
    let mut tx = app.db.begin().await?;
    let current = sqlx::query_as(RECIPIENT)
        .bind(email)
        .fetch_optional(&mut *tx)
        .await?;
    let prepared = render(&mut tx, app, current, body).await?;
    tx.commit().await?;
    Ok(prepared)
}

pub(crate) async fn prepare_queued(
    c: &mut SqliteConnection,
    app: &App,
    mail: &str,
    email: &str,
    body: String,
) -> Result<MailBody> {
    let recipient = digest(email.as_bytes());
    sqlx::query(
        "INSERT OR IGNORE INTO mail_code_pending(mail_id,recipient_hash,uid,revision,iv,sealed)
        SELECT ?1,?2,m.uid,m.revision,m.iv,m.sealed FROM (SELECT 1) one
        LEFT JOIN account_devices d ON d.email=?3 LEFT JOIN account_mail_codes m ON m.uid=d.uid",
    )
    .bind(mail)
    .bind(&recipient)
    .bind(email)
    .execute(&mut *c)
    .await?;
    let row = sqlx::query("SELECT * FROM mail_code_pending WHERE mail_id=?")
        .bind(mail)
        .fetch_one(&mut *c)
        .await?;
    if row
        .get::<Option<&str>, _>("recipient_hash")
        .is_some_and(|stored| stored != recipient)
    {
        return Err(Error(
            StatusCode::CONFLICT,
            "该邮件的绑定收件地址已变更".into(),
        ));
    }
    let stamp = row
        .get::<Option<String>, _>("uid")
        .map(|uid| (uid, row.get("revision"), row.get("iv"), row.get("sealed")));
    render(c, app, stamp, body).await
}

struct Change<'a> {
    uid: &'a str,
    operation: &'a str,
    fingerprint: String,
}
impl<'a> Change<'a> {
    async fn new(
        c: &mut SqliteConnection,
        app: &App,
        uid: &'a str,
        operation: &'a str,
        terms: &Terms,
    ) -> Result<Self> {
        terms.validate()?;
        let key = app.authenticator_keys.get(c, true).await?;
        let value = json!([
            DOMAIN,
            "operation",
            uid,
            operation,
            terms.revision,
            terms.new_code
        ]);
        let fingerprint = hex::encode(hmac::sign(key, value.to_string().as_bytes()).as_ref());
        Ok(Self {
            uid,
            operation,
            fingerprint,
        })
    }
    async fn receipt(&self, c: &mut SqliteConnection) -> Result<Option<Value>> {
        let row = sqlx::query(
            "SELECT fingerprint,revision,at_ms FROM mail_code_changes WHERE uid=? AND operation=?",
        )
        .bind(self.uid)
        .bind(self.operation)
        .fetch_optional(c)
        .await?;
        let Some(row) = row else { return Ok(None) };
        ensure(
            row.get::<String, _>("fingerprint") == self.fingerprint,
            "操作编号已用于另一项防钓鱼码设置",
        )?;
        Ok(Some(self.result(row.get("revision"), row.get("at_ms"))))
    }
    fn result(&self, rev: i64, at: i64) -> Value {
        json!({"owner":self.uid,"operation":self.operation,"mailCode":status_value(rev,Some(at))})
    }
}
async fn revision(c: &mut SqliteConnection, uid: &str, expected: i64) -> Result<()> {
    let current: Option<i64> =
        sqlx::query_scalar("SELECT revision FROM account_mail_codes WHERE uid=?")
            .bind(uid)
            .fetch_optional(c)
            .await?;
    ensure(
        current.unwrap_or(0) == expected,
        "防钓鱼码已更新，请刷新账户安全页",
    )
}

pub async fn challenge(
    State(app): State<App>,
    h: HeaderMap,
    Json(terms): Json<Terms>,
) -> Result<Json<Value>> {
    let op = api::command_nonce(&h)?;
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = user(&mut tx, &h).await?;
    let change = Change::new(&mut tx, &app, &u.id, op, &terms).await?;
    if let Some(saved) = change.receipt(&mut tx).await? {
        return Ok(Json(json!({"item":saved})));
    }
    revision(&mut tx, &u.id, terms.revision).await?;
    let bound = Binding::new(&mut tx, &h, &u, op, &change.fingerprint, PURPOSE, DOMAIN).await?;
    let factor = authenticator::enabled(&mut tx, &u.id).await?;
    let letter = match bound.issue(&mut tx, &app, &u).await? {
        Issue::Ready(r) => return Ok(challenge_response(r, &u.id, op, terms.revision, factor)),
        Issue::Send(letter) => letter,
    };
    tx.commit().await?;
    let action = if terms.revision == 0 {
        "设置邮件防钓鱼码"
    } else {
        "更换邮件防钓鱼码"
    };
    let body = format!(
        "你正在{action}。\r\n操作编号 {op}\r\n\r\n验证码 {}\r\n请在发起设置的设备输入，10 分钟内有效。",
        letter.code
    );
    bound.deliver(&app, &letter, action, body).await?;
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let current = user(&mut tx, &h).await?;
    ensure(current.id == u.id, "请在原账户核对设置")?;
    revision(&mut tx, &u.id, terms.revision).await?;
    let r = bound.ready(&mut tx, &letter).await?;
    let factor = authenticator::enabled(&mut tx, &u.id).await?;
    tx.commit().await?;
    Ok(challenge_response(r, &u.id, op, terms.revision, factor))
}

fn challenge_response(
    mut r: Json<Value>,
    uid: &str,
    op: &str,
    revision: i64,
    factor: bool,
) -> Json<Value> {
    r.0["owner"] = json!(uid);
    r.0["operation"] = json!(op);
    r.0["revision"] = json!(revision);
    r.0["authenticatorRequired"] = json!(factor);
    r
}

pub async fn receipt(State(app): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let op = api::command_nonce(&h)?;
    let mut tx = app.db.begin().await?;
    let u = user(&mut tx, &h).await?;
    let row: Option<(i64, i64)> =
        sqlx::query_as("SELECT revision,at_ms FROM mail_code_changes WHERE uid=? AND operation=?")
            .bind(&u.id)
            .bind(op)
            .fetch_optional(&mut *tx)
            .await?;
    let item = row.map(
        |(rev, at)| json!({"owner":u.id,"operation":op,"mailCode":status_value(rev,Some(at))}),
    );
    Ok(Json(json!({"owner":u.id,"operation":op,"item":item})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Confirm {
    terms: Terms,
    challenge: String,
    code: String,
    #[serde(default)]
    authenticator_code: String,
}
pub async fn confirm(
    State(app): State<App>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(q): Json<Confirm>,
) -> Result<Json<Value>> {
    let op = api::command_nonce(&h)?;
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = user(&mut tx, &h).await?;
    let change = Change::new(&mut tx, &app, &u.id, op, &q.terms).await?;
    if let Some(saved) = change.receipt(&mut tx).await? {
        return Ok(Json(saved));
    }
    revision(&mut tx, &u.id, q.terms.revision).await?;
    let bound = Binding::new(&mut tx, &h, &u, op, &change.fingerprint, PURPOSE, DOMAIN).await?;
    let mail = Login::mail_code(q.challenge, q.code);
    if let Some(error) = bound
        .authorize(&mut tx, &app, &u, &mail, &q.authenticator_code)
        .await?
    {
        tx.commit().await?;
        return Err(error);
    }
    let rev = q
        .terms
        .revision
        .checked_add(1)
        .ok_or_else(|| bad("防钓鱼码版本已达上限"))?;
    let key = app.authenticator_keys.get(&mut tx, false).await?;
    let (iv, cipher) = encrypt(key, &u.id, rev, &q.terms.new_code)?;
    let at = now_ms();
    sqlx::query("INSERT INTO account_mail_codes(uid,revision,iv,sealed,changed_ms) VALUES(?,?,?,?,?)
        ON CONFLICT(uid) DO UPDATE SET revision=excluded.revision,iv=excluded.iv,sealed=excluded.sealed,changed_ms=excluded.changed_ms")
        .bind(&u.id).bind(rev).bind(iv.as_slice()).bind(cipher).bind(at).execute(&mut *tx).await?;
    let label: String = sqlx::query_scalar("SELECT device_label FROM account_devices WHERE uid=?")
        .bind(&u.id)
        .fetch_one(&mut *tx)
        .await?;
    let installation = device(&h)?;
    let event = activity::record(
        &mut tx,
        &u.id,
        if rev == 1 {
            "mail_code_enable"
        } else {
            "mail_code_change"
        },
        &label,
        at,
        activity::Origin::new(peer, &installation),
    )
    .await?;
    sqlx::query("INSERT INTO mail_code_changes(uid,operation,fingerprint,revision,at_ms,event) VALUES(?,?,?,?,?,?)")
        .bind(&u.id).bind(op).bind(&change.fingerprint).bind(rev).bind(at).bind(event).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(change.result(rev, at)))
}
