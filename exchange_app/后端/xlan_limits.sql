CREATE INDEX IF NOT EXISTS xlan_day_cursor ON xlan_settlements(uid, ((at_ms+28800000)/86400000), seq DESC);
CREATE INDEX IF NOT EXISTS xlan_rules_audit ON audit(actor,target,action) WHERE action IN ('set_xlan_mode','set_xlan_rules');
-- Refuse requests from a stale writer that cannot understand the limits.
CREATE TRIGGER IF NOT EXISTS xlan_require_scopes BEFORE INSERT ON xlan_preferences
 WHEN NEW.margin_mode IS NULL OR NEW.perp_mode IS NULL
 BEGIN SELECT RAISE(ABORT,'missing XLAN scopes'); END;
CREATE TRIGGER IF NOT EXISTS xlan_require_budget BEFORE INSERT ON xlan_settlements
 WHEN NEW.free_before IS NULL OR NEW.spent_after IS NULL
 OR NEW.delta < -NEW.free_before
 OR NOT EXISTS (SELECT 1 FROM xlan_preferences p JOIN orders o ON p.uid=o.uid
    WHERE o.id=NEW.order_id AND o.uid=NEW.uid AND p.seq=NEW.preference
    AND (CASE WHEN o.venue='perp' THEN COALESCE(p.perp_mode,p.mode)
              WHEN o.wallet LIKE 'margin:%' THEN COALESCE(p.margin_mode,p.mode) ELSE p.mode END)
        IN ('auto', CASE WHEN NEW.delta>=0 THEN 'earn' END)
    AND (NEW.delta>=0 OR (NEW.free_before+NEW.delta>=p.reserve AND
       (p.daily_limit IS NULL OR NEW.spent_after<=p.daily_limit))))
 BEGIN SELECT RAISE(ABORT,'invalid XLAN budget'); END;
CREATE TRIGGER IF NOT EXISTS xlan_require_receipt BEFORE INSERT ON trade_fill_fees
 WHEN NEW.paid>0 AND (SELECT CASE WHEN o.venue='perp' THEN COALESCE(p.perp_mode,p.mode)
      WHEN o.wallet LIKE 'margin:%' THEN COALESCE(p.margin_mode,p.mode) ELSE p.mode END
   FROM xlan_preferences p JOIN orders o ON o.uid=p.uid
   WHERE o.id=NEW.order_id AND p.after_fill<NEW.fill_seq ORDER BY p.after_fill DESC,p.seq DESC LIMIT 1) IN ('earn','auto')
 AND NOT EXISTS(SELECT 1 FROM xlan_settlements s WHERE s.fill_seq=NEW.fill_seq AND s.order_id=NEW.order_id)
 BEGIN SELECT RAISE(ABORT,'missing XLAN receipt'); END;
-- Verify the stored cursor against the last receipt for this owner and day.
-- The fallback sum is used only for days with no post-upgrade cursor.
CREATE TRIGGER IF NOT EXISTS xlan_check_day BEFORE INSERT ON xlan_settlements
 WHEN NEW.spent_after IS NOT MAX(-NEW.delta,0) + COALESCE(
   (SELECT spent_after FROM xlan_settlements WHERE uid=NEW.uid
     AND ((at_ms+28800000)/86400000)=((NEW.at_ms+28800000)/86400000)
     ORDER BY seq DESC LIMIT 1),
   (SELECT SUM(-delta) FROM xlan_settlements WHERE uid=NEW.uid AND delta<0
     AND ((at_ms+28800000)/86400000)=((NEW.at_ms+28800000)/86400000)),0)
 BEGIN SELECT RAISE(ABORT,'XLAN daily spend mismatch'); END;
