-- Policy changes and flow events are append-only. The high-water mark in a
-- policy orders it relative to every payment/hold, including same-second races.
CREATE TABLE IF NOT EXISTS outbound_rules(
 seq INTEGER PRIMARY KEY,id TEXT NOT NULL UNIQUE,uid TEXT NOT NULL REFERENCES users,revision INTEGER NOT NULL CHECK(revision>0),
 asset TEXT NOT NULL CHECK(asset IN('ALL','USDT','BTC','ETH','BNB','SOL')),action TEXT NOT NULL CHECK(action IN('lock','limit','cancel')),
 prior INTEGER,amount INTEGER,starts INTEGER NOT NULL,ends INTEGER NOT NULL DEFAULT 0,
 created INTEGER NOT NULL,after_event INTEGER NOT NULL CHECK(after_event>=0),
 nonce TEXT NOT NULL,fingerprint TEXT NOT NULL CHECK(length(fingerprint)=64),challenge TEXT NOT NULL UNIQUE,
 generation INTEGER NOT NULL CHECK(generation>0),factor INTEGER NOT NULL CHECK(factor IN(0,1)),request TEXT NOT NULL CHECK(json_valid(request)),
 UNIQUE(uid,revision),UNIQUE(uid,nonce),
 CHECK((asset='ALL')=(action='lock')),
 CHECK((amount IS NULL OR (typeof(amount)='integer' AND amount BETWEEN 0 AND 100000000000000000))
 AND (prior IS NULL OR (typeof(prior)='integer' AND prior BETWEEN 0 AND 100000000000000000))),
 CHECK((action='lock' AND starts=created AND ends BETWEEN created+86400 AND created+604800 AND (ends-created)%86400=0 AND amount IS NULL AND prior IS NULL)
 OR (action<>'lock' AND ends=0 AND starts IN(created,created+86400)))
);
CREATE INDEX IF NOT EXISTS outbound_rule_scope ON outbound_rules(uid,asset,seq DESC);
CREATE TABLE IF NOT EXISTS outbound_void(
 uid TEXT NOT NULL REFERENCES users,nonce TEXT NOT NULL,fingerprint TEXT NOT NULL,created INTEGER NOT NULL,
 PRIMARY KEY(uid,nonce)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS outbound_events(
 seq INTEGER PRIMARY KEY,uid TEXT NOT NULL REFERENCES users,asset TEXT NOT NULL,quantity INTEGER NOT NULL CHECK(typeof(quantity)='integer' AND quantity>0),
 kind TEXT NOT NULL CHECK(kind IN ('withdrawal','pay','c2c')),ref TEXT NOT NULL,phase TEXT NOT NULL CHECK(phase IN ('hold','settled','released')),
 at INTEGER NOT NULL,legacy INTEGER NOT NULL DEFAULT 0 CHECK(legacy IN (0,1)),UNIQUE(kind,ref,phase)
);
CREATE UNIQUE INDEX IF NOT EXISTS outbound_finish_once ON outbound_events(kind,ref) WHERE phase<>'hold';
CREATE INDEX IF NOT EXISTS outbound_by_time ON outbound_events(uid,asset,phase,at);
CREATE INDEX IF NOT EXISTS outbound_detail ON outbound_events(uid,asset,seq);
CREATE INDEX IF NOT EXISTS outbound_actor ON outbound_events(uid,seq);

CREATE VIEW IF NOT EXISTS outbound_latest AS
 SELECT r.*, CASE WHEN r.starts>unixepoch() THEN r.prior ELSE r.amount END AS cap
 FROM outbound_rules r WHERE r.seq=(SELECT s.seq FROM outbound_rules s WHERE s.uid=r.uid AND s.asset=r.asset ORDER BY s.seq DESC LIMIT 1);
CREATE VIEW IF NOT EXISTS outbound_live AS
 SELECT e.* FROM outbound_events e WHERE e.phase='hold' AND NOT EXISTS(
 SELECT 1 FROM outbound_events x WHERE x.ref=e.ref AND x.kind=e.kind AND x.phase<>'hold')
 UNION ALL
 SELECT e.* FROM outbound_events e WHERE e.phase='settled' AND e.at>unixepoch()-86400;
-- Split the sum into whole and fractional units so a very active account
-- cannot overflow SUM before a low cap can be applied. No REAL arithmetic.
CREATE VIEW IF NOT EXISTS outbound_room AS
 SELECT r.uid,r.asset,MAX(0,r.cap-COALESCE((
   SELECT CASE WHEN SUM(x.quantity/100000000)>=1000000000 THEN 100000000000000000
   ELSE SUM(x.quantity/100000000)*100000000+SUM(x.quantity%100000000) END
   FROM outbound_live x WHERE x.uid=r.uid AND x.asset=r.asset),0)) AS room
 FROM outbound_latest r WHERE r.asset<>'ALL' AND r.cap IS NOT NULL;
CREATE VIEW IF NOT EXISTS outbound_ads AS
 SELECT a.rowid AS rowid,a.id,a.owner,a.side,a.price,a.minimum,a.maximum,a.method,a.payinfo,a.active,a.created,
 CASE WHEN a.side='sell' THEN MIN(a.remaining,COALESCE((SELECT room/100*100 FROM outbound_room WHERE uid=a.owner AND asset='USDT'),a.remaining)) ELSE a.remaining END AS remaining
 FROM c2c_executable_ads a WHERE a.side<>'sell' OR (
 NOT EXISTS(SELECT 1 FROM outbound_latest l WHERE l.uid=a.owner AND l.asset='ALL' AND l.ends>unixepoch()) AND
 NOT EXISTS(SELECT 1 FROM outbound_room r WHERE r.uid=a.owner AND r.asset='USDT' AND r.room<a.minimum));

CREATE TRIGGER IF NOT EXISTS outbound_rule_link BEFORE INSERT ON outbound_rules
 WHEN NEW.revision<>COALESCE((SELECT MAX(revision) FROM outbound_rules WHERE uid=NEW.uid),0)+1
 OR NEW.after_event<>COALESCE((SELECT MAX(seq) FROM outbound_events),0)
 OR EXISTS(SELECT 1 FROM outbound_void v WHERE v.uid=NEW.uid AND v.nonce=NEW.nonce)
 OR NOT EXISTS(SELECT 1 FROM email_challenges e WHERE e.id=NEW.challenge AND e.uid=NEW.uid AND e.status='used' AND e.purpose='outbound_rule' AND e.generation=NEW.generation)
 BEGIN SELECT RAISE(ABORT,'outbound proof mismatch'); END;
CREATE TRIGGER IF NOT EXISTS outbound_rule_fixed BEFORE UPDATE ON outbound_rules BEGIN SELECT RAISE(ABORT,'outbound policy immutable'); END;
CREATE TRIGGER IF NOT EXISTS outbound_rule_keep BEFORE DELETE ON outbound_rules BEGIN SELECT RAISE(ABORT,'outbound policy retained'); END;
CREATE TRIGGER IF NOT EXISTS outbound_void_fixed BEFORE UPDATE ON outbound_void BEGIN SELECT RAISE(ABORT,'outbound void immutable'); END;
CREATE TRIGGER IF NOT EXISTS outbound_void_keep BEFORE DELETE ON outbound_void BEGIN SELECT RAISE(ABORT,'outbound void retained'); END;
CREATE TRIGGER IF NOT EXISTS outbound_event_fixed BEFORE UPDATE ON outbound_events BEGIN SELECT RAISE(ABORT,'outbound event immutable'); END;
CREATE TRIGGER IF NOT EXISTS outbound_event_keep BEFORE DELETE ON outbound_events BEGIN SELECT RAISE(ABORT,'outbound event retained'); END;
CREATE TRIGGER IF NOT EXISTS outbound_authorize BEFORE INSERT ON outbound_events
 WHEN NEW.legacy=0 AND (NEW.phase='hold' OR NEW.kind='pay') AND
 (EXISTS(SELECT 1 FROM outbound_latest i WHERE i.uid=NEW.uid AND i.asset='ALL' AND i.ends>unixepoch())
 OR EXISTS(SELECT 1 FROM outbound_room r WHERE r.uid=NEW.uid AND r.asset=NEW.asset AND r.room<NEW.quantity))
 BEGIN SELECT RAISE(ABORT,'outbound policy'); END;
CREATE TRIGGER IF NOT EXISTS outbound_c2c AFTER INSERT ON p2p_orders BEGIN
 INSERT INTO outbound_events(uid,asset,quantity,kind,ref,phase,at) VALUES(NEW.seller,'USDT',NEW.quantity,'c2c',NEW.id,'hold',unixepoch());
END;
CREATE TRIGGER IF NOT EXISTS outbound_c2c_finish AFTER UPDATE OF state ON p2p_orders
 WHEN OLD.state IN('pending','paid','disputed') AND NEW.state IN('filled','cancelled','refunded','expired') BEGIN
 INSERT INTO outbound_events(uid,asset,quantity,kind,ref,phase,at) VALUES(NEW.seller,'USDT',NEW.quantity,'c2c',NEW.id,CASE WHEN NEW.state='filled' THEN 'settled' ELSE 'released' END,unixepoch());
END;
CREATE TRIGGER IF NOT EXISTS outbound_pay AFTER INSERT ON pay_receipts BEGIN
 INSERT INTO outbound_events(uid,asset,quantity,kind,ref,phase,at) SELECT NEW.sender,asset,amount,'pay',NEW.id,'settled',NEW.created FROM pay_requests WHERE id=NEW.id;
END;
-- Use the original posting time even if a later chain recheck updates the withdrawal.
CREATE TRIGGER IF NOT EXISTS outbound_chain AFTER INSERT ON movements
 WHEN NEW.wallet='funding' AND NEW.reason='链上提币申请' BEGIN
 INSERT INTO outbound_events(uid,asset,quantity,kind,ref,phase,at) VALUES(NEW.uid,NEW.asset,-NEW.free_delta,'withdrawal',NEW.ref,'hold',NEW.created);
END;
CREATE TRIGGER IF NOT EXISTS outbound_chain_finish AFTER INSERT ON movements
 WHEN NEW.wallet='withdrawal' AND NEW.reason IN('链上提币最终到账','解除提币占用') BEGIN
 INSERT INTO outbound_events(uid,asset,quantity,kind,ref,phase,at) VALUES(NEW.uid,NEW.asset,-NEW.held_delta,'withdrawal',NEW.ref,CASE WHEN NEW.reason='链上提币最终到账' THEN 'settled' ELSE 'released' END,NEW.created);
END;
CREATE TABLE IF NOT EXISTS outbound_migration(
 id INTEGER PRIMARY KEY CHECK(id=1),last_legacy INTEGER NOT NULL CHECK(last_legacy>=0)
);
CREATE TRIGGER IF NOT EXISTS outbound_boundary_fixed BEFORE UPDATE ON outbound_migration BEGIN SELECT RAISE(ABORT,'outbound migration immutable'); END;
CREATE TRIGGER IF NOT EXISTS outbound_boundary_keep BEFORE DELETE ON outbound_migration BEGIN SELECT RAISE(ABORT,'outbound migration retained'); END;
CREATE TRIGGER IF NOT EXISTS outbound_boundary_check BEFORE INSERT ON outbound_events WHEN NEW.legacy=1 AND EXISTS(SELECT 1 FROM outbound_migration) BEGIN SELECT RAISE(ABORT,'outbound migration closed'); END;
