-- Each row describes one decision at the head of the price-time queue. All amounts
-- are scaled integers. An ordinary fill never references this table.
CREATE TABLE IF NOT EXISTS prevented_matches(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, uid TEXT NOT NULL REFERENCES users(id),
 venue TEXT NOT NULL, symbol TEXT NOT NULL, mode TEXT NOT NULL,
 taker TEXT NOT NULL REFERENCES orders(id), maker TEXT NOT NULL REFERENCES orders(id),
 price INTEGER NOT NULL CHECK(price>0),taker_limit INTEGER NOT NULL CHECK(taker_limit>0), taker_left INTEGER NOT NULL CHECK(taker_left>0),
 maker_left INTEGER NOT NULL CHECK(maker_left>0),
 taker_removed INTEGER NOT NULL CHECK(taker_removed BETWEEN 0 AND taker_left),
 maker_removed INTEGER NOT NULL CHECK(maker_removed BETWEEN 0 AND maker_left),
 taker_held INTEGER NOT NULL CHECK(taker_held>=0), maker_held INTEGER NOT NULL CHECK(maker_held>=0),
 taker_released INTEGER NOT NULL CHECK(taker_released>=0), maker_released INTEGER NOT NULL CHECK(maker_released>=0),
 taker_loan TEXT UNIQUE REFERENCES margin_loan_events(reference), maker_loan TEXT UNIQUE REFERENCES margin_loan_events(reference),
 oco TEXT REFERENCES spot_plans(id), oco_released INTEGER NOT NULL CHECK(oco_released>=0), created_ms INTEGER NOT NULL,
 CHECK(taker<>maker), CHECK(oco IS NOT NULL OR oco_released=0),
 CHECK((mode='EXPIRE_MAKER' AND maker_removed=maker_left AND taker_removed=0) OR
       (mode='EXPIRE_TAKER' AND taker_removed=taker_left AND maker_removed=0) OR
       (mode='EXPIRE_BOTH' AND taker_removed=taker_left AND maker_removed=maker_left) OR
       (mode='DECREMENT' AND venue='spot' AND taker_removed=min(taker_left,maker_left) AND maker_removed=taker_removed))
);
CREATE INDEX IF NOT EXISTS prevented_owner ON prevented_matches(uid,seq DESC);
CREATE INDEX IF NOT EXISTS prevented_taker ON prevented_matches(taker,seq DESC);
CREATE INDEX IF NOT EXISTS prevented_maker ON prevented_matches(maker,seq DESC);
CREATE INDEX IF NOT EXISTS prevented_journal ON movements(ref,reason) WHERE reason IN ('自成交保护退回新单冻结','自成交保护退回挂单冻结','自成交保护退回条件冻结');
CREATE TRIGGER IF NOT EXISTS account_stp_changed AFTER UPDATE OF stp_prevented ON orders
WHEN NEW.stp_prevented<>OLD.stp_prevented BEGIN
 INSERT INTO account_chart_versions VALUES(NEW.uid,NEW.wallet,NEW.symbol,1)
 ON CONFLICT(uid,wallet,symbol) DO UPDATE SET revision=revision+1;
END;

-- Each row is one full release of an ordinary spot maker. The matcher submits only
-- a contiguous prefix of the price-time queue. The trigger keeps the running
-- wallet balances and one movement and receipt per maker, even inside a batch.
CREATE VIEW IF NOT EXISTS stp_spot_maker_expirations
 (event,owner,symbol,taker,taker_limit,taker_left,taker_held,maker,price,maker_left,maker_held,asset,created_ms)
 AS SELECT NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL,NULL WHERE 0;
CREATE TRIGGER IF NOT EXISTS stp_release_spot_maker INSTEAD OF INSERT ON stp_spot_maker_expirations BEGIN
 UPDATE orders SET remaining=0,reserve=0,state='expired_in_match',stp_prevented=stp_prevented+NEW.maker_left
 WHERE id=NEW.maker AND uid=NEW.owner AND symbol=NEW.symbol AND venue='spot' AND wallet='spot'
   AND state='open' AND borrow_reserve=0 AND remaining=NEW.maker_left AND price=NEW.price
   AND reserve=NEW.maker_held AND reserve>0 AND NEW.asset=CASE side WHEN 'buy' THEN 'USDT' ELSE symbol END;
 SELECT CASE WHEN changes()<>1 THEN RAISE(ABORT,'spot maker reserve changed') END;
 UPDATE wallets SET free=free+NEW.maker_held,held=held-NEW.maker_held
 WHERE uid=NEW.owner AND wallet='spot' AND asset=NEW.asset AND held>=NEW.maker_held
   AND free<=9223372036854775807-NEW.maker_held;
 SELECT CASE WHEN changes()<>1 THEN RAISE(ABORT,'spot maker refund exceeds wallet bounds') END;
 INSERT INTO movements(ref,uid,wallet,asset,free_delta,held_delta,free_after,held_after,reason,created)
 SELECT NEW.event,NEW.owner,'spot',NEW.asset,NEW.maker_held,-NEW.maker_held,free,held,'自成交保护退回挂单冻结',NEW.created_ms/1000
 FROM wallets WHERE uid=NEW.owner AND wallet='spot' AND asset=NEW.asset;
 INSERT INTO prevented_matches(id,uid,venue,symbol,mode,taker,maker,price,taker_limit,taker_left,maker_left,
   taker_removed,maker_removed,taker_held,maker_held,taker_released,maker_released,oco_released,created_ms)
 VALUES(NEW.event,NEW.owner,'spot',NEW.symbol,'EXPIRE_MAKER',NEW.taker,NEW.maker,NEW.price,NEW.taker_limit,
   NEW.taker_left,NEW.maker_left,0,NEW.maker_left,NEW.taker_held,NEW.maker_held,0,NEW.maker_held,0,NEW.created_ms);
END;
