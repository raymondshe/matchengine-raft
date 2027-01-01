-- A waiting list has separate working and pending quantities. Its original pending
-- terms stay immutable. Only the newest confirmed fixed size is used on activation.
CREATE TABLE IF NOT EXISTS spot_list_reductions(
 seq INTEGER PRIMARY KEY, working_id TEXT NOT NULL REFERENCES spot_order_lists(working_id),
 owner TEXT NOT NULL REFERENCES users(id), nonce TEXT NOT NULL, leg TEXT NOT NULL CHECK(leg IN('working','pending')),
 previous INTEGER NOT NULL CHECK(previous>=0), before_terms TEXT NOT NULL CHECK(json_valid(before_terms)),
 next_size INTEGER NOT NULL CHECK(next_size>0), amendment INTEGER UNIQUE REFERENCES order_amendments(seq),
 movement INTEGER UNIQUE REFERENCES movements(seq), repayment TEXT UNIQUE REFERENCES margin_loan_events(reference),
 created_ms INTEGER NOT NULL, UNIQUE(owner,nonce), UNIQUE(working_id,previous),
 FOREIGN KEY(owner,nonce) REFERENCES commands(uid,nonce) DEFERRABLE INITIALLY DEFERRED,
 CHECK((leg='working')=(amendment IS NOT NULL)), CHECK(leg='working' OR (movement IS NULL AND repayment IS NULL))
);
CREATE INDEX IF NOT EXISTS spot_list_reductions_by_order ON spot_list_reductions(working_id,seq DESC);
CREATE INDEX IF NOT EXISTS spot_list_pending_sizes ON spot_list_reductions(working_id,seq DESC) WHERE leg='pending';
CREATE INDEX IF NOT EXISTS spot_list_pending_owner ON spot_list_reductions(owner,seq DESC) WHERE leg='pending';
CREATE INDEX IF NOT EXISTS spot_list_size_commands ON commands(uid,nonce) WHERE json_extract(result,'$.kind')='reduce_spot_list';
CREATE TRIGGER IF NOT EXISTS spot_list_reduction_guard BEFORE INSERT ON spot_list_reductions
WHEN NOT EXISTS(SELECT 1 FROM spot_order_lists WHERE working_id=NEW.working_id AND owner=NEW.owner AND state='waiting'
 AND (NEW.leg='working' OR sizing='fixed'))
 OR NEW.previous<>COALESCE((SELECT MAX(seq) FROM spot_list_reductions WHERE working_id=NEW.working_id),0)
BEGIN SELECT RAISE(ABORT,'waiting list reduction no longer current'); END;
-- Older matchers still see the original fixed quantity. Roll their transaction back
-- if it would activate or reject the pending leg with superseded terms.
CREATE TRIGGER IF NOT EXISTS spot_list_pending_activation BEFORE UPDATE OF state,actual ON spot_order_lists
WHEN NEW.state IN('activated','rejected') AND NEW.actual IS NOT NULL AND NEW.actual<>COALESCE(
 (SELECT next_size FROM spot_list_reductions WHERE working_id=NEW.working_id AND leg='pending' ORDER BY seq DESC LIMIT 1),NEW.actual)
BEGIN SELECT RAISE(ABORT,'pending size requires a list-amend-capable matcher'); END;
CREATE TABLE IF NOT EXISTS spot_list_cancel_approvals(
 batch INTEGER PRIMARY KEY REFERENCES order_cancel_batches(seq), through_revision INTEGER NOT NULL CHECK(through_revision>0)
);
CREATE TRIGGER IF NOT EXISTS spot_list_pending_cancel BEFORE INSERT ON order_cancel_items
WHEN NEW.kind='order' AND EXISTS(SELECT 1 FROM spot_list_reductions WHERE working_id=NEW.subject AND leg='pending'
 AND seq>COALESCE((SELECT through_revision FROM spot_list_cancel_approvals WHERE batch=NEW.batch),0))
BEGIN SELECT RAISE(ABORT,'batch confirmation predates pending size'); END;
