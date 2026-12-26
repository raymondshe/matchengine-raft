use super::*;
use futures_util::TryStreamExt;
use sqlx::{Connection, sqlite::SqliteConnectOptions};
use std::path::Path;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Receipt {
    scope: String,
    symbol: String,
    wallet: String,
    kind: String,
    revision: String,
    maximum: Counts,
    used_before: Counts,
    additional: Counts,
    immediate_close: bool,
}
impl Receipt {
    fn valid(self, r: &SqliteRow) -> bool {
        let before = self.used_before;
        let add = self.additional;
        let max = self.maximum;
        let owner = r.get::<&str, _>("uid");
        if r.get::<Option<&str>, _>("recorded_owner") != Some(owner)
            || r.get::<Option<&str>, _>("recorded_symbol") != Some(self.symbol.as_str())
            || r.get::<Option<&str>, _>("recorded_wallet") != Some(self.wallet.as_str())
            || r.get::<Option<&str>, _>("recorded_kind") != Some(self.kind.as_str())
            || r.get::<Option<&str>, _>("expected_revision") != Some(self.revision.as_str())
            || scope(&self.wallet, &self.symbol).ok() != Some(self.scope.as_str())
            || r.get::<Option<i64>, _>("max_orders") != Some(max.orders)
            || r.get::<Option<i64>, _>("max_algo") != Some(max.algo)
            || r.get::<Option<i64>, _>("max_lists") != Some(max.lists)
            || self.immediate_close != r.get::<bool, _>("immediate")
            || [
                before.orders,
                before.algo,
                before.lists,
                add.orders,
                add.algo,
                add.lists,
            ]
            .iter()
            .any(|n| *n < 0)
            || before.algo > before.orders
            || before.lists > before.orders
            || max.check(before, add).is_err()
        {
            return false;
        }
        let legs = r.get::<i64, _>("pending_legs");
        match self.kind.as_str() {
            "order" => {
                add == (Counts {
                    orders: i64::from(!self.immediate_close),
                    algo: 0,
                    lists: 0,
                })
            }
            "perp_conditional" => {
                add == (Counts {
                    orders: 1,
                    algo: 1,
                    lists: 0,
                })
            }
            "spot_order_list" | "perp_entry_order" => {
                add == (Counts {
                    orders: 1 + legs,
                    algo: legs - r.get::<i64, _>("maker_leg"),
                    lists: i64::from(self.kind == "spot_order_list"),
                })
            }
            "spot_condition" => add.orders <= 2 && add.algo <= 2 && add.lists <= 1,
            "position_exit" => {
                let levels = r.get::<Option<i64>, _>("levels").unwrap_or(1);
                (1..=5).contains(&levels)
                    && add.orders <= 2 * levels
                    && add.algo == add.orders
                    && add.lists == 0
            }
            _ => false,
        }
    }
}
pub async fn inspect(c: &mut SqliteConnection) -> Result<Value> {
    let (drawings, drawing_errors) = crate::order_records::drawings::inspect(c).await?;
    let (sized, size_errors) = crate::trade::balance_size::audit::inspect(c).await?;
    if !sqlx::query_scalar::<_, bool>(TABLE)
        .fetch_one(&mut *c)
        .await?
    {
        let depended = sqlx::query_scalar::<_, bool>(USED)
            .fetch_one(&mut *c)
            .await?;
        return Ok(
            json!({"historical":!depended,"admissions":0,"versions":0,"drawingOrders":drawings,"drawingDifferences":drawing_errors,"balanceOrders":sized,"balanceDifferences":size_errors,"mismatches":i64::from(depended)+size_errors+drawing_errors,"issues":if depended{vec!["missing_schema"]}else{vec![]}}),
        );
    }
    let installed:i64=sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE name IN ('order_limit_defaults','order_limit_rules','order_limit_protection','order_limit_components','order_limit_targets','order_limit_legacy_commit','order_limit_keep_version','order_limit_retain_versions','order_limit_predecessor','order_limit_keep_receipt','order_limit_retain_receipt','order_limit_admitted_commands','order_limit_rule_commands','order_limit_receipts')").fetch_one(&mut *c).await?;
    if installed != 14 {
        return Ok(
            json!({"historical":false,"admissions":0,"versions":0,"mismatches":1,"issues":["incomplete_schema"]}),
        );
    }
    let versions: i64 = sqlx::query_scalar("SELECT count(*) FROM order_limit_versions")
        .fetch_one(&mut *c)
        .await?;
    let rules:i64=sqlx::query_scalar("SELECT count(*) FROM order_limit_versions v WHERE v.previous IS NOT (SELECT max(h.seq) FROM order_limit_versions h WHERE h.scope=v.scope AND h.symbol=v.symbol AND h.seq<v.seq) OR NOT EXISTS(SELECT 1 FROM commands c WHERE c.uid=v.actor AND json_type(c.result,'$.orderLimitRule')='object' AND json_extract(c.result,'$.orderLimitRule.revision')=CAST(v.seq AS TEXT) AND json_extract(c.result,'$.orderLimitRule.scope')=v.scope AND json_extract(c.result,'$.orderLimitRule.symbol')=v.symbol AND json_extract(c.result,'$.orderLimitRule.maximum.orders')=v.max_orders AND json_extract(c.result,'$.orderLimitRule.maximum.algo')=v.max_algo AND json_extract(c.result,'$.orderLimitRule.maximum.lists')=v.max_lists)").fetch_one(&mut *c).await?;
    let orphan:i64=sqlx::query_scalar("SELECT count(*) FROM commands c WHERE json_type(c.result,'$.orderLimitRule')='object' AND NOT EXISTS(SELECT 1 FROM order_limit_versions v WHERE v.actor=c.uid AND v.seq=CAST(json_extract(c.result,'$.orderLimitRule.revision') AS INTEGER))").fetch_one(&mut *c).await?;
    let mut mismatches = rules + orphan;
    let mut admissions = 0i64;
    let mut issues = Vec::new();
    if mismatches > 0 {
        issues.push(json!({"check":"rule_history","count":mismatches}));
    }
    let mut rows = sqlx::query(include_str!("receipts.sql")).fetch(c);
    while let Some(r) = rows.try_next().await? {
        admissions += 1;
        if !serde_json::from_str::<Receipt>(r.get("proof")).is_ok_and(|proof| proof.valid(&r)) {
            mismatches += 1;
            if issues.len() < 100 {
                issues.push(json!({"check":"admission","order":r.get::<Option<&str>,_>("id")}));
            }
        }
    }
    Ok(
        json!({"historical":false,"versions":versions,"admissions":admissions,"drawingOrders":drawings,"drawingDifferences":drawing_errors,"balanceOrders":sized,"balanceDifferences":size_errors,"mismatches":mismatches+size_errors+drawing_errors,"issues":issues}),
    )
}
pub async fn report(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    static CHECK: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let mut tx = a.db.begin().await?;
    auth::user(&mut tx, &h).await?.admin()?;
    let _permit = CHECK
        .try_acquire()
        .map_err(|_| unavailable("正在核对委托名额"))?;
    Ok(Json(inspect(&mut tx).await?))
}
pub async fn cli(path: &Path) -> Result<()> {
    let mut db =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path).read_only(true))
            .await?;
    let mut tx = db.begin().await?;
    let r = inspect(&mut tx).await?;
    println!("{r}");
    ensure(r["mismatches"] == 0, "委托限额与受理回执有差异")
}
