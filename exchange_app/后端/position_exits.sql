CREATE TRIGGER IF NOT EXISTS exit_estimate_keep BEFORE UPDATE OF result,uid,nonce,fingerprint ON commands
 WHEN json_type(OLD.result,'$.triggerEstimates')='object' AND
      (OLD.result IS NOT NEW.result OR OLD.uid IS NOT NEW.uid OR OLD.nonce IS NOT NEW.nonce OR OLD.fingerprint IS NOT NEW.fingerprint)
 BEGIN SELECT RAISE(ABORT,'fixed exit estimate is immutable'); END;
CREATE TRIGGER IF NOT EXISTS exit_estimate_retain BEFORE DELETE ON commands
 WHEN json_type(OLD.result,'$.triggerEstimates')='object'
 BEGIN SELECT RAISE(ABORT,'fixed exit estimate is retained'); END;
CREATE UNIQUE INDEX IF NOT EXISTS exit_trigger_estimate_receipt
    ON commands(uid,json_extract(result,'$.id')) WHERE json_type(result,'$.triggerEstimates')='object';

CREATE UNIQUE INDEX IF NOT EXISTS exit_active ON exit_plans(contract_id,uid,strategy,tier) WHERE state='armed';
CREATE INDEX IF NOT EXISTS exit_ladder_approvals ON commands(uid,json_extract(result,'$.id')) WHERE json_type(result,'$.exitLevels')='array';
CREATE INDEX IF NOT EXISTS exit_ladder_history ON exit_plans(ladder,seq DESC) WHERE ladder IS NOT NULL;
CREATE INDEX IF NOT EXISTS exit_ladder_lot ON exit_plans(uid,contract_id,seq DESC) WHERE tier>0;
CREATE TRIGGER IF NOT EXISTS exit_ladder_terms BEFORE UPDATE OF tier,ladder,tier_offset ON exit_plans
 BEGIN SELECT RAISE(ABORT,'immutable exit ladder'); END;
CREATE TRIGGER IF NOT EXISTS exit_ladder_insert BEFORE INSERT ON exit_plans
 WHEN (NEW.tier=0)<>(NEW.ladder IS NULL) OR (NEW.tier=0 AND NEW.tier_offset<>0)
 OR (NEW.tier>0 AND (NEW.strategy<>'fixed' OR NEW.quantity IS NULL OR length(NEW.ladder)<>36))
 BEGIN SELECT RAISE(ABORT,'invalid exit ladder'); END;
CREATE INDEX IF NOT EXISTS exit_upper ON exit_plans(symbol,working,high_trigger) WHERE state='armed' AND high_trigger IS NOT NULL;
CREATE INDEX IF NOT EXISTS exit_lower ON exit_plans(symbol,working,low_trigger) WHERE state='armed' AND low_trigger IS NOT NULL;
CREATE INDEX IF NOT EXISTS exit_owner ON exit_plans(uid,seq DESC);
CREATE INDEX IF NOT EXISTS exit_owner_strategy ON exit_plans(uid,strategy,seq DESC);
CREATE INDEX IF NOT EXISTS exit_lot ON exit_plans(uid,contract_id,strategy,seq DESC);
CREATE INDEX IF NOT EXISTS exit_active_owner ON exit_plans(uid) WHERE state='armed';
CREATE INDEX IF NOT EXISTS fills_buy_order ON fills(buy,seq);
CREATE INDEX IF NOT EXISTS fills_sell_order ON fills(sell,seq);
CREATE TRIGGER IF NOT EXISTS position_exit_created AFTER INSERT ON exit_plans BEGIN
 INSERT INTO position_account_change VALUES(NEW.uid,NEW.symbol);
END;
CREATE TRIGGER IF NOT EXISTS position_exit_updated AFTER UPDATE ON exit_plans BEGIN
 INSERT INTO position_account_change VALUES(NEW.uid,NEW.symbol);
END;
CREATE TRIGGER IF NOT EXISTS position_exit_closed AFTER UPDATE OF state ON contracts
WHEN OLD.state='open' AND NEW.state<>'open' BEGIN
 UPDATE exit_plans SET state='expired',reason='原仓位已结算',updated_ms=CAST(unixepoch('subsec')*1000 AS INTEGER)
 WHERE state='armed' AND contract_id=OLD.id;
END;
CREATE TRIGGER IF NOT EXISTS position_exit_restricted AFTER UPDATE OF frozen,banned ON users
WHEN NEW.frozen<>0 OR NEW.banned<>0 BEGIN
 UPDATE exit_plans SET state='cancelled',reason='账户资金操作受限',updated_ms=CAST(unixepoch('subsec')*1000 AS INTEGER)
 WHERE state='armed' AND uid=NEW.id;
END;
