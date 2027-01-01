-- Index the two boundaries of each open bilateral lot. An edit invalidates its bounds in
-- the same transaction. Readers can still value a newly imported lot before indexing.
CREATE TABLE IF NOT EXISTS position_risk_bounds(
 id TEXT PRIMARY KEY, symbol TEXT NOT NULL, ready INTEGER NOT NULL DEFAULT 0,
 long_price INTEGER, short_price INTEGER
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS position_risk_dirty ON position_risk_bounds(id) WHERE ready=0;
CREATE INDEX IF NOT EXISTS position_risk_long ON position_risk_bounds(symbol,long_price) WHERE ready=1 AND long_price IS NOT NULL;
CREATE INDEX IF NOT EXISTS position_risk_short ON position_risk_bounds(symbol,short_price) WHERE ready=1 AND short_price IS NOT NULL;
CREATE INDEX IF NOT EXISTS own_open_long ON contracts(buyer,symbol) WHERE state='open';
CREATE INDEX IF NOT EXISTS own_open_short ON contracts(seller,symbol) WHERE state='open';
CREATE INDEX IF NOT EXISTS position_history_long ON contracts(buyer,(state='open'));
CREATE INDEX IF NOT EXISTS position_history_short ON contracts(seller,(state='open'));
CREATE INDEX IF NOT EXISTS pending_reduce_lot ON orders(contract_id,uid,remaining) WHERE state='open' AND intent='close';
CREATE VIEW IF NOT EXISTS position_account_change(uid,symbol) AS SELECT NULL,NULL WHERE 0;
CREATE TRIGGER IF NOT EXISTS position_chart_changed INSTEAD OF INSERT ON position_account_change BEGIN
 INSERT INTO account_chart_versions VALUES(NEW.uid,'futures',NEW.symbol,1)
 ON CONFLICT(uid,wallet,symbol) DO UPDATE SET revision=revision+1;
END;
CREATE TRIGGER IF NOT EXISTS position_opened AFTER INSERT ON contracts WHEN NEW.state='open' BEGIN
 INSERT INTO position_risk_bounds(id,symbol) VALUES(NEW.id,NEW.symbol);
 INSERT INTO position_account_change VALUES(NEW.buyer,NEW.symbol),(NEW.seller,NEW.symbol);
END;
CREATE TRIGGER IF NOT EXISTS position_changed AFTER UPDATE OF state,buyer,seller,symbol,quantity,entry,long_margin,short_margin ON contracts
WHEN (OLD.state='open' OR NEW.state='open') AND
 (OLD.state,OLD.buyer,OLD.seller,OLD.symbol,OLD.quantity,OLD.entry,OLD.long_margin,OLD.short_margin)<>
 (NEW.state,NEW.buyer,NEW.seller,NEW.symbol,NEW.quantity,NEW.entry,NEW.long_margin,NEW.short_margin) BEGIN
 DELETE FROM position_risk_bounds WHERE id=OLD.id;
 INSERT INTO position_risk_bounds(id,symbol) SELECT NEW.id,NEW.symbol WHERE NEW.state='open';
 INSERT INTO position_account_change
 SELECT OLD.buyer,OLD.symbol WHERE OLD.state='open' UNION SELECT OLD.seller,OLD.symbol WHERE OLD.state='open'
 UNION SELECT NEW.buyer,NEW.symbol WHERE NEW.state='open' UNION SELECT NEW.seller,NEW.symbol WHERE NEW.state='open';
END;
CREATE TRIGGER IF NOT EXISTS position_removed AFTER DELETE ON contracts WHEN OLD.state='open' BEGIN
 DELETE FROM position_risk_bounds WHERE id=OLD.id;
 INSERT INTO position_account_change VALUES(OLD.buyer,OLD.symbol),(OLD.seller,OLD.symbol);
END;
