use crate::{auth, core::*, margin};
use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

pub mod audit;

const TABLE: &str =
    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='order_limit_versions')";
const USED: &str = "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='order_limit_admitted_commands') OR EXISTS(SELECT 1 FROM commands WHERE json_type(result,'$.orderCapacity')='object' OR json_type(result,'$.orderLimitRule')='object')";
const USAGE: &str = "SELECT COALESCE(SUM(orders),0) n,COALESCE(SUM(algo),0) a,COALESCE(SUM(lists),0) l FROM order_limit_components WHERE owner=? AND wallet=? AND symbol=?";

pub async fn before_legacy_rebuild(c: &mut SqliteConnection) -> Result<()> {
    let affected:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='view' AND name='order_limit_protection')
        AND NOT EXISTS(SELECT 1 FROM pragma_table_info('exit_plans') WHERE name='strategy')")
        .fetch_one(&mut *c).await?;
    if affected {
        // Derived objects are recreated after the lot and authorization tables in
        // this same writer transaction. Preserve published rules and command proofs.
        sqlx::raw_sql("DROP TRIGGER IF EXISTS order_limit_legacy_commit; DROP VIEW IF EXISTS order_limit_targets;
             DROP VIEW IF EXISTS order_limit_components; DROP VIEW IF EXISTS order_limit_protection;")
             .execute(c).await?;
    }
    Ok(())
}

pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    if !sqlx::query_scalar::<_, bool>(TABLE)
        .fetch_one(&mut *c)
        .await?
    {
        ensure(
            !sqlx::query_scalar::<_, bool>(USED)
                .fetch_one(&mut *c)
                .await?,
            "委托限额历史不完整，请核对备份",
        )?;
    }
    let old:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='order_limit_components' AND instr(sql,'p.take_trigger IS NOT NULL')>0)").fetch_one(&mut *c).await?;
    if old {
        sqlx::query("DROP VIEW order_limit_components")
            .execute(&mut *c)
            .await?;
    }
    sqlx::raw_sql(include_str!("../order_limits.sql"))
        .execute(c)
        .await?;
    Ok(())
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Counts {
    orders: i64,
    algo: i64,
    lists: i64,
}
impl Counts {
    fn available(self, used: Self) -> Self {
        Self {
            orders: (self.orders - used.orders).max(0),
            algo: (self.algo - used.algo).max(0),
            lists: (self.lists - used.lists).max(0),
        }
    }
    fn positive_change(self, old: Self) -> Self {
        self.available(old)
    }
    fn check(self, used: Self, addition: Self) -> Result<()> {
        for (name, limit, before, delta) in [
            ("活动委托", self.orders, used.orders, addition.orders),
            ("条件委托", self.algo, used.algo, addition.algo),
            ("组合委托", self.lists, used.lists, addition.lists),
        ] {
            if delta > 0 && before.saturating_add(delta) > limit {
                return Err(bad(&format!(
                    "本交易对{name}名额不足，已用 {before}，本次需新增 {delta}，上限 {limit}"
                )));
            }
        }
        Ok(())
    }
}
fn canonical_wallet(wallet: &str, symbol: &str) -> Result<&'static str> {
    ensure(BASES.contains(&symbol), "交易对无效")?;
    if wallet == "futures" {
        Ok("futures")
    } else {
        margin::Market::spot_wallet(symbol, wallet)
    }
}
fn scope(wallet: &str, symbol: &str) -> Result<&'static str> {
    Ok(match canonical_wallet(wallet, symbol)? {
        "spot" => "spot",
        "futures" => "futures",
        _ => "margin",
    })
}
fn compare_revision(value: &Value, current: i64) -> Result<()> {
    let v = value
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 19
                && (*s == "0" || !s.starts_with('0'))
                && s.bytes().all(|b| b.is_ascii_digit())
        })
        .ok_or_else(|| bad("委托限额版本无效"))?;
    if v != current.to_string() {
        return Err(Error(
            StatusCode::CONFLICT,
            "委托限额已更新，请重新核对".into(),
        ));
    }
    Ok(())
}
#[derive(Clone, Copy)]
pub struct Rule {
    revision: i64,
    max: Counts,
}
impl Rule {
    fn read(r: &SqliteRow) -> Self {
        Self {
            revision: r.get("revision"),
            max: Counts {
                orders: r.get("max_orders"),
                algo: r.get("max_algo"),
                lists: r.get("max_lists"),
            },
        }
    }
    pub fn json(self, scope: &str, symbol: &str) -> Value {
        json!({"scope":scope,"symbol":symbol,"revision":self.revision.to_string(),"maximum":self.max})
    }
}
pub async fn current(c: &mut SqliteConnection, market: &str, symbol: &str) -> Result<Rule> {
    let r=sqlx::query("SELECT revision,max_orders,max_algo,max_lists FROM order_limit_rules WHERE scope=? AND symbol=?")
        .bind(market).bind(symbol).fetch_optional(c).await?.ok_or_else(||bad("委托限额市场无效"))?;
    Ok(Rule::read(&r))
}
async fn usage(
    c: &mut SqliteConnection,
    owner: &str,
    wallet: &str,
    symbol: &str,
) -> Result<Counts> {
    let (orders, algo, lists) = sqlx::query_as(USAGE)
        .bind(owner)
        .bind(wallet)
        .bind(symbol)
        .fetch_one(c)
        .await?;
    Ok(Counts {
        orders,
        algo,
        lists,
    })
}

pub(crate) async fn batch(
    c: &mut SqliteConnection,
    uid: &str,
    wallet: &str,
    symbol: &str,
    n: i64,
) -> Result<Value> {
    let market = scope(wallet, symbol)?;
    let rule = current(c, market, symbol).await?;
    let before = usage(c, uid, wallet, symbol).await?;
    rule.max.check(
        before,
        Counts {
            orders: n,
            ..Default::default()
        },
    )?;
    Ok(json!({"rule":rule.json(market,symbol),"available":rule.max.available(before).orders}))
}

pub struct Admission<'a> {
    owner: &'a str,
    wallet: &'a str,
    symbol: &'a str,
    market: &'static str,
    kind: &'a str,
    rule: Rule,
    before: Counts,
    requested: Option<Counts>,
    immediate_close: bool,
}
impl<'a> Admission<'a> {
    pub async fn prepare(
        c: &mut SqliteConnection,
        u: &'a User,
        body: &'a Value,
        kind: &'a str,
    ) -> Result<Option<Self>> {
        if !matches!(
            kind,
            "order"
                | "spot_order_list"
                | "perp_entry_order"
                | "perp_conditional"
                | "spot_condition"
                | "position_exit"
        ) {
            return Ok(None);
        }
        u.active()?;
        let symbol = base(body)?;
        let perp = match kind {
            "order" | "spot_order_list" | "perp_entry_order" => {
                let venue = choice(body, "venue", &["spot", "perp"])?;
                ensure(
                    kind != "spot_order_list" || venue == "spot",
                    "组合委托须使用现货或逐仓账户",
                )?;
                ensure(
                    kind != "perp_entry_order" || venue == "perp",
                    "合约开仓保护须使用合约账户",
                )?;
                venue == "perp"
            }
            "position_exit" | "perp_conditional" => true,
            _ => false,
        };
        let wallet = if perp {
            "futures"
        } else {
            body["wallet"].as_str().unwrap_or("spot").trim()
        };
        let wallet = canonical_wallet(wallet, symbol)?;
        let market = scope(wallet, symbol)?;
        let rule = current(c, market, symbol).await?;
        if let Some(rev) = body.get("orderLimitRevision") {
            compare_revision(rev, rule.revision)?;
        }
        let before = usage(c, &u.id, wallet, symbol).await?;
        let immediate_close = if perp && kind == "order" && body["intent"] == "close" {
            use crate::order_policy::Policy;
            let order_type = choice(body, "type", &["market", "limit", "limit_maker"])?;
            matches!(
                Policy::read("perp", order_type, body)?,
                Policy::Immediate | Policy::Full
            )
        } else {
            false
        };
        // Placement of a stop/target can atomically replace an existing plan, including an
        // inherited position leg. Derive its net growth from the financial rows after replacement.
        let requested = match kind {
            "spot_condition" | "position_exit" => None,
            "perp_conditional" => Some(Counts {
                orders: 1,
                algo: 1,
                lists: 0,
            }),
            "spot_order_list" | "perp_entry_order" => {
                let spot = kind == "spot_order_list";
                let legs = &body[if spot { "followUp" } else { "entryExit" }];
                let take = !legs["takeProfit"].is_null();
                let stop = !legs["stopLoss"].is_null();
                Some(Counts {
                    orders: 1 + i64::from(take) + i64::from(stop),
                    algo: i64::from(
                        take && (!spot
                            || legs["takeProfit"]["execution"].as_str().map(str::trim)
                                != Some("maker")),
                    ) + i64::from(stop),
                    lists: i64::from(spot),
                })
            }
            _ => Some(Counts {
                orders: i64::from(!immediate_close),
                ..Counts::default()
            }),
        };
        if let Some(add) = requested {
            rule.max.check(before, add)?;
        }
        Ok(Some(Self {
            owner: &u.id,
            wallet,
            symbol,
            market,
            kind,
            rule,
            before,
            requested,
            immediate_close,
        }))
    }
    pub async fn finish(self, c: &mut SqliteConnection, out: &mut Value) -> Result<()> {
        let added = if let Some(add) = self.requested {
            add
        } else {
            let after = usage(c, self.owner, self.wallet, self.symbol).await?;
            let add = after.positive_change(self.before);
            self.rule.max.check(self.before, add)?;
            add
        };
        out["orderCapacity"] = json!({"wallet":self.wallet,"symbol":self.symbol,"scope":self.market,"kind":self.kind,
            "revision":self.rule.revision.to_string(),"maximum":self.rule.max,"usedBefore":self.before,"additional":added,"immediateClose":self.immediate_close});
        Ok(())
    }
}

pub async fn receipt(c: &mut SqliteConnection, owner: &str, id: &str) -> Result<Option<Value>> {
    let raw: Option<String> =
        sqlx::query_scalar("SELECT proof FROM order_limit_receipts WHERE owner=? AND id=?")
            .bind(owner)
            .bind(id)
            .fetch_optional(c)
            .await?;
    raw.map(|v| serde_json::from_str(&v).map_err(|_| bad("委托名额回执损坏")))
        .transpose()
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Page {
    wallet: String,
    symbol: String,
    id: Option<String>,
}
pub async fn personal(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<Page>,
) -> Result<Json<Value>> {
    let wallet = canonical_wallet(&q.wallet, &q.symbol)?;
    let market = scope(wallet, &q.symbol)?;
    let mut tx = app.db.begin().await?;
    let u = auth::user(&mut tx, &h).await?;
    ensure(u.role == "customer", "请使用顾客账户查看本人的委托名额")?;
    let rule = current(&mut tx, market, &q.symbol).await?;
    let used = usage(&mut tx, &u.id, wallet, &q.symbol).await?;
    let mut out = json!({"owner":u.id,"wallet":wallet,"symbol":q.symbol,"rule":rule.json(market,&q.symbol),
            "used":used,"available":rule.max.available(used),"atMs":now_ms()});
    if let Some(id) = q.id {
        ensure(!id.is_empty() && id.len() <= 64, "委托编号无效")?;
        out["receipt"] = receipt(&mut tx, &u.id, &id)
            .await?
            .filter(|v| v["wallet"] == wallet && v["symbol"] == q.symbol)
            .ok_or_else(|| Error(StatusCode::NOT_FOUND, "没有可查询的委托名额回执".into()))?;
        out["id"] = json!(id);
    }
    tx.commit().await?;
    Ok(Json(out))
}
pub async fn publish(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    u.admin()?;
    let market = choice(v, "scope", &["spot", "margin", "futures"])?;
    let symbol = base(v)?;
    let old = current(c, market, symbol).await?;
    compare_revision(&v["expectedRevision"], old.revision)?;
    let max: Counts =
        serde_json::from_value(v["maximum"].clone()).map_err(|_| bad("委托上限须使用整数"))?;
    ensure(
        (1..=100000).contains(&max.orders)
            && (0..=max.orders).contains(&max.algo)
            && (0..=max.orders).contains(&max.lists)
            && (market != "futures" || max.lists == 0),
        "总委托上限为 1 至 100000，条件与组合上限不能超过总数",
    )?;
    ensure(max != old.max, "委托限额没有变化")?;
    let reason = text(v, "reason", 200)?.trim();
    ensure(
        !reason.is_empty() && !reason.chars().any(char::is_control),
        "请填写调整原因",
    )?;
    let seq=sqlx::query("INSERT INTO order_limit_versions(scope,symbol,max_orders,max_algo,max_lists,previous,actor,reason,at_ms) VALUES(?,?,?,?,?,?,?,?,?)")
        .bind(market).bind(symbol).bind(max.orders).bind(max.algo).bind(max.lists).bind((old.revision>0).then_some(old.revision))
        .bind(&u.id).bind(reason).bind(now_ms()).execute(c).await?.last_insert_rowid();
    Ok(json!({"orderLimitRule":Rule{revision:seq,max}.json(market,symbol)}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Desk {
    scope: String,
    symbol: String,
    before: Option<i64>,
    limit: Option<usize>,
    owner: Option<String>,
}
pub async fn desk(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<Desk>,
) -> Result<Json<Value>> {
    let mut tx = app.db.begin().await?;
    auth::user(&mut tx, &h).await?.admin()?;
    let rule = current(&mut tx, &q.scope, &q.symbol).await?;
    let n = q.limit.unwrap_or(20);
    ensure((1..=100).contains(&n), "每页最多 100 条规则")?;
    let wallet = if q.scope == "margin" {
        format!("margin:{}", q.symbol)
    } else {
        q.scope.clone()
    };
    let boundary = q.before.unwrap_or(i64::MAX);
    if q.before.is_some() {
        let exists:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM order_limit_versions WHERE scope=? AND symbol=? AND seq=?)")
            .bind(&q.scope).bind(&q.symbol).bind(boundary).fetch_one(&mut *tx).await?;
        ensure(exists, "委托限额翻页位置无效")?;
    }
    let rows=sqlx::query("SELECT seq revision,max_orders,max_algo,max_lists,previous,actor,reason,at_ms FROM order_limit_versions WHERE scope=? AND symbol=? AND seq<? ORDER BY seq DESC LIMIT ?")
        .bind(&q.scope).bind(&q.symbol).bind(boundary).bind((n+1) as i64).fetch_all(&mut *tx).await?;
    let history:Vec<_>=rows.iter().take(n).map(|r|json!({"revision":r.get::<i64,_>("revision").to_string(),"previous":r.get::<Option<i64>,_>("previous").unwrap_or_default().to_string(),
        "maximum":Rule::read(r).max,"actor":r.get::<&str,_>("actor"),"reason":r.get::<&str,_>("reason"),"atMs":r.get::<i64,_>("at_ms")})).collect();
    let next = (rows.len() > n).then(|| rows[n - 1].get::<i64, _>("revision").to_string());
    let mut out =
        json!({"rule":rule.json(&q.scope,&q.symbol),"history":history,"next":next,"wallet":wallet});
    if let Some(owner) = q.owner {
        let nick: Option<String> =
            sqlx::query_scalar("SELECT nick FROM users WHERE id=? AND role='customer'")
                .bind(&owner)
                .fetch_optional(&mut *tx)
                .await?;
        let nick = nick.ok_or_else(|| Error(StatusCode::NOT_FOUND, "未找到顾客账户".into()))?;
        let used = usage(&mut tx, &owner, &wallet, &q.symbol).await?;
        out["account"] =
            json!({"id":owner,"nick":nick,"used":used,"available":rule.max.available(used)});
    }
    tx.commit().await?;
    Ok(Json(out))
}
