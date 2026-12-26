-- Only an insolvent market builds a ranking. Invalidation follows the existing
-- lot lifecycle, including partial fills, funding and collateral adjustments.
CREATE TABLE IF NOT EXISTS perp_adl_books(
 symbol TEXT PRIMARY KEY, mark INTEGER NOT NULL CHECK(mark>0), cursor INTEGER NOT NULL, ready INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS perp_adl_rank(
 contract TEXT PRIMARY KEY REFERENCES contracts(id), symbol TEXT NOT NULL, is_long INTEGER NOT NULL,
 score BLOB NOT NULL, priority INTEGER NOT NULL, buyer TEXT NOT NULL, seller TEXT NOT NULL, entry INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS perp_adl_priority ON perp_adl_rank(symbol,is_long,score DESC,priority);
CREATE TABLE IF NOT EXISTS perp_adl_dirty(
 contract TEXT PRIMARY KEY REFERENCES contracts(id), symbol TEXT NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS perp_adl_dirty_market ON perp_adl_dirty(symbol,contract);
CREATE TRIGGER IF NOT EXISTS perp_adl_forget AFTER DELETE ON position_risk_bounds
WHEN EXISTS(SELECT 1 FROM perp_adl_books WHERE symbol=OLD.symbol) BEGIN
 DELETE FROM perp_adl_rank WHERE contract=OLD.id;
 DELETE FROM perp_adl_dirty WHERE contract=OLD.id;
END;
CREATE TRIGGER IF NOT EXISTS perp_adl_revalue AFTER INSERT ON position_risk_bounds
WHEN EXISTS(SELECT 1 FROM perp_adl_books WHERE symbol=NEW.symbol) BEGIN
 INSERT OR IGNORE INTO perp_adl_dirty VALUES(NEW.id,NEW.symbol);
END;
CREATE TABLE IF NOT EXISTS perp_adl_executions(
 seq INTEGER PRIMARY KEY REFERENCES perp_liquidations(seq), peer_origin TEXT NOT NULL REFERENCES contracts(id),
 peer_closed TEXT NOT NULL UNIQUE REFERENCES contracts(id), carried TEXT REFERENCES contracts(id),
 extra_buyer TEXT REFERENCES users(id), extra_seller TEXT REFERENCES users(id),
 rank_quantity INTEGER NOT NULL CHECK(rank_quantity>0), rank_margin INTEGER NOT NULL CHECK(rank_margin>=0),
 fund_seq INTEGER NOT NULL, available INTEGER NOT NULL CHECK(available>=0),
 CHECK((carried IS NULL)=(extra_buyer IS NULL) AND (extra_buyer IS NULL)=(extra_seller IS NULL))
);
CREATE INDEX IF NOT EXISTS perp_adl_extra_long ON perp_adl_executions(extra_buyer,seq DESC) WHERE extra_buyer IS NOT NULL;
CREATE INDEX IF NOT EXISTS perp_adl_extra_short ON perp_adl_executions(extra_seller,seq DESC) WHERE extra_seller IS NOT NULL;
CREATE VIEW IF NOT EXISTS perp_liquidation_owners(seq,contract,uid) AS
 SELECT seq,contract,buyer FROM perp_liquidations UNION ALL SELECT seq,contract,seller FROM perp_liquidations
 UNION ALL SELECT a.seq,l.contract,a.extra_buyer FROM perp_adl_executions a JOIN perp_liquidations l ON l.seq=a.seq WHERE a.extra_buyer IS NOT NULL
 UNION ALL SELECT a.seq,l.contract,a.extra_seller FROM perp_adl_executions a JOIN perp_liquidations l ON l.seq=a.seq WHERE a.extra_seller IS NOT NULL;

-- Capture only orders which existed when the counterparty was reduced.
CREATE TABLE IF NOT EXISTS perp_adl_sweeps(
 seq INTEGER PRIMARY KEY REFERENCES perp_adl_executions(seq), uid TEXT NOT NULL REFERENCES users(id),
 symbol TEXT NOT NULL, through_order INTEGER NOT NULL, through_plan INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS perp_adl_sweep_market ON perp_adl_sweeps(symbol,seq);
CREATE INDEX IF NOT EXISTS perp_adl_open_orders ON orders(uid,symbol,seq) WHERE state='open' AND venue='perp';
CREATE INDEX IF NOT EXISTS perp_adl_armed_plans ON exit_plans(uid,symbol,seq) WHERE state='armed';
CREATE TABLE IF NOT EXISTS perp_adl_order_returns(
 order_id TEXT PRIMARY KEY REFERENCES orders(id), execution INTEGER NOT NULL REFERENCES perp_adl_executions(seq),
 quantity INTEGER NOT NULL CHECK(quantity>0), released INTEGER NOT NULL CHECK(released>=0)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS perp_adl_return_event ON perp_adl_order_returns(execution);
CREATE INDEX IF NOT EXISTS perp_adl_return_journal ON movements(ref,uid) WHERE reason='自动减仓撤回剩余委托';
CREATE TABLE IF NOT EXISTS perp_adl_plan_returns(
 plan_id TEXT PRIMARY KEY REFERENCES exit_plans(id), execution INTEGER NOT NULL REFERENCES perp_adl_executions(seq)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS perp_adl_plan_event ON perp_adl_plan_returns(execution);
