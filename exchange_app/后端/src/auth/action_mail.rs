// Mail proof for one confirmed set of financial terms on the current device and session.
use super::*;
pub struct Binding {
    pub email: String,
    generation: i64,
    scope: String,
    purpose: &'static str,
}
pub struct Letter {
    pub id: String,
    pub code: String,
    created: i64,
}
pub enum Issue {
    Ready(Json<Value>),
    Send(Letter),
}
impl Binding {
    pub async fn new(
        c: &mut SqliteConnection,
        h: &HeaderMap,
        user: &User,
        nonce: &str,
        fingerprint: &str,
        purpose: &'static str,
        domain: &str,
    ) -> Result<Self> {
        let (email, generation) =
            sqlx::query_as("SELECT email,generation FROM account_devices WHERE uid=?")
                .bind(&user.id)
                .fetch_one(c)
                .await?;
        let scope = digest(
            json!([domain, user.id, device(h)?, secret(h)?, nonce, fingerprint])
                .to_string()
                .as_bytes(),
        );
        Ok(Self {
            email,
            generation,
            scope,
            purpose,
        })
    }
    pub fn generation(&self) -> i64 {
        self.generation
    }
    fn reply(&self, id: &str, at: i64) -> Json<Value> {
        let (local, domain) = self.email.split_once('@').unwrap_or(("", &self.email));
        Json(
            json!({"challenge":id,"email":format!("{}***@{domain}",local.chars().next().unwrap_or('*')),"expires":at+600,"resendAt":at+45,"serverNow":now()}),
        )
    }
    pub async fn issue(&self, c: &mut SqliteConnection, a: &App, u: &User) -> Result<Issue> {
        let t = now();
        if let Some(r)=sqlx::query("SELECT id,status,created,attempts FROM email_challenges WHERE email=? AND purpose=? AND device_hash=? AND generation=? AND created>? AND status<>'failed' ORDER BY created DESC,rowid DESC LIMIT 1")
            .bind(&self.email).bind(self.purpose).bind(&self.scope).bind(self.generation).bind(t-45).fetch_optional(&mut *c).await? {
            if r.get::<&str,_>("status")=="ready" && r.get::<i64,_>("attempts")<5 { return Ok(Issue::Ready(self.reply(r.get("id"),r.get("created")))); }
            return Err(Error(StatusCode::TOO_MANY_REQUESTS,"此变更的验证邮件已申请，请稍后重试".into()));
        }
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM email_challenges WHERE email=? AND purpose=? AND created>?",
        )
        .bind(&self.email)
        .bind(self.purpose)
        .bind(t - 3600)
        .fetch_one(&mut *c)
        .await?;
        if count >= 10 {
            return Err(Error(
                StatusCode::TOO_MANY_REQUESTS,
                "本小时验证邮件已达上限".into(),
            ));
        }
        sqlx::query("UPDATE email_challenges SET status='used' WHERE email=? AND purpose=? AND device_hash=? AND status='sending'")
            .bind(&self.email).bind(self.purpose).bind(&self.scope).execute(&mut *c).await?;
        let letter = Letter {
            id: id(),
            code: format!("{:08}", OsRng.gen_range(0..100_000_000u32)),
            created: t,
        };
        let mac = proof(
            a,
            &letter.id,
            &self.email,
            self.purpose,
            &self.scope,
            &letter.code,
        );
        sqlx::query("INSERT INTO email_challenges(id,email,purpose,device_hash,uid,generation,mac,created,expires,status) VALUES(?,?,?,?,?,?,?,?,?,'sending')")
            .bind(&letter.id).bind(&self.email).bind(self.purpose).bind(&self.scope).bind(&u.id).bind(self.generation).bind(mac).bind(t).bind(t+600).execute(c).await?;
        Ok(Issue::Send(letter))
    }
    pub async fn deliver(
        &self,
        a: &App,
        letter: &Letter,
        subject: &str,
        body: String,
    ) -> Result<()> {
        if let Err(e) = a.mail.send(a, &letter.id, &self.email, subject, body).await {
            sqlx::query(
                "UPDATE email_challenges SET status='failed' WHERE id=? AND status='sending'",
            )
            .bind(&letter.id)
            .execute(&a.writer)
            .await?;
            return Err(e);
        }
        Ok(())
    }
    pub async fn ready(&self, c: &mut SqliteConnection, letter: &Letter) -> Result<Json<Value>> {
        sqlx::query("UPDATE email_challenges SET status='used' WHERE email=? AND purpose=? AND device_hash=? AND id<>? AND status='ready'")
            .bind(&self.email).bind(self.purpose).bind(&self.scope).bind(&letter.id).execute(&mut *c).await?;
        let changed=sqlx::query("UPDATE email_challenges SET status='ready' WHERE id=? AND status='sending' AND expires>?").bind(&letter.id).bind(now()).execute(c).await?.rows_affected();
        ensure(changed == 1, "验证请求已过期，请重新获取")?;
        Ok(self.reply(&letter.id, letter.created))
    }
    pub async fn verify(
        &self,
        c: &mut SqliteConnection,
        a: &App,
        u: &User,
        q: &Login,
    ) -> Result<bool> {
        verify(
            c,
            a,
            q,
            self.purpose,
            &self.email,
            &self.scope,
            Some((&u.id, self.generation)),
        )
        .await
    }
    pub async fn authorize(
        &self,
        c: &mut SqliteConnection,
        a: &App,
        u: &User,
        mail: &Login,
        code: &str,
    ) -> Result<Option<Error>> {
        if !authenticator::mail_first(
            c,
            a,
            mail,
            self.purpose,
            &self.email,
            &self.scope,
            Some((&u.id, self.generation)),
        )
        .await?
        {
            return Ok(Some(bad("邮箱验证码无效、已过期或与原操作不符")));
        }
        if let Some(error) = authenticator::check(c, a, &u.id, code).await? {
            return Ok(Some(error));
        }
        ensure(
            self.verify(c, a, u, mail).await?,
            "邮箱验证已失效，请重新核对",
        )?;
        Ok(None)
    }
}
