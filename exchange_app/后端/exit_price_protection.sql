CREATE TABLE IF NOT EXISTS exit_spread_terms (
 id TEXT PRIMARY KEY, plan INTEGER UNIQUE REFERENCES exit_plans(seq),
 entry INTEGER UNIQUE REFERENCES perp_entry_exits(seq),
 revision INTEGER REFERENCES perp_trigger_rules(seq), bps INTEGER NOT NULL CHECK(bps BETWEEN 1 AND 10000),
 edit_confirmed INTEGER NOT NULL DEFAULT 0 CHECK(edit_confirmed IN (0,1)),
 CHECK((plan IS NULL)<>(entry IS NULL))
);
CREATE TABLE IF NOT EXISTS exit_spread_samples (
 seq INTEGER PRIMARY KEY, symbol TEXT NOT NULL, source TEXT NOT NULL CHECK(source IN ('mark','contract')),
 mark_price INTEGER NOT NULL CHECK(mark_price>0), mark_ms INTEGER NOT NULL,
 trade_price INTEGER NOT NULL CHECK(trade_price>0), trade_ms INTEGER NOT NULL, fill_seq INTEGER NOT NULL REFERENCES fills(seq)
);
CREATE UNIQUE INDEX IF NOT EXISTS exit_spread_mark_event ON exit_spread_samples(symbol,mark_ms) WHERE source='mark';
CREATE UNIQUE INDEX IF NOT EXISTS exit_spread_fill_event ON exit_spread_samples(fill_seq) WHERE source='contract';
CREATE TABLE IF NOT EXISTS exit_spread_levels (
 seq INTEGER PRIMARY KEY, terms TEXT NOT NULL REFERENCES exit_spread_terms(id),
 leg TEXT NOT NULL CHECK(leg IN ('takeProfit','stopLoss')), symbol TEXT NOT NULL,
 working TEXT NOT NULL CHECK(working IN ('mark','contract')), above INTEGER NOT NULL CHECK(above IN (0,1)),
 target INTEGER NOT NULL CHECK(target>0), bps INTEGER NOT NULL CHECK(bps BETWEEN 1 AND 10000),
 active INTEGER NOT NULL CHECK(active IN (0,1,2)), held INTEGER REFERENCES exit_spread_samples(seq),
 matched INTEGER REFERENCES exit_spread_samples(seq), UNIQUE(terms,leg)
);
CREATE INDEX IF NOT EXISTS exit_spread_watch ON exit_spread_levels(symbol,working,above,target) WHERE active=1;
CREATE INDEX IF NOT EXISTS exit_spread_new_level ON exit_spread_levels(symbol,working,above,target) WHERE active=1 AND held IS NULL;
CREATE INDEX IF NOT EXISTS exit_spread_deferred ON exit_spread_levels(symbol,working,above,bps,target) WHERE active=1 AND held IS NOT NULL;
CREATE INDEX IF NOT EXISTS exit_spread_waiting ON exit_spread_levels(symbol) WHERE active=2;
CREATE INDEX IF NOT EXISTS exit_spread_ready ON exit_spread_levels(matched,terms) WHERE matched IS NOT NULL;
CREATE INDEX IF NOT EXISTS exit_spread_held ON exit_spread_levels(held) WHERE held IS NOT NULL;
CREATE VIEW IF NOT EXISTS exit_spread_authorizations AS
 SELECT p.id,p.symbol,p.working,'takeProfit' leg,p.is_long above,CASE p.is_long WHEN 1 THEN p.high_trigger ELSE p.low_trigger END target,p.state='armed' live FROM exit_plans p
 UNION ALL SELECT p.id,p.symbol,p.working,'stopLoss',1-p.is_long,CASE p.is_long WHEN 1 THEN p.low_trigger ELSE p.high_trigger END,p.state='armed' FROM exit_plans p
 UNION ALL SELECT e.order_id,e.symbol,e.working,'takeProfit',e.is_long,e.take_price,CASE WHEN e.state='waiting' THEN 2 ELSE e.state='armed' AND e.take_live END FROM perp_entry_exits e
 UNION ALL SELECT e.order_id,e.symbol,e.working,'stopLoss',1-e.is_long,e.stop_price,CASE WHEN e.state='waiting' THEN 2 ELSE e.state='armed' AND e.stop_live END FROM perp_entry_exits e;
CREATE TRIGGER IF NOT EXISTS exit_spread_enroll AFTER INSERT ON exit_spread_terms BEGIN
 INSERT INTO exit_spread_levels(terms,leg,symbol,working,above,target,bps,active)
 SELECT NEW.id,leg,symbol,working,above,target,NEW.bps,live FROM exit_spread_authorizations WHERE id=NEW.id AND target IS NOT NULL;
END;
CREATE TRIGGER IF NOT EXISTS exit_spread_inherit AFTER INSERT ON exit_coverage WHEN NEW.parent IS NOT NULL BEGIN
 INSERT INTO exit_spread_terms(id,plan,bps,revision)
 SELECT NEW.plan,p.seq,t.bps,t.revision FROM exit_spread_terms t JOIN exit_plans p ON p.id=NEW.plan WHERE t.id=NEW.parent;
END;
CREATE TRIGGER IF NOT EXISTS exit_spread_retire AFTER UPDATE OF state ON exit_plans WHEN OLD.state='armed' AND NEW.state<>'armed' BEGIN
 UPDATE exit_spread_levels SET active=0 WHERE terms=NEW.id AND active=1;
END;
CREATE TRIGGER IF NOT EXISTS entry_spread_live AFTER UPDATE OF state,take_live,stop_live ON perp_entry_exits BEGIN
 UPDATE exit_spread_levels SET active=CASE WHEN NEW.state='waiting' THEN 2 ELSE NEW.state='armed' AND matched IS NULL AND CASE leg WHEN 'takeProfit' THEN NEW.take_live ELSE NEW.stop_live END END
 WHERE terms=NEW.order_id;
END;
CREATE TRIGGER IF NOT EXISTS position_exit_spread_receipt AFTER UPDATE OF held,matched ON exit_spread_levels
WHEN OLD.held IS NOT NEW.held OR OLD.matched IS NOT NEW.matched BEGIN
 INSERT INTO position_account_change SELECT uid,symbol FROM exit_plans WHERE id=NEW.terms
 UNION ALL SELECT uid,symbol FROM perp_entry_exits WHERE order_id=NEW.terms;
 -- A fixed OCO group commits to its first eligible leg before another print in the same match.
 UPDATE exit_spread_levels SET active=0 WHERE terms=NEW.terms AND NEW.matched IS NOT NULL
 AND (seq=NEW.seq OR EXISTS(SELECT 1 FROM exit_spread_terms WHERE id=NEW.terms AND plan IS NOT NULL));
END;
CREATE VIEW IF NOT EXISTS exit_spread_matches AS
 SELECT l.terms,l.leg,s.seq sample,s.symbol,s.source,s.mark_ms,s.fill_seq,
 CASE l.working WHEN 'mark' THEN s.mark_price ELSE s.trade_price END price,
 CASE l.working WHEN 'mark' THEN s.mark_ms ELSE s.trade_ms END at_ms,
 CASE WHEN l.working='contract' THEN s.fill_seq END observed_seq
 FROM exit_spread_levels l JOIN exit_spread_samples s ON s.seq=l.matched;
CREATE TRIGGER IF NOT EXISTS exit_spread_claim BEFORE UPDATE OF state ON exit_plans
WHEN NEW.state='triggered' AND EXISTS(SELECT 1 FROM exit_spread_terms WHERE plan=NEW.seq) AND NOT EXISTS(
 SELECT 1 FROM exit_spread_matches WHERE terms=NEW.id AND leg=NEW.leg AND price=NEW.observed_price AND at_ms=NEW.observed_ms AND observed_seq IS NEW.observed_seq)
BEGIN SELECT RAISE(ABORT,'price protection requires a qualified observation'); END;
CREATE TRIGGER IF NOT EXISTS entry_spread_claim BEFORE INSERT ON perp_entry_attempts
WHEN EXISTS(SELECT 1 FROM exit_spread_terms WHERE entry=NEW.parent) AND NOT EXISTS(
 SELECT 1 FROM exit_spread_matches m JOIN exit_spread_terms t ON t.id=m.terms WHERE t.entry=NEW.parent AND m.leg=NEW.leg AND m.price=NEW.price AND m.at_ms=NEW.observed_ms AND m.observed_seq IS NEW.fill_seq)
BEGIN SELECT RAISE(ABORT,'entry protection requires a qualified observation'); END;
CREATE TRIGGER IF NOT EXISTS exit_spread_edit BEFORE UPDATE OF state ON exit_plans WHEN NEW.state='replaced' AND
 EXISTS(SELECT 1 FROM exit_spread_terms WHERE plan=NEW.seq AND edit_confirmed=0)
BEGIN SELECT RAISE(ABORT,'review previous price protection before replacing'); END;
CREATE TRIGGER IF NOT EXISTS exit_spread_terms_locked BEFORE UPDATE OF id,plan,entry,revision,bps ON exit_spread_terms
BEGIN SELECT RAISE(ABORT,'immutable exit protection authorization'); END;
CREATE TRIGGER IF NOT EXISTS exit_spread_samples_locked BEFORE UPDATE ON exit_spread_samples
BEGIN SELECT RAISE(ABORT,'immutable exit price observation'); END;
CREATE TRIGGER IF NOT EXISTS exit_spread_level_locked BEFORE UPDATE OF terms,leg,symbol,working,above,target,bps ON exit_spread_levels
BEGIN SELECT RAISE(ABORT,'immutable exit protection level'); END;
CREATE TRIGGER IF NOT EXISTS exit_spread_first_sample BEFORE UPDATE OF held,matched ON exit_spread_levels
WHEN (OLD.held IS NOT NULL AND OLD.held IS NOT NEW.held) OR (OLD.matched IS NOT NULL AND OLD.matched IS NOT NEW.matched)
BEGIN SELECT RAISE(ABORT,'immutable first protected observation'); END;
CREATE INDEX IF NOT EXISTS exit_spread_command ON commands(uid,json_extract(result,'$.id')) WHERE json_type(result,'$.exitProtection')='object';

-- A mixed-version writer must preserve the price pair even when only the other source changed.
-- The single SQLite writer consumes the permit in the same transaction as the incoming price.
CREATE TABLE IF NOT EXISTS exit_spread_intake(
 slot INTEGER PRIMARY KEY CHECK(slot=1), symbol TEXT NOT NULL, source TEXT NOT NULL,
 marker TEXT NOT NULL, price INTEGER NOT NULL
);
CREATE VIEW IF NOT EXISTS exit_spread_markets AS
 SELECT symbol FROM exit_spread_levels WHERE active=1
 UNION ALL SELECT symbol FROM exit_spread_levels WHERE active=2;
CREATE TRIGGER IF NOT EXISTS exit_spread_trade_writer BEFORE INSERT ON fills
WHEN NEW.venue='perp' AND NOT EXISTS(SELECT 1 FROM exit_spread_intake WHERE symbol=NEW.symbol AND source='contract' AND marker=NEW.buy AND price=NEW.price)
 AND EXISTS(SELECT 1 FROM exit_spread_markets WHERE symbol=NEW.symbol)
BEGIN SELECT RAISE(ABORT,'this market requires a price-protection-aware matching engine'); END;
CREATE TRIGGER IF NOT EXISTS exit_spread_trade_consumed AFTER INSERT ON fills WHEN NEW.venue='perp' BEGIN
 DELETE FROM exit_spread_intake WHERE slot=1 AND symbol=NEW.symbol AND source='contract' AND marker=NEW.buy;
END;
CREATE TRIGGER IF NOT EXISTS exit_spread_mark_writer BEFORE INSERT ON mark_samples
WHEN NOT EXISTS(SELECT 1 FROM exit_spread_intake WHERE symbol=NEW.symbol AND source='mark' AND marker=CAST(NEW.observed_ms AS TEXT) AND price=NEW.price)
 AND EXISTS(SELECT 1 FROM exit_spread_markets WHERE symbol=NEW.symbol)
BEGIN SELECT RAISE(ABORT,'this market requires a price-protection-aware quote processor'); END;
CREATE TRIGGER IF NOT EXISTS exit_spread_mark_consumed AFTER INSERT ON mark_samples BEGIN
 DELETE FROM exit_spread_intake WHERE slot=1 AND symbol=NEW.symbol AND source='mark' AND marker=CAST(NEW.observed_ms AS TEXT);
END;

-- Clearing can outlive the quote transaction. After a market first enrolls a protected exit,
-- only a compatible worker can commit a slice, even if the slice consumed the final active leg.
CREATE INDEX IF NOT EXISTS exit_spread_enrolled_market ON exit_spread_levels(symbol);
CREATE TRIGGER IF NOT EXISTS exit_spread_clearing_writer BEFORE UPDATE OF stage,slices ON perp_risk_runs
WHEN NOT EXISTS(SELECT 1 FROM exit_spread_intake WHERE slot=1 AND source='clearing' AND marker=CAST(NEW.seq AS TEXT) AND symbol=NEW.symbol)
 AND EXISTS(SELECT 1 FROM exit_spread_levels WHERE symbol=NEW.symbol)
BEGIN SELECT RAISE(ABORT,'this market requires a price-protection-aware clearing worker'); END;
CREATE TRIGGER IF NOT EXISTS exit_spread_clearing_consumed AFTER UPDATE OF stage,slices ON perp_risk_runs BEGIN
 DELETE FROM exit_spread_intake WHERE slot=1 AND source='clearing' AND marker=CAST(NEW.seq AS TEXT);
END;
