-- Both legs share a single loan opened when the conditional instruction is accepted.
CREATE TABLE IF NOT EXISTS spot_margin_plans(
 plan TEXT PRIMARY KEY REFERENCES spot_plans(id) DEFERRABLE INITIALLY DEFERRED,
 effect TEXT NOT NULL CHECK(effect IN ('MARGIN_BUY','AUTO_REPAY','AUTO_BORROW_REPAY')),
 repay_cancel INTEGER NOT NULL CHECK(repay_cancel IN (0,1)),
 borrow_cap INTEGER CHECK(borrow_cap>=0), initial_hold INTEGER NOT NULL CHECK(initial_hold>0),
 borrowed INTEGER NOT NULL CHECK(borrowed>=0 AND borrowed<=initial_hold AND (borrow_cap IS NULL OR borrowed<=borrow_cap)),
 loan TEXT UNIQUE REFERENCES margin_loan_events(reference), extra_credit INTEGER NOT NULL CHECK(extra_credit>=0 AND extra_credit<=borrowed),
 CHECK((borrowed=0)=(loan IS NULL)), CHECK(effect<>'AUTO_REPAY' OR (borrow_cap IS NULL AND borrowed=0))
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS spot_margin_legs(
 order_id TEXT PRIMARY KEY REFERENCES orders(id) DEFERRABLE INITIALLY DEFERRED,
 plan TEXT NOT NULL REFERENCES spot_margin_plans(plan), credit INTEGER NOT NULL CHECK(credit>=0)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS spot_margin_group_legs ON spot_margin_legs(plan);
CREATE TABLE IF NOT EXISTS spot_margin_events(
 event INTEGER PRIMARY KEY REFERENCES margin_loan_events(seq), plan TEXT NOT NULL REFERENCES spot_margin_plans(plan), fill_seq INTEGER REFERENCES fills(seq)
);
CREATE INDEX IF NOT EXISTS spot_margin_history ON spot_margin_events(plan,event DESC);
CREATE TABLE IF NOT EXISTS spot_margin_adjustments(
 reference TEXT PRIMARY KEY, plan TEXT NOT NULL REFERENCES spot_margin_plans(plan), kind TEXT NOT NULL CHECK(kind IN ('reduce','stp')),
 credit INTEGER NOT NULL CHECK(credit>=0), repaid INTEGER NOT NULL CHECK(repaid>=0 AND repaid<=credit),
 repayment TEXT UNIQUE REFERENCES margin_loan_events(reference), CHECK((repaid=0)=(repayment IS NULL))
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS spot_list_margin_terms(
 working_id TEXT PRIMARY KEY REFERENCES spot_order_lists(working_id), effect TEXT NOT NULL CHECK(effect IN ('MARGIN_BUY','AUTO_REPAY','AUTO_BORROW_REPAY')),
 repay_cancel INTEGER NOT NULL CHECK(repay_cancel IN (0,1)), borrow_cap INTEGER CHECK(borrow_cap>=0),
 CHECK(effect<>'AUTO_REPAY' OR borrow_cap IS NULL)
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS spot_margin_leg_history AFTER INSERT ON margin_loan_events WHEN NEW.order_id IS NOT NULL BEGIN
 INSERT INTO spot_margin_events(event,plan) SELECT NEW.seq,plan FROM spot_margin_legs WHERE order_id=NEW.order_id;
END;
CREATE TRIGGER IF NOT EXISTS spot_margin_end_reserve AFTER UPDATE OF state ON spot_plans
 WHEN NEW.state IN('filled','cancelled','expired') AND OLD.state<>NEW.state BEGIN
 UPDATE spot_margin_plans SET extra_credit=0 WHERE plan=NEW.id AND extra_credit<>0;
END;
CREATE TRIGGER IF NOT EXISTS spot_margin_fixed_terms BEFORE UPDATE OF plan,effect,repay_cancel,borrow_cap,initial_hold,borrowed,loan ON spot_margin_plans
 BEGIN SELECT RAISE(ABORT,'immutable margin condition terms'); END;
CREATE TRIGGER IF NOT EXISTS spot_margin_keep_terms BEFORE DELETE ON spot_margin_plans BEGIN SELECT RAISE(ABORT,'retained margin condition'); END;
CREATE TRIGGER IF NOT EXISTS spot_margin_fixed_leg BEFORE UPDATE ON spot_margin_legs BEGIN SELECT RAISE(ABORT,'immutable margin leg'); END;
CREATE TRIGGER IF NOT EXISTS spot_margin_fixed_list BEFORE UPDATE ON spot_list_margin_terms BEGIN SELECT RAISE(ABORT,'immutable follow-up credit'); END;
CREATE TRIGGER IF NOT EXISTS spot_margin_fixed_adjust BEFORE UPDATE ON spot_margin_adjustments BEGIN SELECT RAISE(ABORT,'immutable margin return'); END;

CREATE TRIGGER IF NOT EXISTS spot_margin_fixed_event BEFORE UPDATE OF event,plan ON spot_margin_events BEGIN SELECT RAISE(ABORT,'immutable margin event'); END;
CREATE TRIGGER IF NOT EXISTS spot_margin_fill_once BEFORE UPDATE OF fill_seq ON spot_margin_events WHEN OLD.fill_seq IS NOT NULL OR NEW.fill_seq IS NULL BEGIN SELECT RAISE(ABORT,'immutable repayment fill'); END;
CREATE INDEX IF NOT EXISTS spot_margin_opening_events ON margin_loan_events(seq) WHERE source='condition';
CREATE INDEX IF NOT EXISTS spot_margin_event_journal ON movements(ref,uid,wallet,asset) WHERE reason IN('逐仓借款','借贷池借出','逐仓还款','收回本息');
CREATE INDEX IF NOT EXISTS spot_margin_placement_receipt ON commands(json_extract(result,'$.marginCredit.plan')) WHERE json_type(result,'$.marginCredit.plan')='text';
-- A manual repayment or another trade can retire several older loan lots.
CREATE TABLE IF NOT EXISTS spot_margin_allocations(
 plan TEXT NOT NULL REFERENCES spot_margin_plans(plan), event INTEGER NOT NULL REFERENCES margin_loan_events(seq),
 principal INTEGER NOT NULL CHECK(principal>0), fill_seq INTEGER REFERENCES fills(seq), PRIMARY KEY(plan,event)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS spot_margin_allocation_event ON spot_margin_allocations(event);
CREATE INDEX IF NOT EXISTS spot_margin_event_fill ON spot_margin_events(fill_seq,event) WHERE fill_seq IS NOT NULL;
CREATE INDEX IF NOT EXISTS spot_margin_allocation_fill ON spot_margin_allocations(fill_seq,event) WHERE fill_seq IS NOT NULL;
CREATE TRIGGER IF NOT EXISTS spot_margin_fixed_allocation BEFORE UPDATE OF plan,event,principal ON spot_margin_allocations BEGIN SELECT RAISE(ABORT,'immutable principal allocation'); END;
CREATE TRIGGER IF NOT EXISTS spot_margin_allocation_fill_once BEFORE UPDATE OF fill_seq ON spot_margin_allocations WHEN OLD.fill_seq IS NOT NULL OR NEW.fill_seq IS NULL BEGIN SELECT RAISE(ABORT,'immutable allocated fill'); END;
