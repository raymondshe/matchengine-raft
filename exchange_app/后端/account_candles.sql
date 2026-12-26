-- Each entry belongs to one real side of one executed order. The time index is independent
-- of the account's recent-order list and of other users trading in the same candle.
CREATE TABLE IF NOT EXISTS account_ticks(
 uid TEXT NOT NULL,wallet TEXT NOT NULL,symbol TEXT NOT NULL,created INTEGER NOT NULL,seq INTEGER NOT NULL,
 side TEXT NOT NULL,quantity INTEGER NOT NULL,quote_hi INTEGER NOT NULL,quote_lo INTEGER NOT NULL,
 PRIMARY KEY(uid,wallet,symbol,side,created,seq)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS account_ticks_fill ON account_ticks(seq);
CREATE TABLE IF NOT EXISTS account_candle_parts(
 uid TEXT NOT NULL,wallet TEXT NOT NULL,symbol TEXT NOT NULL,span INTEGER NOT NULL,opened INTEGER NOT NULL,
 side TEXT NOT NULL,trades INTEGER NOT NULL CHECK(typeof(trades)='integer' AND trades>0),
 volume_hi INTEGER NOT NULL CHECK(typeof(volume_hi)='integer' AND volume_hi>=0),
 volume_lo INTEGER NOT NULL CHECK(typeof(volume_lo)='integer' AND volume_lo>=0 AND volume_lo<1000000000000000000),
 quote_hi INTEGER NOT NULL CHECK(typeof(quote_hi)='integer' AND quote_hi>=0),
 quote_lo INTEGER NOT NULL CHECK(typeof(quote_lo)='integer' AND quote_lo>=0 AND quote_lo<1000000000000000000),
 PRIMARY KEY(uid,wallet,symbol,span,opened,side)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS account_chart_versions(
 uid TEXT NOT NULL,wallet TEXT NOT NULL,symbol TEXT NOT NULL,revision INTEGER NOT NULL,
 PRIMARY KEY(uid,wallet,symbol)
) WITHOUT ROWID;
CREATE VIEW IF NOT EXISTS account_tick_input AS
 SELECT o.uid,o.wallet,t.symbol,t.created,t.seq,o.side,t.quantity,t.quote_hi,t.quote_lo
 FROM fill_bar_ticks t JOIN fills f ON f.seq=t.seq
 JOIN orders o ON o.id IN (f.buy,f.sell) AND o.venue=t.venue AND o.symbol=t.symbol
 AND ((o.side='buy' AND o.id=f.buy) OR (o.side='sell' AND o.id=f.sell));

CREATE TRIGGER IF NOT EXISTS account_tick_add AFTER INSERT ON account_ticks BEGIN
 INSERT INTO account_candle_parts
 SELECT NEW.uid,NEW.wallet,NEW.symbol,span,NEW.created/span*span,NEW.side,1,
  NEW.quantity/1000000000000000000,NEW.quantity%1000000000000000000,NEW.quote_hi,NEW.quote_lo
 FROM fill_bar_spans WHERE true
 ON CONFLICT(uid,wallet,symbol,span,opened,side) DO UPDATE SET
  trades=trades+1,
  volume_hi=volume_hi+excluded.volume_hi+(volume_lo+excluded.volume_lo)/1000000000000000000,
  volume_lo=(volume_lo+excluded.volume_lo)%1000000000000000000,
  quote_hi=quote_hi+excluded.quote_hi+(quote_lo+excluded.quote_lo)/1000000000000000000,
  quote_lo=(quote_lo+excluded.quote_lo)%1000000000000000000;
 INSERT INTO account_chart_versions VALUES(NEW.uid,NEW.wallet,NEW.symbol,1)
 ON CONFLICT(uid,wallet,symbol) DO UPDATE SET revision=revision+1;
END;
CREATE VIEW IF NOT EXISTS account_part_remove(uid,wallet,symbol,span,opened,side,quantity,quote_hi,quote_lo)
 AS SELECT NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL WHERE 0;
CREATE TRIGGER IF NOT EXISTS account_part_subtract INSTEAD OF INSERT ON account_part_remove BEGIN
 DELETE FROM account_candle_parts WHERE (uid,wallet,symbol,span,opened,side)=(NEW.uid,NEW.wallet,NEW.symbol,NEW.span,NEW.opened,NEW.side) AND trades=1;
 UPDATE account_candle_parts SET trades=trades-1,
  volume_hi=volume_hi-NEW.quantity/1000000000000000000-(volume_lo<NEW.quantity%1000000000000000000),
  volume_lo=(volume_lo-NEW.quantity%1000000000000000000+1000000000000000000)%1000000000000000000,
  quote_hi=quote_hi-NEW.quote_hi-(quote_lo<NEW.quote_lo),
  quote_lo=(quote_lo-NEW.quote_lo+1000000000000000000)%1000000000000000000
 WHERE (uid,wallet,symbol,span,opened,side)=(NEW.uid,NEW.wallet,NEW.symbol,NEW.span,NEW.opened,NEW.side);
END;
CREATE TRIGGER IF NOT EXISTS account_tick_remove AFTER DELETE ON account_ticks BEGIN
 INSERT INTO account_part_remove SELECT OLD.uid,OLD.wallet,OLD.symbol,span,OLD.created/span*span,OLD.side,OLD.quantity,OLD.quote_hi,OLD.quote_lo FROM fill_bar_spans;
 INSERT INTO account_chart_versions VALUES(OLD.uid,OLD.wallet,OLD.symbol,1)
 ON CONFLICT(uid,wallet,symbol) DO UPDATE SET revision=revision+1;
END;
CREATE TRIGGER IF NOT EXISTS account_fill_add AFTER INSERT ON fills BEGIN
 INSERT INTO account_ticks SELECT * FROM account_tick_input WHERE seq=NEW.seq;
END;
CREATE TRIGGER IF NOT EXISTS account_fill_remove AFTER DELETE ON fills BEGIN
 DELETE FROM account_ticks WHERE seq=OLD.seq;
END;
CREATE TRIGGER IF NOT EXISTS account_fill_correct AFTER UPDATE ON fills BEGIN
 DELETE FROM account_ticks WHERE seq=OLD.seq;
 INSERT INTO account_ticks SELECT * FROM account_tick_input WHERE seq=NEW.seq;
END;

-- Order accept/cancel can move a working price line without creating an execution.
CREATE TRIGGER IF NOT EXISTS account_order_working AFTER INSERT ON orders WHEN NEW.state='open' BEGIN
 INSERT INTO account_chart_versions VALUES(NEW.uid,NEW.wallet,NEW.symbol,1)
 ON CONFLICT(uid,wallet,symbol) DO UPDATE SET revision=revision+1;
END;
CREATE TRIGGER IF NOT EXISTS account_order_cancelled AFTER UPDATE OF state,price ON orders
WHEN (OLD.state='open' AND NEW.state='cancelled') OR (NEW.state='open' AND NEW.price<>OLD.price) BEGIN
 INSERT INTO account_chart_versions VALUES(NEW.uid,NEW.wallet,NEW.symbol,1)
 ON CONFLICT(uid,wallet,symbol) DO UPDATE SET revision=revision+1;
END;
-- Ownership is immutable through normal commands. Restore the derived rows if an imported
-- order is repaired so that an earlier owner cannot retain access to its executions.
CREATE TRIGGER IF NOT EXISTS account_order_correct AFTER UPDATE OF uid,wallet,symbol,venue,side ON orders
WHEN (OLD.uid,OLD.wallet,OLD.symbol,OLD.venue,OLD.side)<>(NEW.uid,NEW.wallet,NEW.symbol,NEW.venue,NEW.side) BEGIN
 DELETE FROM account_ticks WHERE seq IN (SELECT seq FROM fills WHERE buy=NEW.id OR sell=NEW.id);
 INSERT INTO account_ticks SELECT * FROM account_tick_input WHERE seq IN (SELECT seq FROM fills WHERE buy=NEW.id OR sell=NEW.id);
END;
CREATE TRIGGER IF NOT EXISTS account_working_scope_move AFTER UPDATE OF uid,wallet,symbol,venue,side,intent ON orders
WHEN (OLD.state='open' OR NEW.state='open') AND
 (OLD.uid,OLD.wallet,OLD.symbol,OLD.venue,OLD.side,OLD.intent)<>(NEW.uid,NEW.wallet,NEW.symbol,NEW.venue,NEW.side,NEW.intent) BEGIN
 INSERT INTO account_chart_versions
 SELECT OLD.uid,OLD.wallet,OLD.symbol,1 WHERE OLD.state='open'
 UNION SELECT NEW.uid,NEW.wallet,NEW.symbol,1 WHERE NEW.state='open'
 ON CONFLICT(uid,wallet,symbol) DO UPDATE SET revision=revision+1;
END;
CREATE TRIGGER IF NOT EXISTS account_working_deleted AFTER DELETE ON orders WHEN OLD.state='open' BEGIN
 INSERT INTO account_chart_versions VALUES(OLD.uid,OLD.wallet,OLD.symbol,1)
 ON CONFLICT(uid,wallet,symbol) DO UPDATE SET revision=revision+1;
END;
