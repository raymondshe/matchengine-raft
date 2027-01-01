//! One authorised batch of isolated repayments using the selected account
//! balances. No order placement, collateral withdrawals or currency conversion.
use super::*;
use crate::{auth, native_deposits};
use ring::hmac;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
mod evidence;
mod pages;
pub use evidence::{install, ledger};
pub use pages::{history, resolve, support_card};
type Reply = Result<Json<Value>>;
const TTL: i64 = 60_000;
const KIND: &str = "wallet_repay";
const OUT: &str = "多账户还款划出";
const IN: &str = "多账户还款划入";

#[derive(Deserialize, Serialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
struct Spec {
    sources: Vec<String>,
    items: Vec<Selection>,
}
#[derive(Deserialize, Serialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
struct Selection {
    symbol: String,
    asset: String,
    amount: String,
}
impl Spec {
    fn check(&self) -> Result<()> {
        let mut keys = BTreeSet::new();
        ensure(
            (1..=8).contains(&self.items.len()),
            "请选择 1 至 8 笔逐仓负债",
        )?;
        ensure(
            (1..=3).contains(&self.sources.len())
                && self
                    .sources
                    .iter()
                    .all(|w| matches!(w.as_str(), "margin" | "funding" | "spot"))
                && self.sources.iter().collect::<BTreeSet<_>>().len() == self.sources.len(),
            "请选择还款账户并核对顺序",
        )?;
        for s in &self.items {
            let m = Market::get(&s.symbol)?;
            ensure(
                m.coins().contains(&s.asset.as_str()) && keys.insert((&s.symbol, &s.asset)),
                "币种与逐仓不符或重复选择",
            )?;
            if !matches!(s.amount.as_str(), "all" | "interest") {
                ensure(
                    s.amount.len() <= 19 && fmt(fixed(&s.amount)?) == s.amount,
                    "还款金额请使用标准小数",
                )?;
            }
        }
        Ok(())
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Debt {
    seq: i64,
    loan: Loan,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Basis {
    debts: Vec<Debt>,
    free: BTreeMap<String, i64>,
}
fn pocket(w: &str, a: &str) -> String {
    format!("{w}/{a}")
}
fn wallet_for(s: &str, m: Market) -> &str {
    if s == "margin" { m.wallet } else { s }
}
impl Basis {
    async fn read(c: &mut SqliteConnection, owner: &str, spec: &Spec) -> Result<Self> {
        spec.check()?;
        let mut b = Self {
            debts: vec![],
            free: BTreeMap::new(),
        };
        let mut checked = BTreeSet::new();
        for s in &spec.items {
            let m = Market::get(&s.symbol)?;
            if checked.insert(&s.asset) {
                native_deposits::asset_available(c, &s.asset).await?;
            }
            let r=sqlx::query("SELECT l.*,e.seq,e.principal_after,e.interest_after FROM loans l JOIN margin_loan_events e
       ON e.uid=l.uid AND e.symbol=l.symbol AND e.asset=l.asset
       WHERE l.uid=? AND l.symbol=? AND l.asset=? AND (l.principal>0 OR l.interest>0) ORDER BY e.seq DESC LIMIT 1")
       .bind(owner).bind(&s.symbol).bind(&s.asset).fetch_optional(&mut *c).await?.ok_or_else(||bad("负债已还清或发生变化，请刷新"))?;
            let loan = Loan {
                principal: r.get("principal"),
                interest: r.get("interest"),
                updated: r.get("updated"),
                carry: r.get("carry"),
            };
            ensure(
                loan.principal == r.get::<i64, _>("principal_after")
                    && loan.interest == r.get::<i64, _>("interest_after"),
                "逐仓借贷流水不符，请联系平台",
            )?;
            b.debts.push(Debt {
                seq: r.get("seq"),
                loan,
            });
            for source in &spec.sources {
                let w = wallet_for(source, m);
                let key = pocket(w, &s.asset);
                if let std::collections::btree_map::Entry::Vacant(e) = b.free.entry(key) {
                    e.insert(balance(c, owner, w, &s.asset).await?.0);
                }
            }
        }
        Ok(b)
    }
}
#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Draw {
    wallet: String,
    free: String,
    amount: String,
    limit: String,
}
#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RowPlan {
    symbol: String,
    asset: String,
    principal: String,
    interest: String,
    interest_cap: String,
    amount: String,
    limit: String,
    shortfall: String,
    draws: Vec<Draw>,
}
#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Terms {
    id: String,
    owner: String,
    quoted_ms: i64,
    expires_ms: i64,
    revision: String,
    spec: Spec,
    rows: Vec<RowPlan>,
    covered: bool,
}
impl Terms {
    fn seal(&self, a: &App, h: &HeaderMap) -> Result<Vec<u8>> {
        serde_json::to_vec(&("wallet-repay/1", a.environment(), auth::secret(h)?, self))
            .map_err(|_| bad("无法验证还款参数"))
    }
    fn plan(id: String, owner: String, quoted_ms: i64, spec: Spec, b: &Basis) -> Result<Self> {
        spec.check()?;
        let expires_ms = quoted_ms
            .checked_add(TTL)
            .ok_or_else(|| bad("还款时间异常"))?;
        ensure(
            quoted_ms > 0 && b.debts.len() == spec.items.len(),
            "负债选项不符",
        )?;
        let mut rows = vec![];
        let mut remaining = b.free.clone();
        let mut pockets = BTreeSet::new();
        for (s, debt) in spec.items.iter().zip(&b.debts) {
            let m = Market::get(&s.symbol)?;
            let raw = &debt.loan;
            ensure(
                debt.seq > 0
                    && raw.updated > 0
                    && raw.updated <= quoted_ms / 1000
                    && raw.interest >= 0
                    && raw.principal >= 0
                    && (0..YEAR as i64).contains(&raw.carry),
                "请核对负债计息时间",
            )?;
            let loan = raw.clone().accrue(quoted_ms / 1000)?;
            let cap = loan.clone().accrue((expires_ms - 1) / 1000)?;
            let (amount, limit) = if s.amount == "interest" {
                ensure(loan.interest > 0, "当前没有可单独偿还的利息")?;
                (loan.interest, cap.interest)
            } else if s.amount == "all" {
                (loan.owed(), cap.owed())
            } else {
                let q = fixed(&s.amount)?;
                (q, q)
            };
            ensure(amount > 0 && amount <= loan.owed(), "还款数量超过当前本息")?;
            let mut draws = vec![];
            for source in &spec.sources {
                let w = wallet_for(source, m);
                let key = pocket(w, &s.asset);
                let free = *b.free.get(&key).ok_or_else(|| bad("缺少付款钱包"))?;
                ensure(free >= 0, "付款余额无效")?;
                pockets.insert(key);
                draws.push(Draw {
                    wallet: w.to_owned(),
                    free: fmt(free),
                    amount: fmt(0),
                    limit: fmt(0),
                });
            }
            rows.push(RowPlan {
                symbol: s.symbol.clone(),
                asset: s.asset.clone(),
                principal: fmt(loan.principal),
                interest: fmt(loan.interest),
                interest_cap: fmt(cap.interest),
                amount: fmt(amount),
                limit: fmt(limit),
                shortfall: fmt(0),
                draws,
            });
        }
        ensure(pockets.len() == b.free.len(), "付款账户范围异常")?;
        // Cover each selected target before assigning any of the
        // shared balance to interest that may accrue during the confirmation window.
        for extra in [false, true] {
            for row in &mut rows {
                let n = decimal_atoms(&row.amount)?;
                let mut need = if extra {
                    decimal_atoms(&row.limit)? - n
                } else {
                    n
                };
                for draw in &mut row.draws {
                    let left = remaining
                        .get_mut(&pocket(&draw.wallet, &row.asset))
                        .ok_or_else(|| bad("还款账户异常"))?;
                    let used = need.min(*left);
                    *left -= used;
                    need -= used;
                    if !extra {
                        draw.amount = fmt(used);
                    }
                    draw.limit = fmt(decimal_atoms(&draw.limit)? + used);
                }
                row.shortfall = fmt(decimal_atoms(&row.shortfall)? + need);
            }
        }
        let covered = rows.iter().all(|r| r.shortfall == "0");
        let revision = digest(&serde_json::to_vec(b).map_err(|_| bad("还款快照无效"))?);
        Ok(Self {
            id,
            owner,
            quoted_ms,
            expires_ms,
            spec,
            revision,
            rows,
            covered,
        })
    }
}
pub async fn preview(State(a): State<App>, h: HeaderMap, Json(v): Json<Value>) -> Reply {
    let mut tx = a.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    u.active()?;
    ensure(u.role == "customer", "仅限顾客本人还款")?;
    auth::rate(&a, format!("wallet-repay-preview:{}", u.id), 40)?;
    let spec: Spec = serde_json::from_value(v).map_err(|_| bad("请检查还款选项"))?;
    let b = Basis::read(&mut tx, &u.id, &spec).await?;
    let terms = Terms::plan(id(), u.id, now_ms(), spec, &b)?;
    let stamp = if terms.covered {
        Some(hex::encode(
            hmac::sign(&a.market_cursor_key, &terms.seal(&a, &h)?).as_ref(),
        ))
    } else {
        None
    };
    Ok(Json(
        json!({"terms":terms,"stamp":stamp,"serverMs":now_ms()}),
    ))
}
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Part {
    wallet: String,
    amount: String,
    limit: String,
    debit: Option<String>,
    credit: Option<String>,
}
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Payment {
    symbol: String,
    asset: String,
    target: String,
    paid: String,
    limit: String,
    principal: String,
    interest: String,
    principal_after: String,
    interest_after: String,
    parts: Vec<Part>,
    repayment: String,
    movement: String,
}
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Receipt {
    id: String,
    owner: String,
    seq: String,
    at_ms: i64,
    quoted_ms: i64,
    sources: Vec<String>,
    items: Vec<Payment>,
    cleared: usize,
}
impl Payment {
    fn calculate(row: &RowPlan, s: &Selection, loan: &Loan) -> Result<Self> {
        let fee = loan.interest;
        let paid = if s.amount == "interest" {
            fee
        } else if s.amount == "all" {
            loan.owed()
        } else {
            fixed(&s.amount)?
        };
        let principal = paid.saturating_sub(fee).max(0);
        let mut extra = paid - decimal_atoms(&row.amount)?;
        ensure(
            extra >= 0 && paid <= decimal_atoms(&row.limit)? && paid <= loan.owed(),
            "本息发生变化，请重新试算",
        )?;
        let mut parts = vec![];
        for d in &row.draws {
            let base = decimal_atoms(&d.amount)?;
            let draw = extra.min(decimal_atoms(&d.limit)? - base);
            ensure(draw >= 0, "账户划入上限异常")?;
            extra -= draw;
            parts.push(Part {
                wallet: d.wallet.clone(),
                amount: fmt(base + draw),
                limit: d.limit.clone(),
                debit: None,
                credit: None,
            });
        }
        ensure(extra == 0 && row.shortfall == "0", "所选钱包合计不足")?;
        Ok(Self {
            symbol: s.symbol.clone(),
            asset: s.asset.clone(),
            target: s.amount.clone(),
            paid: fmt(paid),
            limit: row.limit.clone(),
            principal: fmt(principal),
            interest: fmt(paid.min(fee)),
            principal_after: fmt(loan.principal - principal),
            interest_after: fmt(fee - paid.min(fee)),
            parts,
            repayment: String::new(),
            movement: String::new(),
        })
    }
    fn clear(&self) -> bool {
        self.principal_after == "0" && self.interest_after == "0"
    }
}
impl Receipt {
    fn json(&self) -> Value {
        json!(self)
    }
}
pub async fn confirm(
    a: &App,
    c: &mut SqliteConnection,
    u: &User,
    h: &HeaderMap,
    v: &Value,
    nonce: &str,
) -> Result<Value> {
    u.active()?;
    ensure(u.role == "customer", "仅限顾客本人还款")?;
    let t: Terms = serde_json::from_value(v["terms"].clone()).map_err(|_| bad("请重新试算还款"))?;
    let stamp = text(v, "stamp", 64)?;
    ensure(
        t.owner == u.id
            && t.covered
            && v == &json!({"kind":KIND,"terms":t,"stamp":stamp})
            && hmac::verify(
                &a.market_cursor_key,
                &t.seal(a, h)?,
                &hex::decode(stamp).unwrap_or_default(),
            )
            .is_ok(),
        "试算与账户、会话或提交内容不符",
    )?;
    let b = Basis::read(c, &u.id, &t.spec).await?;
    ensure(
        Terms::plan(t.id.clone(), u.id.clone(), t.quoted_ms, t.spec.clone(), &b)? == t,
        "可用余额或负债已变化，请重新试算",
    )?;
    let at = now_ms();
    ensure((t.quoted_ms..t.expires_ms).contains(&at), "还款试算已过期")?;
    let seq: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(seq),0)+1 FROM margin_repay_batches")
        .fetch_one(&mut *c)
        .await?;
    let mut items = vec![];
    for ((row, s), debt) in t.rows.iter().zip(&t.spec.items).zip(&b.debts) {
        let market = Market::get(&s.symbol)?;
        let loan = debt.loan.clone().accrue(at / 1000)?;
        let mut p = Payment::calculate(row, s, &loan)?;
        for part in &mut p.parts {
            if part.wallet == market.wallet || part.amount == "0" {
                continue;
            }
            let n = decimal_atoms(&part.amount)?;
            part.debit = change_recorded(c, &u.id, &part.wallet, &s.asset, (-n, 0), &t.id, OUT)
                .await?
                .map(|i| i.to_string());
            part.credit = change_recorded(c, &u.id, market.wallet, &s.asset, (n, 0), &t.id, IN)
                .await?
                .map(|i| i.to_string());
        }
        let (paid, r) = apply_payment(
            c,
            &u.id,
            market,
            &s.asset,
            decimal_atoms(&p.paid)?,
            Cause {
                source: KIND,
                order: None,
            },
            None,
            loan,
        )
        .await?;
        ensure(fmt(paid) == p.paid, "还款未足额执行")?;
        p.repayment = r.ok_or_else(|| bad("缺少还款凭证"))?;
        let movement:i64=sqlx::query_scalar("SELECT seq FROM movements WHERE uid=? AND wallet=? AND asset=? AND ref=? AND reason='逐仓还款' ORDER BY seq DESC LIMIT 1")
        .bind(&u.id).bind(market.wallet).bind(&s.asset).bind(&p.repayment).fetch_one(&mut *c).await?;
        p.movement = movement.to_string();
        items.push(p);
    }
    let receipt = Receipt {
        id: t.id.clone(),
        owner: u.id.clone(),
        seq: seq.to_string(),
        at_ms: at,
        quoted_ms: t.quoted_ms,
        sources: t.spec.sources,
        cleared: items.iter().filter(|p| p.clear()).count(),
        items,
    };
    let out = receipt.json();
    sqlx::query("INSERT INTO margin_repay_batches(seq,id,uid,nonce,at_ms,size,intent,basis,receipt) VALUES(?,?,?,?,?,?,?,?,?)")
    .bind(seq).bind(&t.id).bind(&u.id).bind(nonce).bind(at).bind(receipt.items.len() as i64).bind(v.to_string()).bind(json!(b).to_string()).bind(out.to_string()).execute(&mut *c).await?;
    for (i, p) in receipt.items.iter().enumerate() {
        sqlx::query("INSERT INTO margin_repay_lines(batch,ordinal,symbol,asset,repayment) VALUES(?,?,?,?,?)").bind(&t.id)
      .bind(i as i64).bind(&p.symbol).bind(&p.asset).bind(&p.repayment).execute(&mut *c).await?;
    }
    audit(c, &u.id, KIND, &t.id, &receipt.items.len().to_string()).await?;
    Ok(out)
}
