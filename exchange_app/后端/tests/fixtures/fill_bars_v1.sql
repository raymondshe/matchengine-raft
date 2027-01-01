CREATE TABLE IF NOT EXISTS fill_bars(
 venue TEXT NOT NULL, symbol TEXT NOT NULL, span INTEGER NOT NULL, opened INTEGER NOT NULL,
 first_time INTEGER NOT NULL, first_seq INTEGER NOT NULL, last_time INTEGER NOT NULL, last_seq INTEGER NOT NULL,
 open INTEGER NOT NULL, high INTEGER NOT NULL, low INTEGER NOT NULL, close INTEGER NOT NULL,
 volume_hi INTEGER NOT NULL CHECK(typeof(volume_hi)='integer' AND volume_hi>=0),
 volume_lo INTEGER NOT NULL CHECK(volume_lo>=0 AND volume_lo<1000000000000000000),
 PRIMARY KEY(venue,symbol,span,opened)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS fill_bar_version(version INTEGER PRIMARY KEY);
CREATE VIEW IF NOT EXISTS fill_bar_spans(span) AS VALUES (1),(60),(3600),(86400);

-- Append, legacy import and historical corrections share the exact same aggregation.
CREATE VIEW IF NOT EXISTS fill_bar_input(venue,symbol,span,opened,stamp,seq,price,quantity)
 AS SELECT NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL WHERE 0;
CREATE TRIGGER IF NOT EXISTS fill_bar_merge INSTEAD OF INSERT ON fill_bar_input BEGIN
 INSERT INTO fill_bars VALUES(NEW.venue,NEW.symbol,NEW.span,NEW.opened,
  NEW.stamp,NEW.seq,NEW.stamp,NEW.seq,NEW.price,NEW.price,NEW.price,NEW.price,
  NEW.quantity/1000000000000000000,NEW.quantity%1000000000000000000)
 ON CONFLICT(venue,symbol,span,opened) DO UPDATE SET
  open=CASE WHEN (excluded.first_time,excluded.first_seq)<(first_time,first_seq) THEN excluded.open ELSE open END,
  first_seq=CASE WHEN (excluded.first_time,excluded.first_seq)<(first_time,first_seq) THEN excluded.first_seq ELSE first_seq END,
  first_time=min(first_time,excluded.first_time),
  close=CASE WHEN (excluded.last_time,excluded.last_seq)>(last_time,last_seq) THEN excluded.close ELSE close END,
  last_seq=CASE WHEN (excluded.last_time,excluded.last_seq)>(last_time,last_seq) THEN excluded.last_seq ELSE last_seq END,
  last_time=max(last_time,excluded.last_time),
  high=max(high,excluded.high), low=min(low,excluded.low),
  volume_hi=volume_hi+excluded.volume_hi+(volume_lo+excluded.volume_lo)/1000000000000000000,
  volume_lo=(volume_lo+excluded.volume_lo)%1000000000000000000;
END;
CREATE TRIGGER IF NOT EXISTS fill_bar_insert AFTER INSERT ON fills BEGIN
 INSERT INTO fill_bar_input SELECT NEW.venue,NEW.symbol,span,NEW.created/span*span,
  NEW.created,NEW.seq,NEW.price,NEW.quantity FROM fill_bar_spans;
END;

-- Commercial fills are appended. If a ledger is restored or corrected in place,
-- rebuild just the affected market and buckets, including disappearing extrema.
CREATE VIEW IF NOT EXISTS fill_bar_rebuild(venue,symbol,span,opened)
 AS SELECT NULL,NULL,NULL,NULL WHERE 0;
CREATE TRIGGER IF NOT EXISTS fill_bar_rebuild_one INSTEAD OF INSERT ON fill_bar_rebuild BEGIN
 DELETE FROM fill_bars WHERE venue=NEW.venue AND symbol=NEW.symbol AND span=NEW.span AND opened=NEW.opened;
 INSERT INTO fill_bar_input SELECT NEW.venue,NEW.symbol,NEW.span,NEW.opened,
  created,seq,price,quantity FROM fills WHERE venue=NEW.venue AND symbol=NEW.symbol
  AND created>=NEW.opened AND created<NEW.opened+NEW.span;
END;
CREATE TRIGGER IF NOT EXISTS fill_bar_delete AFTER DELETE ON fills BEGIN
 INSERT INTO fill_bar_rebuild SELECT OLD.venue,OLD.symbol,span,OLD.created/span*span FROM fill_bar_spans;
END;
CREATE TRIGGER IF NOT EXISTS fill_bar_update AFTER UPDATE OF venue,symbol,created,seq,price,quantity ON fills BEGIN
 INSERT INTO fill_bar_rebuild SELECT OLD.venue,OLD.symbol,span,OLD.created/span*span FROM fill_bar_spans
  UNION SELECT NEW.venue,NEW.symbol,span,NEW.created/span*span FROM fill_bar_spans;
END;
