-- A sponsor's funding wallet pays the entire pool before any stake is accepted.
-- Weight is integer XLAN atoms × elapsed milliseconds, stored as decimal text.
CREATE TABLE IF NOT EXISTS launch_pools(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, sponsor TEXT NOT NULL REFERENCES users(id),
 asset TEXT NOT NULL CHECK(asset IN ('USDT','BTC','ETH','BNB','SOL')),
 budget INTEGER NOT NULL CHECK(budget BETWEEN 1 AND 100000000000000000),
 cap INTEGER NOT NULL CHECK(cap BETWEEN 1 AND 10000000000000000),
 start_ms INTEGER NOT NULL,end_ms INTEGER NOT NULL,through_ms INTEGER NOT NULL,
 policy TEXT NOT NULL,paused INTEGER NOT NULL DEFAULT 0 CHECK(paused IN (0,1)),
 participants INTEGER NOT NULL DEFAULT 0,done INTEGER NOT NULL DEFAULT 0,
 locked INTEGER NOT NULL DEFAULT 0 CHECK(locked BETWEEN 0 AND 10000000000000000),
 weight TEXT NOT NULL DEFAULT '0',paid INTEGER NOT NULL DEFAULT 0,
 completed_ms INTEGER,returned INTEGER NOT NULL DEFAULT 0,
 CHECK(end_ms-start_ms BETWEEN 60000 AND 2592000000 AND (end_ms-start_ms)%60000=0),
 CHECK(through_ms BETWEEN start_ms AND end_ms AND done BETWEEN 0 AND participants),
 CHECK(paid BETWEEN 0 AND budget AND returned BETWEEN 0 AND budget-paid),
 CHECK((completed_ms IS NULL AND returned=0) OR
       (completed_ms>=end_ms AND paid+returned=budget AND done=participants AND locked=0))
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS launch_active ON launch_pools(asset) WHERE completed_ms IS NULL;
CREATE INDEX IF NOT EXISTS launch_deadline ON launch_pools(end_ms) WHERE completed_ms IS NULL;
CREATE TABLE IF NOT EXISTS launch_members(
 seq INTEGER PRIMARY KEY,id TEXT NOT NULL UNIQUE,pool TEXT NOT NULL REFERENCES launch_pools(id),
 uid TEXT NOT NULL REFERENCES users(id),created_ms INTEGER NOT NULL,since_ms INTEGER NOT NULL,
 amount INTEGER NOT NULL CHECK(amount BETWEEN 0 AND 10000000000000000),
 weight TEXT NOT NULL,revision TEXT NOT NULL,settled INTEGER NOT NULL CHECK(settled IN(0,1)),
 UNIQUE(pool,uid),CHECK(settled=0 OR amount=0),CHECK(created_ms<=since_ms)
) STRICT;
CREATE INDEX IF NOT EXISTS launch_payout_queue ON launch_members(pool,seq) WHERE settled=0;
CREATE INDEX IF NOT EXISTS launch_staked ON launch_members(uid,amount) WHERE settled=0;
CREATE INDEX IF NOT EXISTS launch_owner ON launch_members(uid,seq DESC);
CREATE TABLE IF NOT EXISTS launch_events(
 seq INTEGER PRIMARY KEY,id TEXT NOT NULL UNIQUE,pool TEXT NOT NULL REFERENCES launch_pools(id),
 uid TEXT NOT NULL REFERENCES users(id),action TEXT NOT NULL CHECK(action IN('publish','stake','redeem','pause','resume','settle','return')),
 at_ms INTEGER NOT NULL, after_fill INTEGER NOT NULL CHECK(after_fill>=0),
 delta INTEGER NOT NULL,remaining INTEGER NOT NULL CHECK(remaining>=0),weight TEXT NOT NULL,
 paid INTEGER NOT NULL CHECK(paid>=0),lock_move INTEGER UNIQUE REFERENCES movements(seq),
 debit INTEGER UNIQUE REFERENCES movements(seq),credit INTEGER UNIQUE REFERENCES movements(seq),
 nonce TEXT,intent TEXT CHECK(intent IS NULL OR json_valid(intent)), UNIQUE(uid,nonce),
 CHECK((action IN ('settle','return'))=(nonce IS NULL) AND (nonce IS NULL)=(intent IS NULL)),
 CHECK((lock_move IS NULL)=(delta=0)),CHECK((debit IS NULL)=(paid=0) AND (credit IS NULL)=(paid=0)),
 CHECK((action='stake' AND delta>0 AND paid=0) OR (action='redeem' AND delta<0 AND paid=0)
    OR (action='settle' AND delta<=0 AND remaining=0) OR (action='publish' AND delta=0 AND paid>0)
    OR (action='return' AND delta=0) OR (action IN ('pause','resume') AND delta=0 AND paid=0))
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS launch_once ON launch_events(pool,uid) WHERE action IN('settle','return');
CREATE INDEX IF NOT EXISTS launch_activity ON launch_events(pool,seq DESC);
CREATE INDEX IF NOT EXISTS launch_user ON launch_events(uid,seq DESC);
CREATE INDEX IF NOT EXISTS launch_locks ON launch_events(uid,after_fill DESC,seq DESC) WHERE lock_move IS NOT NULL;
CREATE INDEX IF NOT EXISTS launch_audit ON audit(target,action,actor) WHERE action GLOB 'launch_*';
CREATE TRIGGER IF NOT EXISTS launch_event_fixed BEFORE UPDATE ON launch_events BEGIN SELECT RAISE(ABORT,'immutable launch event');END;
CREATE TRIGGER IF NOT EXISTS launch_event_retain BEFORE DELETE ON launch_events BEGIN SELECT RAISE(ABORT,'retain launch event');END;
CREATE TRIGGER IF NOT EXISTS launch_member_retain BEFORE DELETE ON launch_members BEGIN SELECT RAISE(ABORT,'retain launch member');END;
CREATE TRIGGER IF NOT EXISTS launch_member_fixed BEFORE UPDATE ON launch_members WHEN
 OLD.settled<>0 OR OLD.id<>NEW.id OR OLD.pool<>NEW.pool OR OLD.uid<>NEW.uid OR OLD.seq<>NEW.seq OR OLD.created_ms<>NEW.created_ms OR NEW.since_ms<OLD.since_ms
 BEGIN SELECT RAISE(ABORT,'immutable launch participant');END;
CREATE TRIGGER IF NOT EXISTS launch_terms BEFORE UPDATE ON launch_pools WHEN
 OLD.completed_ms IS NOT NULL OR NEW.seq<>OLD.seq OR NEW.id<>OLD.id OR NEW.sponsor<>OLD.sponsor OR OLD.asset<>NEW.asset
 OR OLD.budget<>NEW.budget OR OLD.cap<>NEW.cap OR NEW.start_ms<>OLD.start_ms OR NEW.end_ms<>OLD.end_ms
 OR NEW.through_ms<OLD.through_ms OR NEW.paid<OLD.paid OR NEW.done<OLD.done OR NEW.participants<OLD.participants
 BEGIN SELECT RAISE(ABORT,'immutable launch terms');END;
CREATE TRIGGER IF NOT EXISTS launch_pool_retain BEFORE DELETE ON launch_pools BEGIN SELECT RAISE(ABORT,'retain launch pool');END;
CREATE TRIGGER IF NOT EXISTS launch_pair BEFORE INSERT ON launch_events WHEN
 NEW.after_fill<>(SELECT COALESCE(MAX(seq),0) FROM fills)
 OR (NEW.delta<>0 AND NOT EXISTS(SELECT 1 FROM movements m WHERE m.seq=NEW.lock_move AND m.uid=NEW.uid
    AND m.wallet='funding' AND m.asset='XLAN' AND m.free_delta=-NEW.delta AND m.held_delta=NEW.delta AND m.ref=NEW.id))
 OR (NEW.paid>0 AND NOT EXISTS(SELECT 1 FROM launch_pools p JOIN movements d ON d.seq=NEW.debit JOIN movements c ON c.seq=NEW.credit
   WHERE p.id=NEW.pool AND d.uid=p.sponsor AND c.uid=NEW.uid AND d.ref=NEW.id AND c.ref=NEW.id AND d.seq<c.seq
   AND d.asset=p.asset AND c.asset=p.asset AND d.free_delta=-NEW.paid AND c.free_delta=NEW.paid AND d.held_delta=0 AND c.held_delta=0
   AND d.wallet=CASE WHEN NEW.action='publish' THEN 'funding' ELSE 'launch_pool' END
   AND c.wallet=CASE NEW.action WHEN 'publish' THEN 'launch_pool' WHEN 'settle' THEN 'spot' ELSE 'funding' END))
 BEGIN SELECT RAISE(ABORT,'invalid launch posting');END;
