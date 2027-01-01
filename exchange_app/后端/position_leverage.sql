-- One row per change of the customer's collateral requirement, including a change
-- with no cash movement. The counterparty's rule and outstanding orders are untouched.
CREATE TABLE IF NOT EXISTS position_leverage_changes(
 seq INTEGER PRIMARY KEY, ref TEXT NOT NULL UNIQUE, quote_tag TEXT NOT NULL UNIQUE,
 contract_id TEXT NOT NULL REFERENCES contracts(id),uid TEXT NOT NULL REFERENCES users(id),
 symbol TEXT NOT NULL,side TEXT NOT NULL CHECK(side IN ('long','short')),
 previous INTEGER NOT NULL CHECK(previous IN(1,2,3,5,10)),target INTEGER NOT NULL CHECK(target IN(1,2,3,5,10) AND target<>previous),
 release INTEGER NOT NULL CHECK(release IN(0,1) AND (release=0 OR target>previous)),
 mark INTEGER NOT NULL CHECK(mark>0), marked_ms INTEGER NOT NULL, entry INTEGER NOT NULL CHECK(entry>0),
 lot_quantity INTEGER NOT NULL CHECK(lot_quantity>0), peer_margin INTEGER NOT NULL CHECK(peer_margin>=0),
 margin_before INTEGER NOT NULL CHECK(margin_before>=0),margin_after INTEGER NOT NULL CHECK(margin_after>0),
 free_before INTEGER NOT NULL CHECK(free_before>=0),free_after INTEGER NOT NULL CHECK(free_after>=0),
 trigger_before INTEGER,trigger_after INTEGER,
 adjustment INTEGER UNIQUE REFERENCES position_margin_changes(seq), movement INTEGER UNIQUE REFERENCES movements(seq),
 expires_ms INTEGER NOT NULL,created_ms INTEGER NOT NULL,
 CHECK(created_ms<expires_ms AND marked_ms<=created_ms AND created_ms-marked_ms<=90000),
 CHECK(free_before-free_after=margin_after-margin_before),
 CHECK((movement IS NULL)=(adjustment IS NULL) AND (movement IS NULL)=(margin_before=margin_after)),
 CHECK(release=(margin_before>margin_after))
);
CREATE INDEX IF NOT EXISTS leverage_party ON position_leverage_changes(uid,seq DESC);
CREATE INDEX IF NOT EXISTS leverage_lot ON position_leverage_changes(contract_id,seq DESC);
CREATE INDEX IF NOT EXISTS leverage_owner_lot ON position_leverage_changes(uid,contract_id,seq DESC);
CREATE TRIGGER IF NOT EXISTS leverage_persist BEFORE UPDATE ON position_leverage_changes BEGIN SELECT RAISE(ABORT,'immutable leverage authorization'); END;
CREATE TRIGGER IF NOT EXISTS leverage_keep BEFORE DELETE ON position_leverage_changes BEGIN SELECT RAISE(ABORT,'leverage authorization retained'); END;
CREATE TRIGGER IF NOT EXISTS leverage_effect AFTER INSERT ON position_leverage_changes WHEN NEW.movement IS NULL BEGIN
 INSERT INTO position_account_change VALUES(NEW.uid,NEW.symbol);
END;
