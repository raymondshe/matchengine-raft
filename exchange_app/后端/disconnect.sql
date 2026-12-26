-- A guard authorizes only the explicitly reviewed resting order IDs.
CREATE TABLE IF NOT EXISTS disconnect_guards(
 seq INTEGER PRIMARY KEY, id TEXT UNIQUE NOT NULL, uid TEXT NOT NULL REFERENCES users(id),
 nonce TEXT NOT NULL, binding TEXT NOT NULL CHECK(length(binding)=64), terms TEXT NOT NULL CHECK(json_valid(terms)),
 seconds INTEGER NOT NULL CHECK(seconds IN (15,30,60,120,300)), size INTEGER NOT NULL CHECK(size BETWEEN 1 AND 32),
 start_ms INTEGER NOT NULL, beat INTEGER NOT NULL DEFAULT 0 CHECK(beat>=0), seen_ms INTEGER NOT NULL,
 deadline_ms INTEGER NOT NULL CHECK(deadline_ms=seen_ms+seconds*1000),
 state TEXT NOT NULL DEFAULT 'armed' CHECK(state IN ('armed','stopped','fired','finished')),
 end_ms INTEGER, stop_nonce TEXT, cancelled INTEGER NOT NULL DEFAULT 0 CHECK(cancelled BETWEEN 0 AND size),
 CHECK((state='armed')=(end_ms IS NULL) AND (state='stopped')=(stop_nonce IS NOT NULL)),
 CHECK(seen_ms>=start_ms AND (end_ms IS NULL OR end_ms>=seen_ms)),
 CHECK((state='fired')=(cancelled>0) AND (state<>'fired' OR end_ms>=deadline_ms)),
 UNIQUE(uid,nonce), UNIQUE(uid,stop_nonce)
);
CREATE UNIQUE INDEX IF NOT EXISTS dg_one ON disconnect_guards(uid) WHERE state='armed';
CREATE INDEX IF NOT EXISTS dg_due ON disconnect_guards(deadline_ms,seq) WHERE state='armed';
CREATE INDEX IF NOT EXISTS dg_owner ON disconnect_guards(uid,seq DESC);
CREATE TABLE IF NOT EXISTS disconnect_orders(
 guard TEXT NOT NULL REFERENCES disconnect_guards(id), order_id TEXT NOT NULL REFERENCES orders(id),
 pos INTEGER NOT NULL, initial_left INTEGER NOT NULL CHECK(initial_left>0), initial_hold INTEGER NOT NULL CHECK(initial_hold>=0),
 PRIMARY KEY(guard,order_id), UNIQUE(guard,pos)
);
CREATE INDEX IF NOT EXISTS dg_lookup ON disconnect_orders(order_id,guard);
CREATE TABLE IF NOT EXISTS disconnect_results(
 guard TEXT NOT NULL, order_id TEXT NOT NULL, status TEXT NOT NULL,
 applied INTEGER NOT NULL CHECK(applied IN(0,1)), released INTEGER NOT NULL CHECK(released>=0),
 remaining INTEGER NOT NULL CHECK(remaining>=0), filled INTEGER NOT NULL CHECK(filled>=0),
 movement INTEGER UNIQUE REFERENCES movements(seq), repay TEXT UNIQUE REFERENCES margin_loan_events(reference),
 repaid INTEGER NOT NULL CHECK(repaid>=0 AND repaid<=released),
 CHECK((movement IS NULL)=(released=0) AND (repay IS NULL)=(repaid=0)),
 CHECK((applied=1 AND status='cancelled' AND remaining>0) OR (applied=0 AND released=0)),
 PRIMARY KEY(guard,order_id), FOREIGN KEY(guard,order_id) REFERENCES disconnect_orders(guard,order_id)
);
CREATE TRIGGER IF NOT EXISTS dg_keep BEFORE DELETE ON disconnect_guards
 BEGIN SELECT RAISE(ABORT,'retain disconnect guard'); END;
CREATE TRIGGER IF NOT EXISTS dg_transition BEFORE UPDATE ON disconnect_guards
 WHEN OLD.state<>'armed' OR NEW.seq<>OLD.seq OR NEW.id<>OLD.id OR NEW.uid<>OLD.uid OR NEW.nonce<>OLD.nonce OR NEW.binding<>OLD.binding
 OR NEW.terms<>OLD.terms OR NEW.seconds<>OLD.seconds OR NEW.size<>OLD.size OR NEW.start_ms<>OLD.start_ms
 OR (NEW.state='armed' AND (NEW.beat<>OLD.beat+1 OR NEW.seen_ms<=OLD.seen_ms OR NEW.seen_ms>=OLD.deadline_ms))
 OR (NEW.state<>'armed' AND (NEW.beat<>OLD.beat OR NEW.seen_ms<>OLD.seen_ms
    OR (SELECT COUNT(*) FROM disconnect_results WHERE guard=NEW.id)<>NEW.size
    OR (SELECT SUM(applied) FROM disconnect_results WHERE guard=NEW.id)<>NEW.cancelled
    OR (NEW.state='stopped' AND NEW.end_ms>=OLD.deadline_ms)))
 BEGIN SELECT RAISE(ABORT,'invalid disconnect guard transition'); END;
CREATE TRIGGER IF NOT EXISTS dg_member_insert BEFORE INSERT ON disconnect_orders
 WHEN NOT EXISTS(SELECT 1 FROM disconnect_guards g JOIN orders o ON o.uid=g.uid WHERE g.id=NEW.guard
    AND o.id=NEW.order_id AND o.kind='limit' AND o.state='open' AND o.intent='open' AND g.state='armed'
    AND NEW.pos>=0 AND NEW.pos<g.size AND o.remaining=NEW.initial_left AND o.reserve=NEW.initial_hold)
 BEGIN SELECT RAISE(ABORT,'invalid disconnect order'); END;
CREATE TRIGGER IF NOT EXISTS dg_member_lock BEFORE UPDATE ON disconnect_orders
 BEGIN SELECT RAISE(ABORT,'immutable disconnect order'); END;
CREATE TRIGGER IF NOT EXISTS dg_member_keep BEFORE DELETE ON disconnect_orders
 BEGIN SELECT RAISE(ABORT,'retain disconnect order'); END;
CREATE TRIGGER IF NOT EXISTS dg_result_lock BEFORE UPDATE ON disconnect_results
 BEGIN SELECT RAISE(ABORT,'immutable disconnect result'); END;
CREATE TRIGGER IF NOT EXISTS dg_result_keep BEFORE DELETE ON disconnect_results
 BEGIN SELECT RAISE(ABORT,'retain disconnect result'); END;
-- A stale writer cannot fill a protected maker at or beyond the cutoff.
CREATE TRIGGER IF NOT EXISTS dg_block_late BEFORE INSERT ON fills
 WHEN EXISTS(SELECT 1 FROM disconnect_orders m JOIN disconnect_guards g ON g.id=m.guard
     WHERE m.order_id IN (NEW.buy,NEW.sell) AND g.state='armed' AND (NEW.subsecond_ms IS NULL OR g.deadline_ms<=NEW.created*1000+NEW.subsecond_ms))
 BEGIN SELECT RAISE(ABORT,'disconnect guard due'); END;
CREATE TRIGGER IF NOT EXISTS dg_block_edit BEFORE UPDATE OF price,quantity ON orders
 WHEN EXISTS(
   SELECT 1 FROM disconnect_orders m JOIN disconnect_guards g ON g.id=m.guard
   WHERE m.order_id=OLD.id AND g.state='armed')
 BEGIN SELECT RAISE(ABORT,'disconnect guard active'); END;
