use super::*;
pub mod audit;
pub const PRESENT: &str =
    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='exit_coverage')";
pub const EVIDENCE: &str = "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name IN('exit_coverage_journal','exit_coverage_authority')) OR EXISTS(SELECT 1 FROM commands WHERE json_type(result,'$.followPosition')='true' OR json_type(result,'$.exitLevels[0].followPosition')='true')";
pub(super) async fn before_legacy_rebuild(c: &mut SqliteConnection) -> Result<()> {
    if sqlx::query_scalar::<_, bool>(PRESENT)
        .fetch_one(&mut *c)
        .await?
    {
        let used:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM exit_coverage) OR EXISTS(SELECT 1 FROM commands WHERE json_extract(result,'$.followPosition')=1)").fetch_one(&mut *c).await?;
        ensure(!used, "已有换手保护记录，原条件单表结构不完整")?;
    }
    Ok(())
}
pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    if !sqlx::query_scalar::<_, bool>(PRESENT)
        .fetch_one(&mut *c)
        .await?
    {
        ensure(
            !sqlx::query_scalar::<_, bool>(EVIDENCE)
                .fetch_one(&mut *c)
                .await?,
            "缺少原有换手保护授权",
        )?;
    }
    sqlx::raw_sql(include_str!("../../exit_coverage.sql"))
        .execute(c)
        .await?;
    Ok(())
}
pub fn requested(v: &Value) -> Result<bool> {
    v.get("followPosition").map_or(Ok(false), |x| {
        x.as_bool().ok_or_else(|| bad("请选择对手换手后的保护范围"))
    })
}
pub async fn enroll(c: &mut SqliteConnection, plan: &str, granted: i64, at: i64) -> Result<String> {
    sqlx::query("INSERT INTO exit_coverage(plan,root,granted,at_ms) VALUES(?1,?1,?2,?3)")
        .bind(plan)
        .bind(granted)
        .bind(at)
        .execute(&mut *c)
        .await?;
    audit::fingerprint(c, plan).await
}
pub async fn check_edit(c: &mut SqliteConnection, old: &str, v: &Value) -> Result<()> {
    let allocated: Option<i64> =
        sqlx::query_scalar("SELECT delegated FROM exit_coverage WHERE plan=?")
            .bind(old)
            .fetch_optional(c)
            .await?;
    if let Some(already) = allocated
        && (already != 0 || v.get("expectedDelegated").is_some())
    {
        ensure(
            v.get("expectedDelegated").and_then(Value::as_str) == Some(fmt(already).as_str()),
            "保护数量已随对手换手发生变化，请刷新后重新确认",
        )?;
    }
    Ok(())
}
#[derive(Clone)]
pub(crate) struct Part {
    plan: String,
    root: String,
    prior: i64,
    covered: i64,
    size: i64,
    moved: i64,
    extreme: Option<i64>,
    offset: i64,
}
// Reserve the remaining original lot first. A fixed authorization is partitioned
// exactly once even if several counterparties close different parts in one match.
pub(crate) async fn capture(
    c: &mut SqliteConnection,
    lot: &str,
    owner: &str,
    size: i64,
    moved: i64,
) -> Result<Vec<Part>> {
    let rows=sqlx::query("SELECT e.plan,e.root,e.granted-e.delegated available,b.extreme,p.tier FROM exit_plans p
        JOIN exit_coverage e ON e.plan=p.id LEFT JOIN trailing_terms t ON t.plan_seq=p.seq LEFT JOIN trailing_bands b ON b.id=t.band
        WHERE p.contract_id=? AND p.uid=? AND p.state='armed' AND e.active=1
        AND NOT EXISTS(SELECT 1 FROM perp_adl_sweeps s WHERE s.symbol=p.symbol AND s.uid=p.uid AND s.through_plan>=p.seq) ORDER BY p.tier,p.seq")
        .bind(lot).bind(owner).fetch_all(c).await?;
    // Earlier armed levels occupy the front of the lot. A transfer moves
    // only the suffix intersecting each authorization, never the same unit twice.
    let mut offset = 0;
    Ok(rows
        .into_iter()
        .filter_map(|r| {
            let split = r.get::<i64, _>("tier") > 0;
            let start = if split { offset } else { 0 };
            let end = start + r.get::<i64, _>("available").min(size - start);
            if split {
                offset = end;
            }
            let covered = end - start.max(size - moved);
            let prior = size - moved + covered;
            (covered > 0).then(|| Part {
                plan: r.get("plan"),
                root: r.get("root"),
                prior,
                covered,
                size,
                moved,
                extreme: r.get("extreme"),
                offset: start,
            })
        })
        .collect())
}
pub(crate) async fn carry(
    c: &mut SqliteConnection,
    parts: &[Part],
    lot: &str,
    journal: &str,
) -> Result<()> {
    for p in parts {
        let child = id();
        let at = now_ms();
        let row=sqlx::query("INSERT INTO exit_plans(id,uid,contract_id,strategy,symbol,working,is_long,quantity,high_trigger,low_trigger,high_limit,low_limit,high_tif,low_tif,state,created_ms,updated_ms,stp_mode,high_match,low_match,ladder,tier,tier_offset)
            SELECT ?1,uid,?2,strategy,symbol,working,is_long,CASE WHEN quantity IS NOT NULL THEN ?3 END,high_trigger,low_trigger,high_limit,low_limit,high_tif,low_tif,'armed',?4,?4,stp_mode,high_match,low_match,ladder,tier,?6
            FROM exit_plans WHERE id=?5 RETURNING seq,strategy,tier")
            .bind(&child).bind(lot).bind(p.covered).bind(at).bind(&p.plan).bind(p.offset).fetch_one(&mut *c).await?;
        if row.get::<&str, _>("strategy") == "trailing" {
            let t=sqlx::query("SELECT t.* FROM trailing_terms t JOIN exit_plans p ON p.seq=t.plan_seq WHERE p.id=?").bind(&p.plan).fetch_one(&mut *c).await?;
            let band = if let Some(extreme) = p.extreme {
                Some(
                    trailing_stops::band(
                        c,
                        t.get("symbol"),
                        t.get("working"),
                        t.get("is_long"),
                        t.get("bps"),
                        extreme,
                    )
                    .await?,
                )
            } else {
                None
            };
            sqlx::query("INSERT INTO trailing_terms(plan_seq,symbol,working,is_long,bps,activation,reference_price,reference_ms,reference_seq,band,activated_price,activated_ms,activated_seq)
                SELECT ?,symbol,working,is_long,bps,activation,reference_price,reference_ms,reference_seq,?,activated_price,activated_ms,activated_seq FROM trailing_terms WHERE plan_seq=?")
                .bind(row.get::<i64,_>("seq")).bind(band).bind(t.get::<i64,_>("plan_seq")).execute(&mut *c).await?;
        }
        sqlx::query("INSERT INTO trade_exit_plan_fees(plan,revision) SELECT ?,revision FROM trade_exit_plan_fees WHERE plan=?")
            .bind(&child).bind(&p.plan).execute(&mut *c).await?;
        sqlx::query("INSERT INTO exit_coverage(plan,root,parent,granted,at_ms,journal,origin_size,moved,before_cap,inherited_extreme) VALUES(?,?,?,?,?,?,?,?,?,?)")
            .bind(&child).bind(&p.root).bind(&p.plan).bind(p.covered).bind(at).bind(journal).bind(p.size).bind(p.moved).bind(p.prior).bind(p.extreme).execute(&mut *c).await?;
        let n = sqlx::query(
            "UPDATE exit_coverage SET delegated=delegated+? WHERE plan=? AND granted-delegated>=?",
        )
        .bind(p.covered)
        .bind(&p.plan)
        .bind(p.covered)
        .execute(&mut *c)
        .await?;
        ensure(n.rows_affected() == 1, "原保护数量不足")?;
        if row.get::<i64, _>("tier") > 0 {
            sqlx::query("UPDATE exit_plans SET state='expired',reason='该档全部接续至新仓位',updated_ms=? WHERE id=? AND state='armed'
               AND EXISTS(SELECT 1 FROM exit_coverage WHERE plan=? AND granted=delegated)")
                .bind(at).bind(&p.plan).bind(&p.plan).execute(&mut *c).await?;
        }
    }
    Ok(())
}
pub fn describe(r: &SqliteRow) -> Value {
    let Some(root) = r.get::<Option<&str>, _>("coverage_root") else {
        return Value::Null;
    };
    let granted: i64 = r.get("coverage_granted");
    let delegated: i64 = r.get("coverage_delegated");
    json!({"root":root,"parent":r.get::<Option<&str>,_>("coverage_parent"),"granted":fmt(granted),"delegated":fmt(delegated),"cap":fmt(granted-delegated),
        "sourceSize":r.get::<Option<i64>,_>("coverage_size").map(fmt),"moved":r.get::<Option<i64>,_>("coverage_moved").map(fmt),"inheritedExtreme":r.get::<Option<i64>,_>("inherited_extreme").map(fmt)})
}
pub async fn cancel(c: &mut SqliteConnection, uid: &str, member: &str) -> Result<Value> {
    let root:String=sqlx::query_scalar("SELECT g.root FROM exit_coverage g JOIN exit_plans p ON p.id=g.plan WHERE g.plan=? AND p.uid=?")
        .bind(member).bind(uid).fetch_optional(&mut *c).await?.ok_or_else(||bad("没有本账户的换手保护授权"))?;
    let result=sqlx::query("UPDATE exit_plans SET state='cancelled',reason='用户撤销整组换手保护',updated_ms=? WHERE uid=? AND state='armed' AND id IN(SELECT plan FROM exit_coverage WHERE root=? AND active=1)")
        .bind(now_ms()).bind(uid).bind(&root).execute(c).await?;
    Ok(
        json!({"id":member,"owner":uid,"state":"cancelled","scope":"family","root":root,"cancelled":result.rows_affected()}),
    )
}
