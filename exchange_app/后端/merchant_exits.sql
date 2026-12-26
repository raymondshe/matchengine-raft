CREATE TABLE IF NOT EXISTS c2c_merchant_exits(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, owner TEXT NOT NULL REFERENCES users(id), nonce TEXT NOT NULL,
 reason TEXT, at_ms INTEGER NOT NULL, earliest_ms INTEGER NOT NULL CHECK(earliest_ms>=at_ms),
 state TEXT NOT NULL CHECK(state IN ('closing','held','done')),
 posted INTEGER NOT NULL CHECK(typeof(posted)='integer' AND posted>=0),
 closed_ads INTEGER NOT NULL DEFAULT 0 CHECK(closed_ads>=0),
 inventory INTEGER NOT NULL DEFAULT 0 CHECK(typeof(inventory)='integer' AND inventory>=0),
 returned INTEGER CHECK((typeof(returned)='integer' AND returned BETWEEN 0 AND posted) OR returned IS NULL),
 first_seq INTEGER NOT NULL, last_seq INTEGER, finished_ms INTEGER, hold TEXT CHECK(hold IN ('account','after_sale','claim','window')),
 CHECK((state='done')=(returned IS NOT NULL) AND (state='done')=(last_seq IS NOT NULL)
   AND (state='done')=(finished_ms IS NOT NULL) AND (state='held')=(hold IS NOT NULL)),
 UNIQUE(owner,nonce)
);
CREATE UNIQUE INDEX IF NOT EXISTS c2c_one_merchant_exit ON c2c_merchant_exits(owner) WHERE state<>'done';
CREATE INDEX IF NOT EXISTS c2c_merchant_exit_history ON c2c_merchant_exits(owner,seq DESC);
CREATE INDEX IF NOT EXISTS c2c_merchant_exit_due ON c2c_merchant_exits(earliest_ms,owner) WHERE state='held' AND hold='window';
CREATE TABLE IF NOT EXISTS c2c_exit_batches(
 batch TEXT PRIMARY KEY, exit_id TEXT NOT NULL REFERENCES c2c_merchant_exits(id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS c2c_batches_by_exit ON c2c_exit_batches(exit_id,batch);
CREATE TABLE IF NOT EXISTS c2c_open_after_sales(
 review INTEGER PRIMARY KEY REFERENCES c2c_reviews(seq), owner TEXT NOT NULL REFERENCES users(id)
);
CREATE INDEX IF NOT EXISTS c2c_after_sales_by_owner ON c2c_open_after_sales(owner);
CREATE TRIGGER IF NOT EXISTS c2c_open_merchant_case AFTER INSERT ON c2c_reviews
WHEN NEW.state='open' AND NEW.phase='after_sale' BEGIN
 INSERT INTO c2c_open_after_sales(review,owner)
 SELECT NEW.seq,a.owner FROM p2p_orders o JOIN ads a ON a.id=o.ad WHERE o.id=NEW.order_id;
 INSERT INTO c2c_ad_cleanup(owner,actor,touched_ms) SELECT x.owner,x.owner,0 FROM c2c_merchant_exits x
 JOIN c2c_open_after_sales r ON r.owner=x.owner WHERE r.review=NEW.seq AND x.state='held' ON CONFLICT(owner) DO NOTHING;
END;
CREATE TRIGGER IF NOT EXISTS c2c_close_merchant_case AFTER UPDATE OF state ON c2c_reviews
WHEN OLD.state='open' AND NEW.state='closed' AND NEW.phase='after_sale' BEGIN
 INSERT INTO c2c_ad_cleanup(owner,actor,touched_ms) SELECT x.owner,x.owner,0 FROM c2c_merchant_exits x
 JOIN c2c_open_after_sales r ON r.owner=x.owner WHERE r.review=NEW.seq AND x.state='held'
 ON CONFLICT(owner) DO NOTHING;
 DELETE FROM c2c_open_after_sales WHERE review=NEW.seq;
END;
CREATE TRIGGER IF NOT EXISTS c2c_exit_account_change AFTER UPDATE OF banned,frozen ON users
WHEN NEW.banned<>OLD.banned OR NEW.frozen<>OLD.frozen BEGIN
 INSERT INTO c2c_ad_cleanup(owner,actor,touched_ms)
 SELECT owner,owner,0 FROM c2c_merchant_exits WHERE owner=NEW.id AND state='held' ON CONFLICT(owner) DO NOTHING;
END;
CREATE TRIGGER IF NOT EXISTS c2c_exit_new_claim AFTER INSERT ON merchant_claims
WHEN NEW.state='pending' AND NEW.amount>0 BEGIN
 INSERT INTO c2c_ad_cleanup(owner,actor,touched_ms)
 SELECT owner,owner,0 FROM c2c_merchant_exits WHERE owner=NEW.merchant AND state='held' ON CONFLICT(owner) DO NOTHING;
END;
CREATE TRIGGER IF NOT EXISTS c2c_exit_resolved_claim AFTER UPDATE OF state ON merchant_claims
WHEN OLD.state='pending' AND NEW.state<>'pending' BEGIN
 INSERT INTO c2c_ad_cleanup(owner,actor,touched_ms)
 SELECT owner,owner,0 FROM c2c_merchant_exits WHERE owner=NEW.merchant AND state='held' ON CONFLICT(owner) DO NOTHING;
END;
