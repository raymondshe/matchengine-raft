// A conditional group holds its maximum outgoing amount once. Moving that hold
// between OCO legs preserves the original loan and never opens a second loan.
use crate::{core::*, margin, margin_orders};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
pub mod audit;

const TABLES: &str = "SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN('spot_margin_plans','spot_margin_legs','spot_margin_events','spot_margin_adjustments','spot_list_margin_terms','spot_margin_allocations')";
async fn historical_evidence(c: &mut SqliteConnection) -> Result<bool> {
    let (triggers,events,commands):(bool,bool,bool)=sqlx::query_as("SELECT
        EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger' AND name IN('spot_margin_leg_history','spot_margin_end_reserve')),
        EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='margin_loan_events'),
        EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='commands')").fetch_one(&mut *c).await?;
    if triggers
        || events
            && sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM margin_loan_events WHERE source='condition')",
            )
            .fetch_one(&mut *c)
            .await?
    {
        return Ok(true);
    }
    Ok(commands && sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM commands WHERE json_type(result,'$.marginCredit.plan')='text' OR json_type(result,'$.followUp.pendingMargin')='object')").fetch_one(c).await?)
}

pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    let tables: i64 = sqlx::query_scalar(TABLES).fetch_one(&mut *c).await?;
    ensure(tables == 0 || tables == 6, "逐仓条件借还记录不完整")?;
    if tables == 0 {
        ensure(!historical_evidence(c).await?, "原有逐仓条件借还记录缺失")?;
    }
    sqlx::raw_sql(include_str!("../../spot_margin_conditions.sql"))
        .execute(c)
        .await?;
    Ok(())
}

pub struct Reserve {
    pub total: i64,
    pub standby: i64,
}

#[derive(Clone)]
pub struct Terms {
    pub effect: String,
    pub repay_cancel: bool,
    pub cap: Option<i64>,
}
impl Terms {
    pub fn read(v: &Value, wallet: &str) -> Result<Option<Self>> {
        let (effect, repay_cancel) = margin_orders::options(v, wallet)?;
        let cap = margin_orders::borrow_cap(v, effect)?;
        Ok((effect != margin_orders::NONE).then(|| Self {
            effect: effect.into(),
            repay_cancel,
            cap,
        }))
    }
    pub fn from_row(r: &SqliteRow) -> Option<Self> {
        Some(Self {
            effect: r.get::<Option<String>, _>("credit_effect")?,
            repay_cancel: r.get("credit_cancel"),
            cap: r.get("credit_cap"),
        })
    }
    pub fn apply(&self, v: &mut Value) {
        v["sideEffectType"] = json!(self.effect);
        if margin_orders::borrowing(&self.effect) {
            v["autoRepayAtCancel"] = json!(self.repay_cancel);
            if let Some(n) = self.cap {
                v["maxBorrow"] = json!(fmt(n));
            }
        }
    }
    pub fn json(&self) -> Value {
        let mut v = json!({});
        self.apply(&mut v);
        v
    }
    pub async fn prepare(
        &self,
        c: &mut SqliteConnection,
        uid: &str,
        market: margin::Market,
        coin: &str,
        plan: &str,
        reserve: Reserve,
        mark: i64,
    ) -> Result<i64> {
        let deficit = (reserve.total - balance(c, uid, market.wallet, coin).await?.0).max(0);
        ensure(
            deficit == 0 || margin_orders::borrowing(&self.effect),
            "逐仓可用余额不足",
        )?;
        ensure(
            self.cap.is_none_or(|cap| deficit <= cap),
            "整组条件单所需借款超过已确认上限",
        )?;
        let loan = if deficit > 0 {
            Some(
                margin::borrow(
                    c,
                    uid,
                    market,
                    coin,
                    deficit,
                    mark,
                    margin::Cause {
                        source: "condition",
                        order: None,
                    },
                )
                .await?,
            )
        } else {
            None
        };
        let standby = deficit.min(reserve.standby);
        sqlx::query("INSERT INTO spot_margin_plans(plan,effect,repay_cancel,borrow_cap,initial_hold,borrowed,loan,extra_credit) VALUES(?,?,?,?,?,?,?,?)")
            .bind(plan).bind(&self.effect).bind(self.repay_cancel).bind(self.cap).bind(reserve.total).bind(deficit).bind(loan.as_deref()).bind(standby).execute(&mut *c).await?;
        if let Some(reference) = loan {
            sqlx::query("INSERT INTO spot_margin_events(event,plan) SELECT seq,? FROM margin_loan_events WHERE reference=?").bind(plan).bind(reference).execute(c).await?;
        }
        Ok(deficit - standby)
    }
}
pub async fn link(c: &mut SqliteConnection, plan: &str, order: &str, borrowed: i64) -> Result<()> {
    sqlx::query("INSERT INTO spot_margin_legs(order_id,plan,credit) VALUES(?,?,?)")
        .bind(order)
        .bind(plan)
        .bind(borrowed)
        .execute(c)
        .await?;
    Ok(())
}
pub async fn take_for_child(c: &mut SqliteConnection, plan: &str) -> Result<i64> {
    let n: i64 = sqlx::query_scalar("SELECT extra_credit FROM spot_margin_plans WHERE plan=?")
        .bind(plan)
        .fetch_one(&mut *c)
        .await?;
    if n > 0 {
        sqlx::query("UPDATE spot_margin_plans SET extra_credit=0 WHERE plan=?")
            .bind(plan)
            .execute(c)
            .await?;
    }
    Ok(n)
}
pub async fn move_to_standby(c: &mut SqliteConnection, plan: &str, credit: i64) -> Result<()> {
    if credit > 0 {
        let n =
            sqlx::query("UPDATE spot_margin_plans SET extra_credit=extra_credit+? WHERE plan=?")
                .bind(credit)
                .bind(plan)
                .execute(c)
                .await?;
        ensure(n.rows_affected() == 1, "OCO 冻结借款归属缺失")?;
    }
    Ok(())
}
pub struct Released<'a> {
    pub plan: &'a str,
    pub owner: &'a str,
    pub coin: &'a str,
    pub kept: i64,
    pub book: i64,
    pub source: &'a str,
    pub adjustment: Option<(&'a str, &'a str)>,
}
pub async fn release(c: &mut SqliteConnection, r: Released<'_>) -> Result<()> {
    let Some((old, enabled)) = sqlx::query_as::<_, (i64, bool)>(
        "SELECT extra_credit,repay_cancel FROM spot_margin_plans WHERE plan=?",
    )
    .bind(r.plan)
    .fetch_optional(&mut *c)
    .await?
    else {
        return Ok(());
    };
    let kept = old.min(r.kept);
    if old != kept {
        sqlx::query("UPDATE spot_margin_plans SET extra_credit=? WHERE plan=?")
            .bind(kept)
            .bind(r.plan)
            .execute(&mut *c)
            .await?;
    }
    let freed = old - kept + r.book;
    let (paid, receipt) = if enabled && freed > 0 {
        margin::repay_condition(
            c,
            r.owner,
            r.coin,
            freed,
            margin::Cause {
                source: r.source,
                order: None,
            },
            r.plan,
        )
        .await?
    } else {
        (0, None)
    };
    if let Some((kind, reference)) = r.adjustment {
        sqlx::query("INSERT INTO spot_margin_adjustments(reference,plan,kind,credit,repaid,repayment) VALUES(?,?,?,?,?,?)")
            .bind(reference).bind(r.plan).bind(kind).bind(freed).bind(paid).bind(receipt).execute(c).await?;
    }
    Ok(())
}
pub fn summary(r: &SqliteRow) -> Option<Value> {
    let t = Terms::from_row(r)?;
    let mut v = t.json();
    v["plan"] = json!(r.get::<&str, _>("id"));
    v["asset"] = json!(super::collateral(r.get("side"), r.get("symbol")));
    v["initialReserve"] = json!(fmt(r.get("credit_hold")));
    v["borrowed"] = json!(fmt(r.get("credit_borrowed")));
    v["borrowReference"] = json!(r.get::<Option<&str>, _>("credit_loan"));
    v["openPrincipal"] = json!(fmt(r.get::<Option<i64>, _>("credit_open").unwrap_or(0)));
    v["borrowReserve"] = json!(fmt(
        r.get::<i64, _>("extra_credit") + r.get::<Option<i64>, _>("order_credit").unwrap_or(0)
    ));
    Some(v)
}

pub async fn order_receipt(
    c: &mut SqliteConnection,
    uid: &str,
    order: &str,
    include_open: bool,
) -> Result<Option<Value>> {
    let r=sqlx::query("SELECT l.plan,l.credit,g.effect,g.borrowed,p.side,p.symbol,COALESCE(e.open_principal,0) principal
        FROM spot_margin_legs l JOIN spot_margin_plans g ON g.plan=l.plan JOIN spot_plans p ON p.id=g.plan
        LEFT JOIN margin_loan_events e ON e.reference=g.loan WHERE l.order_id=? AND p.uid=?")
        .bind(order).bind(uid).fetch_optional(c).await?;
    Ok(r.map(|leg|{
        let mut facts=json!({"id":leg.get::<&str,_>("plan"),"asset":super::collateral(leg.get("side"),leg.get("symbol")),
            "sideEffectType":leg.get::<&str,_>("effect"),"legBorrowReserveAtPlacement":fmt(leg.get("credit")),"borrowed":fmt(leg.get("borrowed"))});
        if include_open {facts["openPrincipal"]=json!(fmt(leg.get("principal")));}
        facts
    }))
}
