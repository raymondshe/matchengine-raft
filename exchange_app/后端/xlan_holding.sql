-- Old settings and receipts keep NULL. New rows must be explicit,
-- including when their associated preference predates this migration.
ALTER TABLE xlan_preferences ADD COLUMN holding_rule TEXT
 CHECK(holding_rule IN ('off','follow','vip1','vip2','vip3','vip4','vip5'));
ALTER TABLE xlan_settlements ADD COLUMN holding_floor INTEGER
 CHECK(holding_floor IN (0,5000000,50000000,500000000,5000000000,25000000000));
CREATE TABLE xlan_holding_start(
 singleton INTEGER PRIMARY KEY CHECK(singleton=1), preferences INTEGER NOT NULL CHECK(preferences>=0),
 settlements INTEGER NOT NULL CHECK(settlements>=0)
) STRICT;
INSERT INTO xlan_holding_start SELECT 1,COALESCE((SELECT MAX(seq) FROM xlan_preferences),0),
 COALESCE((SELECT MAX(seq) FROM xlan_settlements),0);
CREATE TRIGGER xlan_holding_once BEFORE INSERT ON xlan_holding_start
 BEGIN SELECT RAISE(ABORT,'fixed XLAN holding boundary'); END;
CREATE TRIGGER xlan_holding_keep BEFORE DELETE ON xlan_holding_start
 BEGIN SELECT RAISE(ABORT,'fixed XLAN holding boundary'); END;
CREATE TRIGGER xlan_holding_lock BEFORE UPDATE ON xlan_holding_start
 BEGIN SELECT RAISE(ABORT,'immutable XLAN holding boundary'); END;
CREATE TRIGGER xlan_holding_rule BEFORE INSERT ON xlan_preferences
 WHEN NEW.holding_rule IS NULL OR NEW.seq BETWEEN 0 AND (SELECT preferences FROM xlan_holding_start)
 BEGIN SELECT RAISE(ABORT,'XLAN holding rule required'); END;
CREATE TRIGGER xlan_holding_proof BEFORE INSERT ON xlan_settlements
 WHEN NEW.holding_floor IS NULL OR NEW.seq BETWEEN 0 AND (SELECT settlements FROM xlan_holding_start)
 OR (NEW.delta<0 AND NEW.before_amount+NEW.delta<NEW.holding_floor)
 OR NEW.holding_floor IS NOT (
 SELECT CASE COALESCE(p.holding_rule,'off')
  WHEN 'off' THEN 0 WHEN 'vip1' THEN 5000000 WHEN 'vip2' THEN 50000000
  WHEN 'vip3' THEN 500000000 WHEN 'vip4' THEN 5000000000 WHEN 'vip5' THEN 25000000000
  WHEN 'follow' THEN CASE WHEN NEW.before_amount>=25000000000 THEN 25000000000
    WHEN NEW.before_amount>=5000000000 THEN 5000000000 WHEN NEW.before_amount>=500000000 THEN 500000000
    WHEN NEW.before_amount>=50000000 THEN 50000000 WHEN NEW.before_amount>=5000000 THEN 5000000 ELSE 0 END
  END FROM xlan_preferences p WHERE p.seq=NEW.preference AND p.uid=NEW.uid)
 BEGIN SELECT RAISE(ABORT,'invalid XLAN holding protection'); END;
