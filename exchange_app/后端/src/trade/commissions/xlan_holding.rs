//! A total-holdings floor and the free-balance reserve constrain the same
//! burn. Pledged units count toward the former, never toward liquidity.
use super::*;
pub(super) const OPTIONS: [&str; 7] = ["off", "follow", "vip1", "vip2", "vip3", "vip4", "vip5"];
// Frozen version 1. The persisted version and SQL guards must change together
// if new thresholds are added. Historical decisions never use a later schedule.
const LEVELS: [i64; 5] = [SCALE / 20, SCALE / 2, SCALE * 5, SCALE * 50, SCALE * 250];
pub(crate) const SCHEMA:&str="SELECT
 EXISTS(SELECT 1 FROM pragma_table_info('xlan_preferences') WHERE name='holding_rule')
 +2*EXISTS(SELECT 1 FROM pragma_table_info('xlan_settlements') WHERE name='holding_floor')
 +4*EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='xlan_holding_start')
 +8*(SELECT COUNT(*) FROM sqlite_schema WHERE type='trigger' AND name IN ('xlan_holding_keep','xlan_holding_lock','xlan_holding_rule','xlan_holding_proof','xlan_holding_once'))";
pub(crate) const COMPLETE: i64 = 47;
pub(crate) const INVALID: &str = include_str!("../../../xlan_holding_audit.sql");
pub(crate) const TRACES: &str =
    "SELECT EXISTS(SELECT 1 FROM audit WHERE action='set_xlan_rules' AND reason LIKE '%|hold/%')";
pub(super) async fn install(c: &mut SqliteConnection) -> Result<()> {
    let n: i64 = sqlx::query_scalar(SCHEMA).fetch_one(&mut *c).await?;
    if n == 0 {
        ensure(
            !sqlx::query_scalar::<_, bool>(TRACES)
                .fetch_one(&mut *c)
                .await?,
            "持币保护历史缺失，请恢复完整账本",
        )?;
        sqlx::raw_sql(include_str!("../../../xlan_holding.sql"))
            .execute(&mut *c)
            .await?;
    } else {
        ensure(n == COMPLETE, "XLAN 持币保护记录或约束不完整")?
    }
    ensure(
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM xlan_holding_start WHERE singleton=1)",
        )
        .fetch_one(c)
        .await?,
        "XLAN 持币保护升级分界缺失",
    )
}
pub(crate) fn guard_floor(rule: &str, total: i64) -> i64 {
    if rule == "follow" {
        return LEVELS.into_iter().rev().find(|v| *v <= total).unwrap_or(0);
    }
    match rule {
        "off" => 0,
        name => OPTIONS[2..]
            .iter()
            .position(|x| *x == name)
            .map(|i| LEVELS[i])
            .unwrap_or(CAP),
    }
}
// Two step functions. Their relative order can change only at a threshold.
pub(super) fn relaxes(old: &str, new: &str) -> bool {
    std::iter::once(0)
        .chain(LEVELS)
        .any(|total| guard_floor(old, total) > guard_floor(new, total))
}
pub(super) fn levels() -> Value {
    json!(LEVELS.map(fmt))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inclusive_thresholds_and_resets() {
        assert_eq!(guard_floor("follow", 0), 0);
        for (i, amount) in LEVELS.into_iter().enumerate() {
            assert_eq!(guard_floor(OPTIONS[i + 2], 0), amount);
            assert_eq!(guard_floor("follow", amount), amount);
            assert_eq!(
                guard_floor("follow", amount - 1),
                if i == 0 { 0 } else { LEVELS[i - 1] }
            );
        }
        assert!(relaxes("vip1", "follow"));
        assert!(relaxes("follow", "vip2"));
        assert!(!relaxes("follow", "vip5"));
        assert!(!relaxes("vip1", "vip2"));
        assert!(!relaxes("off", "follow"));
        assert!(relaxes("vip1", "off"));
    }
}
