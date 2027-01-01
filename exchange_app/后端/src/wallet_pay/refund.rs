//! An original recipient may send some or all of a payment back. Every step
//! binds the observed cumulative amount. Resolution fences a delayed confirm.
use super::*;
const REFUND: &str = "funding-original-refund-v1";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LookupRefund {
    original: String,
    amount: String,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Refund {
    pub original: String,
    pub sender: String,
    pub recipient: String,
    pub asset: String,
    pub total: String,
    pub prior: String,
    pub amount: String,
}

impl Refund {
    pub(super) fn fingerprint(&self) -> String {
        digest(json!([REFUND, self]).to_string().as_bytes())
    }
    fn quantity(&self) -> Result<i64> {
        let n = fixed(&self.amount)?;
        let prior = nonnegative_fixed(&self.prior)?;
        let total = fixed(&self.total)?;
        ensure(
            self.amount == fmt(n)
                && self.total == fmt(total)
                && self.prior == fmt(prior)
                && n <= total - prior,
            "退款数量不能超过原单剩余可退金额",
        )?;
        Ok(n)
    }
    async fn load(c: &mut SqliteConnection, u: &User, id: &str, amount: &str) -> Result<Self> {
        customer(u)?;
        u.active()?;
        ensure(id.len() == 36 && amount.len() <= 32, "请核对原单和退款金额")?;
        let r=sqlx::query("SELECT p.id,p.asset,p.amount,r.sender,COALESCE((SELECT cumulative FROM pay_refunds f WHERE f.original=p.id ORDER BY seq DESC LIMIT 1),0) prior
            FROM pay_receipts r JOIN pay_requests p ON p.id=r.id JOIN users s ON s.id=r.sender
            WHERE r.id=? AND r.recipient=? AND p.recipient=r.recipient AND r.sender<>r.recipient
            AND r.created<=? AND s.role='customer' AND s.banned=0 AND s.frozen=0 AND s.id<>'@reserve'
            AND NOT EXISTS(SELECT 1 FROM pay_refunds x WHERE x.id=r.id)")
            .bind(id).bind(&u.id).bind(now()).fetch_optional(c).await?.ok_or_else(||bad("请核对原收款记录和付款账户状态"))?;
        let q = Self {
            original: r.get("id"),
            sender: u.id.clone(),
            recipient: r.get("sender"),
            asset: r.get("asset"),
            total: fmt(r.get("amount")),
            prior: fmt(r.get("prior")),
            amount: amount.into(),
        };
        q.quantity()?;
        Ok(q)
    }
    async fn check(&self, c: &mut SqliteConnection, u: &User) -> Result<i64> {
        let live = Self::load(c, u, &self.original, &self.amount).await?;
        ensure(*self == live, "原单或已退金额有变化，请重新核对")?;
        debit_policy(c, u, &self.asset, self.quantity()?).await
    }
    async fn closed(&self, c: &mut SqliteConnection, key: &str) -> Result<bool> {
        let prior: Option<String> =
            sqlx::query_scalar("SELECT fingerprint FROM pay_refund_closed WHERE uid=? AND nonce=?")
                .bind(&self.sender)
                .bind(key)
                .fetch_optional(c)
                .await?;
        if let Some(hash) = prior {
            ensure(hash == self.fingerprint(), "操作编号与退款内容不符")?;
            return Ok(true);
        }
        Ok(false)
    }
    async fn pending(&self, c: &mut SqliteConnection, u: &User, key: &str) -> Result<i64> {
        ensure(
            !self.closed(c, key).await?,
            "这次退款申请已关闭，请重新核对",
        )?;
        self.check(c, u).await
    }
}

pub async fn preview(State(a): State<App>, h: HeaderMap, Json(v): Json<LookupRefund>) -> Reply {
    let mut tx = a.trade_reads.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    auth::rate(&a, format!("refund-preview/{}", u.id), 80)?;
    let q = Refund::load(&mut tx, &u, &v.original, &v.amount).await?;
    let free = balance(&mut tx, &u.id, "funding", &q.asset).await?.0;
    let (_, whitelist, until) = policy(&mut tx, &u).await?;
    Ok(Json(
        json!({"owner":u.id,"terms":q,"available":fmt(free),"sufficient":free>=q.quantity()?,
          "remaining":fmt(fixed(&q.total)?-nonnegative_fixed(&q.prior)?-q.quantity()?),
          "whitelist":whitelist,"holdUntil":until,"serverNow":now()}),
    ))
}
fn verification(mut out: Json<Value>, a: &App, q: &Refund, factor: bool) -> Json<Value> {
    out.0["authenticatorRequired"] = json!(factor);
    out.0["delivery"] = json!(a.mail.mode());
    out.0["owner"] = json!(q.sender);
    out.0["terms"] = json!(q);
    out
}
pub async fn challenge(State(a): State<App>, h: HeaderMap, Json(q): Json<Refund>) -> Reply {
    let key = api::command_nonce(&h)?;
    let hash = q.fingerprint();
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = auth::user(&mut tx, &h).await?;
    customer(&u)?;
    ensure(q.sender == u.id, "退款账户不符")?;
    if let Some(item) = history::stored(&mut tx, &u, key, &hash).await? {
        return Ok(Json(json!({"owner":u.id,"item":item})));
    }
    q.pending(&mut tx, &u, key).await?;
    let binding = Binding::new(&mut tx, &h, &u, key, &hash, PURPOSE, REFUND).await?;
    let factor = auth::authenticator::enabled(&mut tx, &u.id).await?;
    let letter = match binding.issue(&mut tx, &a, &u).await? {
        Issue::Ready(r) => return Ok(verification(r, &a, &q, factor)),
        Issue::Send(l) => l,
    };
    tx.commit().await?;
    let description = format!(
        "你正在从资金账户将站内收款退回原付款人。\r\n原收付单号 {}\r\n原付款人 UID {}\r\n原单数量 {} {}\r\n此前已退 {} {}\r\n本次退款 {} {}\r\n手续费 0\r\n\r\n验证码 {}\r\n确认会立即扣款。只在你本人发起退款时输入，切勿向他人提供验证码。10 分钟内有效。",
        q.original, q.recipient, q.total, q.asset, q.prior, q.asset, q.amount, q.asset, letter.code
    );
    binding
        .deliver(&a, &letter, "站内退款确认", description)
        .await?;
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let current = auth::user(&mut tx, &h).await?;
    ensure(current.id == u.id, "会话已变化")?;
    q.pending(&mut tx, &current, key).await?;
    let live = Binding::new(&mut tx, &h, &current, key, &hash, PURPOSE, REFUND).await?;
    ensure(
        live.generation() == binding.generation(),
        "登录设备已变更，请重新核对",
    )?;
    let out = binding.ready(&mut tx, &letter).await?;
    tx.commit().await?;
    Ok(verification(out, &a, &q, factor))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Approval {
    terms: Refund,
    challenge: String,
    code: String,
    #[serde(default)]
    authenticator_code: String,
}

pub async fn confirm(State(a): State<App>, h: HeaderMap, Json(v): Json<Approval>) -> Reply {
    let q = &v.terms;
    let key = api::command_nonce(&h)?;
    let hash = q.fingerprint();
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = auth::user(&mut tx, &h).await?;
    customer(&u)?;
    ensure(q.sender == u.id, "退款账户不符")?;
    if let Some(item) = history::stored(&mut tx, &u, key, &hash).await? {
        return Ok(Json(item));
    }
    let policy = q.pending(&mut tx, &u, key).await?;
    let binding = Binding::new(&mut tx, &h, &u, key, &hash, PURPOSE, REFUND).await?;
    let factor = auth::authenticator::enabled(&mut tx, &u.id).await?;
    let mail = auth::Login::mail_code(v.challenge.clone(), v.code);
    if let Some(err) = binding
        .authorize(&mut tx, &a, &u, &mail, &v.authenticator_code)
        .await?
    {
        tx.commit().await?;
        return Err(err);
    }
    // Created and paid in one transaction. No scannable request is ever live.
    let t = now();
    let pay = Terms {
        id: id(),
        asset: q.asset.clone(),
        recipient: q.recipient.clone(),
        amount: q.amount.clone(),
        expires: t + 1800,
    };
    let prior = nonnegative_fixed(&q.prior)?;
    let cumulative = prior + q.quantity()?;
    sqlx::query(
        "INSERT INTO pay_requests(id,recipient,asset,amount,created,expires) VALUES(?,?,?,?,?,?)",
    )
    .bind(&pay.id)
    .bind(&pay.recipient)
    .bind(&pay.asset)
    .bind(q.quantity()?)
    .bind(t)
    .bind(pay.expires)
    .execute(&mut *tx)
    .await?;
    post(
        &mut tx,
        &u,
        &pay,
        key,
        &hash,
        &v.challenge,
        binding.generation(),
        factor,
        policy,
    )
    .await?;
    sqlx::query("INSERT INTO pay_refunds(id,original,prior,cumulative) VALUES(?,?,?,?)")
        .bind(&pay.id)
        .bind(&q.original)
        .bind(prior)
        .bind(cumulative)
        .execute(&mut *tx)
        .await?;
    audit(
        &mut tx,
        &u.id,
        "wallet_refund",
        &pay.id,
        &format!(
            "{}|{}|{}|{}|{}",
            q.original, prior, cumulative, hash, v.challenge
        ),
    )
    .await?;
    let item = history::stored(&mut tx, &u, key, &hash)
        .await?
        .ok_or_else(|| bad("缺少退款回执"))?;
    tx.commit().await?;
    Ok(Json(item))
}

// Either return the committed receipt or durably close this exact nonce.
// A delayed submit and resolution serialize on the same database writer.
pub async fn resolve(State(a): State<App>, h: HeaderMap, Json(q): Json<Refund>) -> Reply {
    let key = api::command_nonce(&h)?;
    let hash = q.fingerprint();
    let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
    let u = auth::user(&mut tx, &h).await?;
    customer(&u)?;
    ensure(q.sender == u.id, "退款账户不符")?;
    auth::rate(&a, format!("refund-resolve/{}", u.id), 60)?;
    if let Some(item) = history::stored(&mut tx, &u, key, &hash).await? {
        return Ok(Json(json!({"owner":u.id,"item":item,"closed":false})));
    }
    if !q.closed(&mut tx, key).await? {
        q.quantity()?;
        let ok: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pay_receipts r JOIN pay_requests p ON r.id=p.id
          WHERE r.id=? AND r.sender=? AND r.recipient=? AND p.amount=? AND p.asset=?
          AND NOT EXISTS(SELECT 1 FROM pay_refunds WHERE id=r.id))",
        )
        .bind(&q.original)
        .bind(&q.recipient)
        .bind(&u.id)
        .bind(fixed(&q.total)?)
        .bind(&q.asset)
        .fetch_one(&mut *tx)
        .await?;
        ensure(ok, "原单与退款信息不符")?;
        sqlx::query("INSERT INTO pay_refund_closed(uid,nonce,fingerprint,original,created) VALUES(?,?,?,?,?)")
          .bind(&u.id).bind(key).bind(&hash).bind(&q.original).bind(now()).execute(&mut *tx).await?;
        audit(
            &mut tx,
            &u.id,
            "refund_closed",
            &hash,
            &format!("{}|{}", q.original, digest(key.as_bytes())),
        )
        .await?;
    }
    tx.commit().await?;
    Ok(Json(json!({"owner":u.id,"item":null,"closed":true})))
}
