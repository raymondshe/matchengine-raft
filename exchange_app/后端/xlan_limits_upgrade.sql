-- Legacy mode is the spot setting. NULL overrides mark historical revisions.
-- Leave old receipts untouched, including support snapshots and pledged balances.
ALTER TABLE xlan_preferences ADD COLUMN margin_mode TEXT CHECK(margin_mode IN ('off','earn','auto'));
ALTER TABLE xlan_preferences ADD COLUMN perp_mode TEXT CHECK(perp_mode IN ('off','earn','auto'));
ALTER TABLE xlan_preferences ADD COLUMN reserve INTEGER NOT NULL DEFAULT 0 CHECK(reserve BETWEEN 0 AND 10000000000000000);
ALTER TABLE xlan_preferences ADD COLUMN daily_limit INTEGER CHECK(daily_limit BETWEEN 1 AND 10000000000000000);
ALTER TABLE xlan_settlements ADD COLUMN free_before INTEGER CHECK(free_before BETWEEN 0 AND before_amount);
ALTER TABLE xlan_settlements ADD COLUMN spent_after INTEGER CHECK(spent_after BETWEEN MAX(-delta,0) AND 10000000000000000);
CREATE TABLE xlan_limits_start(
 singleton INTEGER PRIMARY KEY CHECK(singleton=1),
 preferences INTEGER NOT NULL CHECK(preferences>=0),
 settlements INTEGER NOT NULL CHECK(settlements>=0)
);
INSERT INTO xlan_limits_start SELECT 1,(SELECT COALESCE(MAX(seq),0) FROM xlan_preferences),
 (SELECT COALESCE(MAX(seq),0) FROM xlan_settlements);
CREATE TRIGGER xlan_keep_start BEFORE DELETE ON xlan_limits_start
 BEGIN SELECT RAISE(ABORT,'retain XLAN limits boundary'); END;
CREATE TRIGGER xlan_lock_start BEFORE UPDATE ON xlan_limits_start
 BEGIN SELECT RAISE(ABORT,'immutable XLAN limits boundary'); END;
DROP TRIGGER IF EXISTS xlan_require_receipt;
