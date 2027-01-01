-- An instruction is for a single customer's original side of one isolated lot.
-- Cumulative spend survives closing the switch, changing the cap and re-enabling it.
CREATE TABLE IF NOT EXISTS perp_guard_rules(
 seq INTEGER PRIMARY KEY,id TEXT NOT NULL UNIQUE,uid TEXT NOT NULL REFERENCES users(id),
 contract TEXT NOT NULL REFERENCES contracts(id),symbol TEXT NOT NULL,side TEXT NOT NULL CHECK(side IN('long','short')),
 mode TEXT NOT NULL CHECK(mode IN('off','alert','auto')),cap INTEGER NOT NULL CHECK(cap>=0),
 keep_free INTEGER NOT NULL CHECK(keep_free>=0),used INTEGER NOT NULL CHECK(used>=0),
 previous INTEGER NOT NULL CHECK(previous>=0),quantity INTEGER NOT NULL CHECK(quantity>0),
 margin INTEGER NOT NULL CHECK(margin>=0),leverage INTEGER,entry INTEGER NOT NULL CHECK(entry>0),
 mark INTEGER,observed_ms INTEGER,created_ms INTEGER NOT NULL,nonce TEXT NOT NULL,revoked_ms INTEGER,
 UNIQUE(uid,nonce),UNIQUE(uid,contract,previous),
 CHECK((mode='auto' AND cap>used AND leverage IS NOT NULL) OR (mode!='auto' AND cap=0 AND keep_free=0)),
 CHECK(mode='off' OR (mark IS NOT NULL AND observed_ms IS NOT NULL AND mark>0))
) STRICT;
CREATE INDEX IF NOT EXISTS perp_guard_owner ON perp_guard_rules(uid,contract,seq DESC);
CREATE TABLE IF NOT EXISTS perp_guard_watch(
 contract TEXT NOT NULL REFERENCES contracts(id),uid TEXT NOT NULL REFERENCES users(id),rule INTEGER NOT NULL UNIQUE REFERENCES perp_guard_rules(seq),
 symbol TEXT NOT NULL,side TEXT NOT NULL CHECK(side IN('long','short')),edge INTEGER,dirty INTEGER NOT NULL DEFAULT 0,
 warned INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(contract,uid)
) STRICT;
CREATE INDEX IF NOT EXISTS perp_guard_edge ON perp_guard_watch(symbol,side,warned,edge);
CREATE INDEX IF NOT EXISTS perp_guard_dirty ON perp_guard_watch(symbol) WHERE dirty=1;
CREATE INDEX IF NOT EXISTS perp_guard_active ON perp_guard_watch(uid);
CREATE TABLE IF NOT EXISTS perp_guard_events(
 seq INTEGER PRIMARY KEY,id TEXT NOT NULL UNIQUE,rule INTEGER NOT NULL REFERENCES perp_guard_rules(seq),
 uid TEXT NOT NULL REFERENCES users(id),contract TEXT NOT NULL REFERENCES contracts(id),symbol TEXT NOT NULL,side TEXT NOT NULL CHECK(side IN('long','short')),
 state TEXT NOT NULL CHECK(state IN('warning','alert','added','limit','balance','stale','depleted','paired','restricted')),
 quantity INTEGER NOT NULL CHECK(quantity>0),entry INTEGER NOT NULL CHECK(entry>0),
 leverage INTEGER,margin INTEGER NOT NULL CHECK(margin>=0),peer_margin INTEGER NOT NULL CHECK(peer_margin>=0),
 mark INTEGER NOT NULL CHECK(mark>0),observed_ms INTEGER NOT NULL,created_ms INTEGER NOT NULL,
 free INTEGER NOT NULL,held INTEGER NOT NULL,used INTEGER NOT NULL,amount INTEGER NOT NULL CHECK(amount>=0),
 adjustment INTEGER UNIQUE REFERENCES position_margin_changes(seq),movement INTEGER UNIQUE REFERENCES movements(seq),
 read_ms INTEGER,UNIQUE(contract,uid,observed_ms),FOREIGN KEY(symbol,observed_ms) REFERENCES mark_samples(symbol,observed_ms),
 CHECK((state='added')=(amount>0) AND (amount>0)=(adjustment IS NOT NULL) AND (amount>0)=(movement IS NOT NULL))
) STRICT;
CREATE INDEX IF NOT EXISTS perp_guard_event_owner ON perp_guard_events(uid,seq DESC);
CREATE INDEX IF NOT EXISTS perp_guard_event_lot ON perp_guard_events(uid,contract,seq DESC);
CREATE INDEX IF NOT EXISTS perp_guard_unread ON perp_guard_events(uid,seq) WHERE read_ms IS NULL;
CREATE TABLE IF NOT EXISTS perp_guard_heads(uid TEXT PRIMARY KEY REFERENCES users(id),revision INTEGER NOT NULL) STRICT;
CREATE TRIGGER IF NOT EXISTS perp_guard_event_notice AFTER INSERT ON perp_guard_events BEGIN
 INSERT INTO perp_guard_heads VALUES(NEW.uid,1) ON CONFLICT(uid) DO UPDATE SET revision=revision+1;
END;
CREATE TRIGGER IF NOT EXISTS perp_guard_event_read AFTER UPDATE OF read_ms ON perp_guard_events
 WHEN OLD.read_ms IS NULL AND NEW.read_ms IS NOT NULL BEGIN
 UPDATE perp_guard_heads SET revision=revision+1 WHERE uid=NEW.uid;
END;
CREATE TRIGGER IF NOT EXISTS perp_guard_changed AFTER UPDATE OF quantity,entry,long_margin,short_margin ON contracts
 WHEN NEW.state='open' BEGIN
 UPDATE perp_guard_watch SET dirty=1,edge=NULL,warned=0 WHERE contract=NEW.id AND
  (OLD.quantity<>NEW.quantity OR OLD.entry<>NEW.entry OR (side='long' AND OLD.long_margin<>NEW.long_margin)
    OR (side='short' AND OLD.short_margin<>NEW.short_margin));
END;
CREATE TRIGGER IF NOT EXISTS perp_guard_closed AFTER UPDATE OF state ON contracts WHEN OLD.state='open' AND NEW.state!='open' BEGIN
 DELETE FROM perp_guard_watch WHERE contract=NEW.id;
END;
CREATE TRIGGER IF NOT EXISTS perp_guard_restrict AFTER UPDATE OF frozen,banned ON users
 WHEN NEW.frozen=1 OR NEW.banned=1 BEGIN
 UPDATE perp_guard_rules SET revoked_ms=MAX(created_ms,CAST(unixepoch('subsec')*1000 AS INTEGER)) WHERE seq IN
  (SELECT rule FROM perp_guard_watch WHERE uid=NEW.id);
 DELETE FROM perp_guard_watch WHERE uid=NEW.id;
END;
-- Corrections require a new instruction. History only permits recording revocation
-- during account restriction and the first read of a notification.
CREATE TRIGGER IF NOT EXISTS perp_guard_lock_rule BEFORE UPDATE OF
 seq,id,uid,contract,symbol,side,mode,cap,keep_free,used,previous,quantity,margin,leverage,entry,mark,observed_ms,created_ms,nonce
 ON perp_guard_rules BEGIN SELECT RAISE(ABORT,'immutable futures guard instruction'); END;
CREATE TRIGGER IF NOT EXISTS perp_guard_keep_rule BEFORE DELETE ON perp_guard_rules
 BEGIN SELECT RAISE(ABORT,'retain futures guard instruction'); END;
CREATE TRIGGER IF NOT EXISTS perp_guard_only_revoke BEFORE UPDATE OF revoked_ms ON perp_guard_rules
 WHEN OLD.revoked_ms IS NOT NULL OR NEW.revoked_ms IS NULL OR NEW.revoked_ms<OLD.created_ms
   OR NOT EXISTS(SELECT 1 FROM users WHERE id=OLD.uid AND (frozen=1 OR banned=1))
 BEGIN SELECT RAISE(ABORT,'invalid guard revocation'); END;
CREATE TRIGGER IF NOT EXISTS perp_guard_lock_event BEFORE UPDATE OF
 seq,id,rule,uid,contract,symbol,side,state,quantity,entry,leverage,margin,peer_margin,mark,observed_ms,created_ms,free,held,used,amount,adjustment,movement
 ON perp_guard_events BEGIN SELECT RAISE(ABORT,'immutable futures guard event'); END;
CREATE TRIGGER IF NOT EXISTS perp_guard_keep_event BEFORE DELETE ON perp_guard_events
 BEGIN SELECT RAISE(ABORT,'retain futures guard event'); END;
CREATE TRIGGER IF NOT EXISTS perp_guard_keep_read BEFORE UPDATE OF read_ms ON perp_guard_events
 WHEN NEW.read_ms IS NULL OR NEW.read_ms<OLD.created_ms OR (OLD.read_ms IS NOT NULL AND OLD.read_ms IS NOT NEW.read_ms)
 BEGIN SELECT RAISE(ABORT,'invalid guard read time'); END;
