CREATE INDEX IF NOT EXISTS perp_bnb_preference_by_owner ON bnb_fee_preferences(uid,seq DESC) WHERE futures_enabled IS NOT NULL;
CREATE INDEX IF NOT EXISTS perp_bnb_preference_by_fill ON bnb_fee_preferences(uid,after_fill DESC,seq DESC) WHERE futures_enabled IS NOT NULL;
CREATE INDEX IF NOT EXISTS perp_bnb_setting_audit ON audit(actor,target) WHERE action='set_perp_bnb_fee';

-- Older matchers would charge USDT without recording the elected futures discount or fallback.
-- The receipt is written later in the same matching transaction.
CREATE TABLE IF NOT EXISTS perp_bnb_required(
  fill_seq INTEGER NOT NULL, order_id TEXT NOT NULL, PRIMARY KEY(fill_seq,order_id),
  FOREIGN KEY(fill_seq,order_id) REFERENCES bnb_fee_fills(fill_seq,order_id) DEFERRABLE INITIALLY DEFERRED
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS perp_bnb_require_receipt AFTER INSERT ON trade_fill_fees
WHEN NEW.venue='perp' AND (NEW.paid>0 OR NEW.waived>0) AND
  (SELECT p.futures_enabled FROM orders o JOIN bnb_fee_preferences p ON p.uid=o.uid
   WHERE o.id=NEW.order_id AND p.futures_enabled IS NOT NULL AND p.after_fill<NEW.fill_seq
   ORDER BY p.after_fill DESC,p.seq DESC LIMIT 1)=1
BEGIN
  INSERT INTO perp_bnb_required(fill_seq,order_id) VALUES(NEW.fill_seq,NEW.order_id);
END;
CREATE INDEX IF NOT EXISTS bnb_receipts_by_order ON bnb_fee_fills(order_id,fill_seq DESC);
