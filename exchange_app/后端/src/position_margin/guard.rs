//! Explicit consent for an individual isolated futures lot. No automatic
//! transfer from a different wallet; ordinary liquidation remains the fallback.
use super::*;
mod engine;
mod evidence;
mod history;
pub use engine::{DUE, prepare, rescue, warn};
pub use evidence::{install, ledger};
pub use history::{history, read, settings, support_card, unread};
const MODES: [&str; 3] = ["off", "alert", "auto"];
const FRESH: i64 = 90_000;

fn edge(terms: Terms, long: bool) -> Option<i64> {
    let (lo, hi) = terms.warning_bounds();
    if long { lo } else { hi }
}
fn own(terms: Terms, long: bool, mark: i64) -> (i128, i128, i128) {
    let v = terms.at(mark);
    let equity = if long { v.long_equity } else { v.short_equity };
    (
        equity,
        v.maintenance,
        i128::from(terms.quantity) * i128::from(mark) / i128::from(SCALE) / 100,
    )
}
fn ratio(equity: i128, maintenance: i128) -> Value {
    if equity <= 0 {
        return Value::Null;
    }
    let basis = (maintenance * 10000 + equity - 1) / equity;
    json!(format!("{}.{:02}", basis / 100, basis % 100))
}
pub(crate) fn risk(terms: Terms, long: bool, mark: i64) -> Value {
    let (equity, maintenance, limit) = own(terms, long, mark);
    json!({"equity":fmt_wide(equity),"maintenance":fmt_wide(maintenance),"warningEquity":fmt_wide(limit),
        "ratioPercent":ratio(equity,maintenance),"level":if equity<=maintenance{"critical"}else if equity<=limit{"warning"}else{"normal"}})
}

async fn spent(c: &mut SqliteConnection, owner: &str, lot: &str) -> Result<i64> {
    Ok(sqlx::query_scalar("SELECT used+amount FROM perp_guard_events WHERE uid=? AND contract=? ORDER BY seq DESC LIMIT 1")
        .bind(owner).bind(lot).fetch_optional(c).await?.unwrap_or(0))
}
fn tag(app: &App, owner: &str, s: &Snapshot, prior: i64, used: i64, revoked: bool) -> String {
    // Authorization depends on the position and lifetime budget, not a rapidly
    // updating price. Recheck mark freshness and risk when the command commits.
    let terms = json!([
        "perp-guard-v1",
        owner,
        s.id,
        s.symbol,
        s.side(),
        s.terms.entry,
        s.terms.quantity,
        s.margin(),
        s.rule().leverage,
        s.latest,
        s.leverage_revision,
        prior,
        used,
        revoked
    ]);
    hex::encode(hmac::sign(&app.market_cursor_key, terms.to_string().as_bytes()).as_ref())
}
struct Current {
    s: Snapshot,
    mode: String,
    cap: i64,
    keep: i64,
    revision: i64,
    used: i64,
    revoked: bool,
    stamp: String,
}
impl Current {
    async fn load(app: &App, c: &mut SqliteConnection, u: &User, lot: &str) -> Result<Self> {
        ensure(
            u.role == "customer" && u.id != POOL,
            "此操作仅适用于本人的逐仓合约",
        )?;
        let s = Snapshot::load(c, u, lot).await?;
        let r=sqlx::query("SELECT seq,mode,cap,keep_free,revoked_ms FROM perp_guard_rules WHERE uid=? AND contract=? ORDER BY seq DESC LIMIT 1")
            .bind(&u.id).bind(lot).fetch_optional(&mut *c).await?;
        let used = spent(c, &u.id, lot).await?;
        let (revision, mode, cap, keep, revoked) = r
            .map(|r| {
                (
                    r.get("seq"),
                    r.get("mode"),
                    r.get("cap"),
                    r.get("keep_free"),
                    r.get::<Option<i64>, _>("revoked_ms").is_some(),
                )
            })
            .unwrap_or((0, "off".to_string(), 0, 0, false));
        let stamp = tag(app, &u.id, &s, revision, used, revoked);
        Ok(Self {
            s,
            mode,
            cap,
            keep,
            revision,
            used,
            revoked,
            stamp,
        })
    }
    fn describe(&self, uid: &str) -> Value {
        let s = &self.s;
        let mut out = s.describe();
        let risk = s
            .mark
            .filter(|(p, t)| *p > 0 && trade::fresh_mark(*t))
            .map(|(p, _)| risk(s.terms, s.long, p));
        out["owner"] = json!(uid);
        out["risk"] = json!(risk);
        out["warningPrice"] = json!(edge(s.terms, s.long).map(fmt));
        out["policy"] = json!({"revision":self.revision.to_string(),"mode":if self.revoked{"off"}else{&self.mode},
            "cap":fmt(if self.revoked{0}else{self.cap}),"keepFree":fmt(if self.revoked{0}else{self.keep}),
            "spent":fmt(self.used),"remaining":fmt(if self.revoked{0}else{(self.cap-self.used).max(0)}),
            "revoked":self.revoked,"stamp":self.stamp});
        out
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lookup {
    contract: String,
}
pub async fn quote(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<Lookup>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    let current = Current::load(&app, &mut tx, &u, &q.contract).await?;
    Ok(Json(current.describe(&u.id)))
}
pub async fn configure(
    app: &App,
    c: &mut SqliteConnection,
    u: &User,
    v: &Value,
    nonce: &str,
) -> Result<Value> {
    ensure(
        v.as_object().is_some_and(|m| {
            m.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "kind" | "contract" | "mode" | "cap" | "keepFree" | "stamp"
                )
            })
        }),
        "合约保护设置包含未知字段",
    )?;
    u.active()?;
    let current = Current::load(app, c, u, text(v, "contract", 64)?).await?;
    let s = &current.s;
    ensure(
        text(v, "stamp", 64)? == current.stamp,
        "仓位、保护设置或已用额度发生变化，请重新确认",
    )?;
    let mode = choice(v, "mode", &MODES)?;
    let cap = nonnegative_fixed(text(v, "cap", 32)?)?;
    let keep = nonnegative_fixed(text(v, "keepFree", 32)?)?;
    if mode == "auto" {
        ensure(
            s.rule().leverage.is_some(),
            "未记录杠杆倍数的仓位只能设置提醒",
        )?;
        ensure(cap > current.used, "累计上限必须大于本仓已自动追加的金额")?;
    } else {
        ensure(cap == 0 && keep == 0, "关闭追加时不应设置额度")?;
    }
    ensure(
        if current.revoked {
            mode != "off"
        } else {
            mode != current.mode || cap != current.cap || keep != current.keep
        },
        "保护设置未变化",
    )?;
    let created = now_ms();
    if mode != "off" {
        if let Some(reason) = s.blocker() {
            return Err(bad(reason));
        }
        ensure(
            s.mark
                .is_some_and(|(_, at)| (0..=FRESH).contains(&(created - at))),
            "请等待新的标记价",
        )?;
    }
    let reference = id();
    let seq=sqlx::query("INSERT INTO perp_guard_rules(id,uid,contract,symbol,side,mode,cap,keep_free,used,previous,quantity,margin,leverage,entry,mark,observed_ms,created_ms,nonce)
        VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)").bind(&reference).bind(&u.id).bind(&s.id).bind(&s.symbol).bind(s.side())
        .bind(mode).bind(cap).bind(keep).bind(current.used).bind(current.revision).bind(s.terms.quantity)
        .bind(s.margin()).bind(s.rule().leverage).bind(s.terms.entry).bind(s.mark.map(|m|m.0)).bind(s.mark.map(|m|m.1))
        .bind(created).bind(nonce).execute(&mut *c).await?.last_insert_rowid();
    sqlx::query("DELETE FROM perp_guard_watch WHERE uid=? AND contract=?")
        .bind(&u.id)
        .bind(&s.id)
        .execute(&mut *c)
        .await?;
    if mode != "off" {
        sqlx::query(
            "INSERT INTO perp_guard_watch(uid,contract,rule,symbol,side,edge) VALUES(?,?,?,?,?,?)",
        )
        .bind(&u.id)
        .bind(&s.id)
        .bind(seq)
        .bind(&s.symbol)
        .bind(s.side())
        .bind(edge(s.terms, s.long))
        .execute(&mut *c)
        .await?;
    }
    audit(c, &u.id, "position_guard", &reference, &s.id).await?;
    Ok(
        json!({"id":reference,"owner":u.id,"contract":s.id,"revision":seq.to_string(),"mode":mode,
        "cap":fmt(cap),"keepFree":fmt(keep),"spent":fmt(current.used),"createdMs":created}),
    )
}
