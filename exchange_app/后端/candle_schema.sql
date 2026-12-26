CREATE TABLE IF NOT EXISTS fill_bars(
 venue TEXT NOT NULL, symbol TEXT NOT NULL, span INTEGER NOT NULL, opened INTEGER NOT NULL,
 aggressor INTEGER NOT NULL CHECK(aggressor IN (-1,0,1)),
 first_time INTEGER NOT NULL, first_seq INTEGER NOT NULL, last_time INTEGER NOT NULL, last_seq INTEGER NOT NULL,
 open INTEGER NOT NULL, high INTEGER NOT NULL, low INTEGER NOT NULL, close INTEGER NOT NULL,
 trades INTEGER NOT NULL CHECK(typeof(trades)='integer' AND trades>0),
 volume_hi INTEGER NOT NULL CHECK(typeof(volume_hi)='integer' AND volume_hi>=0),
 volume_lo INTEGER NOT NULL CHECK(typeof(volume_lo)='integer' AND volume_lo>=0 AND volume_lo<1000000000000000000),
 quote_hi INTEGER NOT NULL CHECK(typeof(quote_hi)='integer' AND quote_hi>=0),
 quote_lo INTEGER NOT NULL CHECK(typeof(quote_lo)='integer' AND quote_lo>=0 AND quote_lo<1000000000000000000),
 PRIMARY KEY(venue,symbol,span,opened,aggressor)
) WITHOUT ROWID;
CREATE VIEW IF NOT EXISTS fill_bar_spans(span) AS VALUES (1),(60),(3600),(86400);

-- Legacy matches put the incoming order after the resting order in the same transaction.
-- Unattributable imported fills still contribute to volume, turnover and trade count.
-- Compute floor(quantity * price / 10^8) per fill. SQLite changes an overflowing
-- integer product to REAL, so split both operands into base-10^8 digits before multiplying.
CREATE VIEW IF NOT EXISTS fill_bar_ticks AS
 WITH digits AS (
  SELECT f.seq,f.venue,f.symbol,f.created,f.price,f.quantity,
   CASE WHEN f.taker_side='buy' THEN 1 WHEN f.taker_side='sell' THEN -1
    WHEN b.side='buy' AND s.side='sell' AND b.venue=f.venue AND s.venue=f.venue
    AND b.symbol=f.symbol AND s.symbol=f.symbol THEN CASE WHEN b.seq>s.seq THEN 1 ELSE -1 END ELSE 0 END aggressor,
   f.quantity%100000000 q0, (f.quantity/100000000)%100000000 q1, f.quantity/10000000000000000 q2,
   f.price%100000000 p0, (f.price/100000000)%100000000 p1, f.price/10000000000000000 p2
  FROM fills f LEFT JOIN orders b ON f.taker_side IS NULL AND b.id=f.buy
               LEFT JOIN orders s ON f.taker_side IS NULL AND s.id=f.sell
 ), units AS (
  SELECT *, q1*p0+q0*p1+q0*p0/100000000 AS units_part FROM digits
 ), middle AS (
  SELECT *, q2*p0+q1*p1+q0*p2+units_part/100000000 AS middle_part FROM units
 ), upper_part AS (
  SELECT *, q2*p2*100000000+q2*p1+q1*p2+middle_part/100000000 AS upper_digits FROM middle
 )
 SELECT seq,venue,symbol,created,price,quantity,aggressor,upper_digits/100 AS quote_hi,
  (upper_digits%100)*10000000000000000+(middle_part%100000000)*100000000+units_part%100000000 AS quote_lo
 FROM upper_part;

CREATE VIEW IF NOT EXISTS fill_bar_input(venue,symbol,span,opened,stamp,seq,price,quantity,aggressor,quote_hi,quote_lo)
 AS SELECT NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL WHERE 0;
CREATE TRIGGER IF NOT EXISTS fill_bar_merge INSTEAD OF INSERT ON fill_bar_input BEGIN
 INSERT INTO fill_bars VALUES(NEW.venue,NEW.symbol,NEW.span,NEW.opened,NEW.aggressor,
  NEW.stamp,NEW.seq,NEW.stamp,NEW.seq,NEW.price,NEW.price,NEW.price,NEW.price,1,
  NEW.quantity/1000000000000000000,NEW.quantity%1000000000000000000,NEW.quote_hi,NEW.quote_lo)
 ON CONFLICT(venue,symbol,span,opened,aggressor) DO UPDATE SET
  open=CASE WHEN (excluded.first_time,excluded.first_seq)<(first_time,first_seq) THEN excluded.open ELSE open END,
  first_seq=CASE WHEN (excluded.first_time,excluded.first_seq)<(first_time,first_seq) THEN excluded.first_seq ELSE first_seq END,
  first_time=min(first_time,excluded.first_time),
  close=CASE WHEN (excluded.last_time,excluded.last_seq)>(last_time,last_seq) THEN excluded.close ELSE close END,
  last_seq=CASE WHEN (excluded.last_time,excluded.last_seq)>(last_time,last_seq) THEN excluded.last_seq ELSE last_seq END,
  last_time=max(last_time,excluded.last_time),
  high=max(high,excluded.high), low=min(low,excluded.low), trades=trades+1,
  volume_hi=volume_hi+excluded.volume_hi+(volume_lo+excluded.volume_lo)/1000000000000000000,
  volume_lo=(volume_lo+excluded.volume_lo)%1000000000000000000,
  quote_hi=quote_hi+excluded.quote_hi+(quote_lo+excluded.quote_lo)/1000000000000000000,
  quote_lo=(quote_lo+excluded.quote_lo)%1000000000000000000;
END;
CREATE TRIGGER IF NOT EXISTS fill_bar_insert AFTER INSERT ON fills BEGIN
 INSERT INTO fill_bar_input SELECT venue,symbol,span,created/span*span,created,seq,price,quantity,aggressor,quote_hi,quote_lo
  FROM fill_bar_ticks CROSS JOIN fill_bar_spans WHERE seq=NEW.seq;
END;

CREATE VIEW IF NOT EXISTS fill_bar_rebuild(venue,symbol,span,opened)
 AS SELECT NULL,NULL,NULL,NULL WHERE 0;
CREATE TRIGGER IF NOT EXISTS fill_bar_rebuild_one INSTEAD OF INSERT ON fill_bar_rebuild BEGIN
 DELETE FROM fill_bars WHERE venue=NEW.venue AND symbol=NEW.symbol AND span=NEW.span AND opened=NEW.opened;
 INSERT INTO fill_bar_input SELECT venue,symbol,NEW.span,NEW.opened,created,seq,price,quantity,aggressor,quote_hi,quote_lo
  FROM fill_bar_ticks WHERE venue=NEW.venue AND symbol=NEW.symbol AND created>=NEW.opened AND created<NEW.opened+NEW.span;
END;
CREATE TRIGGER IF NOT EXISTS fill_bar_delete AFTER DELETE ON fills BEGIN
 INSERT INTO fill_bar_rebuild SELECT OLD.venue,OLD.symbol,span,OLD.created/span*span FROM fill_bar_spans;
END;
CREATE TRIGGER IF NOT EXISTS fill_bar_update AFTER UPDATE OF venue,symbol,created,seq,price,quantity,buy,sell,taker_side ON fills BEGIN
 INSERT INTO fill_bar_rebuild SELECT OLD.venue,OLD.symbol,span,OLD.created/span*span FROM fill_bar_spans
  UNION SELECT NEW.venue,NEW.symbol,span,NEW.created/span*span FROM fill_bar_spans;
END;
