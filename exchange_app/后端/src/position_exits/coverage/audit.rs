use super::*;
use futures_util::TryStreamExt;
use sqlx::sqlite::SqliteConnectOptions;
use tokio::sync::Semaphore;
static REPORT: Semaphore = Semaphore::const_new(1);
const TERMS:&str="SELECT p.id,e.granted,p.uid,json_array(p.uid,p.contract_id,p.symbol,p.working,p.is_long,p.quantity,p.strategy,p.high_trigger,p.low_trigger,p.high_limit,p.low_limit,p.high_tif,p.low_tif,p.high_match,p.low_match,p.stp_mode,t.bps,t.activation,t.reference_price,t.reference_ms,t.reference_seq,COALESCE(f.revision,0),e.granted) terms
 FROM exit_plans p JOIN exit_coverage e ON e.plan=p.id LEFT JOIN trailing_terms t ON t.plan_seq=p.seq LEFT JOIN trade_exit_plan_fees f ON f.plan=p.id";
pub(super) async fn fingerprint(c: &mut SqliteConnection, plan: &str) -> Result<String> {
    let row = sqlx::query(&format!("{TERMS} WHERE p.id=?"))
        .bind(plan)
        .fetch_one(c)
        .await?;
    Ok(digest(row.get::<&str, _>("terms").as_bytes()))
}
async fn inspect(c: &mut SqliteConnection) -> Result<Value> {
    let spread_issues = super::super::spread::audit(c).await?;
    if !sqlx::query_scalar::<_, bool>(PRESENT)
        .fetch_one(&mut *c)
        .await?
    {
        let missing: i64 = sqlx::query_scalar(EVIDENCE).fetch_one(c).await?;
        return Ok(
            json!({"roots":0,"transfers":0,"active":0,"mismatches":missing+spread_issues,"legacy":true}),
        );
    }
    let current: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('exit_plans') WHERE name='tier')",
    )
    .fetch_one(&mut *c)
    .await?;
    let checks = include_str!("checks.sql");
    let legacy;
    let sql = if current {
        checks
    } else {
        legacy = checks.replacen(
            "SELECT * FROM exit_plans",
            "SELECT *,0 tier,NULL ladder,0 tier_offset FROM exit_plans",
            1,
        );
        &legacy
    };
    let data: i64 = sqlx::query_scalar(sql).fetch_one(&mut *c).await?;
    let (estimates, estimate_issues) = super::super::targets::audit(c, current).await?;
    let (ladders, levels, ladder_issues) = super::super::ladder::audit(c, current).await?;
    let mut approval = 0;
    {
        let sql = format!(
            "SELECT t.terms,json_extract(a.result,'$.coverageTerms') receipt FROM ({TERMS} WHERE e.parent IS NULL) t JOIN commands a ON a.uid=t.uid AND json_extract(a.result,'$.followPosition')=1 AND json_extract(a.result,'$.id')=t.id
            UNION ALL SELECT t.terms,json_extract(l.value,'$.coverageTerms') FROM commands a,json_each(a.result,'$.exitLevels') l
            JOIN ({TERMS} WHERE e.parent IS NULL) t ON a.uid=t.uid AND t.id=json_extract(l.value,'$.id')
            WHERE json_type(a.result,'$.exitLevels')='array' AND json_extract(l.value,'$.followPosition')=1"
        );
        let mut rows = sqlx::query(&sql).fetch(&mut *c);
        while let Some(r) = rows.try_next().await? {
            if r.get::<Option<&str>, _>("receipt")
                != Some(digest(r.get::<&str, _>("terms").as_bytes()).as_str())
            {
                approval += 1;
            }
        }
    }
    let (roots,transfers,active):(i64,i64,i64)=sqlx::query_as("SELECT COUNT(*) FILTER(WHERE parent IS NULL),COUNT(parent),COUNT(*) FILTER(WHERE active=1) FROM exit_coverage").fetch_one(c).await?;
    Ok(
        json!({"roots":roots,"transfers":transfers,"active":active,"allocationDifferences":data,"approvalDifferences":approval,"priceProtectionDifferences":spread_issues,"ladders":ladders,"levels":levels,"ladderDifferences":ladder_issues,"targetPlans":estimates,"targetDifferences":estimate_issues,"mismatches":data+approval+spread_issues+ladder_issues+estimate_issues}),
    )
}
pub async fn report(State(a): State<App>, h: HeaderMap) -> Result<Json<Value>> {
    let mut tx = a.db.begin().await?;
    auth::user(&mut tx, &h).await?.admin()?;
    let _permit = REPORT
        .try_acquire()
        .map_err(|_| unavailable("正在核对换手保护记录"))?;
    Ok(Json(inspect(&mut tx).await?))
}
pub async fn cli(path: &std::path::Path) -> Result<()> {
    let mut c =
        SqliteConnection::connect_with(&SqliteConnectOptions::new().filename(path).read_only(true))
            .await?;
    let mut tx = c.begin().await?;
    let report = inspect(&mut tx).await?;
    println!("{}", report);
    ensure(
        report["mismatches"] == 0,
        "合约换手保护授权或接续记录有差异",
    )
}
