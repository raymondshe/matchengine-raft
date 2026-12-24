CREATE TABLE IF NOT EXISTS order_amendments(
 seq INTEGER PRIMARY KEY, uid TEXT NOT NULL REFERENCES users(id),
 original TEXT NOT NULL REFERENCES orders(id), result_order TEXT REFERENCES orders(id),
 venue TEXT NOT NULL, symbol TEXT NOT NULL, wallet TEXT NOT NULL, side TEXT NOT NULL, intent TEXT NOT NULL,
 method TEXT NOT NULL CHECK(method IN ('keep','replace','requeue')), created_ms INTEGER NOT NULL,
 time_in_force TEXT NOT NULL DEFAULT 'GTC' CHECK(time_in_force IN ('GTC','POST_ONLY')),
 old_price INTEGER NOT NULL, new_price INTEGER NOT NULL, old_total INTEGER NOT NULL,
 old_left INTEGER NOT NULL, requested_left INTEGER NOT NULL,
 filled_now INTEGER NOT NULL DEFAULT 0, left_after INTEGER NOT NULL DEFAULT 0,
 after_fill_seq INTEGER, through_fill_seq INTEGER,
 reserve_before INTEGER NOT NULL, reserve_after INTEGER NOT NULL DEFAULT 0, state_after TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS order_amend_owner ON order_amendments(uid,seq DESC);
CREATE INDEX IF NOT EXISTS order_amend_original ON order_amendments(uid,original,seq DESC);
CREATE INDEX IF NOT EXISTS order_amend_result ON order_amendments(uid,result_order,seq DESC);
-- Ordinary orders keep their original sequence. A modified perpetual order joins after all
-- currently inserted orders. The amendment sequence orders successive edits at the same anchor.
CREATE INDEX IF NOT EXISTS match_ask_priority ON orders(venue,symbol,side,price,COALESCE(queue_anchor,seq),amend_seq) WHERE state='open';
CREATE INDEX IF NOT EXISTS match_bid_priority ON orders(venue,symbol,side,price DESC,COALESCE(queue_anchor,seq),amend_seq) WHERE state='open';
CREATE TRIGGER IF NOT EXISTS account_amended AFTER UPDATE OF amend_seq ON orders
 WHEN NEW.amend_seq<>OLD.amend_seq AND NEW.state='open' BEGIN
 INSERT INTO account_chart_versions VALUES(NEW.uid,NEW.wallet,NEW.symbol,1)
 ON CONFLICT(uid,wallet,symbol) DO UPDATE SET revision=revision+1;
END;
