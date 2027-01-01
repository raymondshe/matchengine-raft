CREATE TABLE IF NOT EXISTS withdrawal_book_epoch(
 singleton INTEGER PRIMARY KEY CHECK(singleton=1), legacy_through INTEGER NOT NULL CHECK(legacy_through>=0)
);
INSERT OR IGNORE INTO withdrawal_book_epoch SELECT 1,COALESCE(MAX(seq),0) FROM withdrawals;
CREATE TABLE IF NOT EXISTS withdrawal_book_settings(
 uid TEXT PRIMARY KEY REFERENCES users(id), revision INTEGER NOT NULL CHECK(revision>0),
 enabled INTEGER NOT NULL CHECK(enabled IN (0,1)), lock_hours INTEGER NOT NULL CHECK(lock_hours IN (0,24,48,72)),
 hold_until INTEGER NOT NULL CHECK(hold_until>=0), CHECK(enabled OR lock_hours=0)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS withdrawal_book_entries(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, uid TEXT NOT NULL REFERENCES withdrawal_book_settings(uid) DEFERRABLE INITIALLY DEFERRED,
 network TEXT NOT NULL, asset TEXT NOT NULL, address TEXT NOT NULL, label TEXT NOT NULL,
 listed_at INTEGER, removed INTEGER NOT NULL DEFAULT 0 CHECK(removed IN (0,1)),
 CHECK(listed_at IS NULL OR listed_at>0),
 CHECK(network IN ('ERC20','TRC20','BSC','BTC','SOL') AND (asset='*' OR
       (network='ERC20' AND asset IN ('ETH','USDT')) OR (network='TRC20' AND asset='USDT') OR
       (network='BSC' AND asset='BNB') OR (network=asset AND network IN ('BTC','SOL'))))
);
CREATE UNIQUE INDEX IF NOT EXISTS withdrawal_book_active ON withdrawal_book_entries(uid,network,address,asset) WHERE removed=0;
CREATE INDEX IF NOT EXISTS withdrawal_book_owner ON withdrawal_book_entries(uid,seq DESC) WHERE removed=0;
CREATE INDEX IF NOT EXISTS withdrawal_book_listed ON withdrawal_book_entries(uid,network,address,asset,listed_at) WHERE removed=0 AND listed_at IS NOT NULL;
CREATE TABLE IF NOT EXISTS withdrawal_book_changes(
 uid TEXT NOT NULL REFERENCES withdrawal_book_settings(uid) DEFERRABLE INITIALLY DEFERRED, revision INTEGER NOT NULL, nonce TEXT NOT NULL, fingerprint TEXT NOT NULL,
 entry_id TEXT, result TEXT NOT NULL, at INTEGER NOT NULL, generation INTEGER NOT NULL CHECK(generation>0), challenge TEXT NOT NULL UNIQUE CHECK(length(challenge)=36),
 PRIMARY KEY(uid,revision), UNIQUE(uid,nonce)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS withdrawal_book_versions ON withdrawal_book_changes(uid,entry_id,revision DESC);
CREATE TABLE IF NOT EXISTS withdrawal_book_receipts(
 wid TEXT PRIMARY KEY REFERENCES withdrawals(id), uid TEXT NOT NULL REFERENCES users(id), revision INTEGER NOT NULL,
 enabled INTEGER NOT NULL CHECK(enabled IN(0,1)), lock_hours INTEGER NOT NULL CHECK(lock_hours IN(0,24,48,72)),
 entry TEXT REFERENCES withdrawal_book_entries(id), asset_scope TEXT, label TEXT, listed_at INTEGER, checked_at INTEGER NOT NULL,
 CHECK((entry IS NULL)=(asset_scope IS NULL) AND (entry IS NULL)=(listed_at IS NULL) AND (entry IS NULL)=(label IS NULL)),
 CHECK(enabled=(entry IS NOT NULL)), CHECK(enabled OR lock_hours=0), CHECK(listed_at IS NULL OR listed_at+lock_hours*3600<=checked_at)
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS withdrawal_book_change_keep BEFORE UPDATE ON withdrawal_book_changes BEGIN SELECT RAISE(ABORT,'withdrawal address history is immutable'); END;
CREATE TRIGGER IF NOT EXISTS withdrawal_book_change_delete BEFORE DELETE ON withdrawal_book_changes BEGIN SELECT RAISE(ABORT,'withdrawal address history is immutable'); END;
CREATE TRIGGER IF NOT EXISTS withdrawal_book_receipt_keep BEFORE UPDATE ON withdrawal_book_receipts BEGIN SELECT RAISE(ABORT,'withdrawal address receipt is immutable'); END;
CREATE TRIGGER IF NOT EXISTS withdrawal_book_receipt_delete BEFORE DELETE ON withdrawal_book_receipts BEGIN SELECT RAISE(ABORT,'withdrawal address receipt is immutable'); END;
CREATE TRIGGER IF NOT EXISTS withdrawal_book_change_repeat BEFORE INSERT ON withdrawal_book_changes
 WHEN EXISTS(SELECT 1 FROM withdrawal_book_changes WHERE uid=NEW.uid AND revision=NEW.revision)
   OR EXISTS(SELECT 1 FROM withdrawal_book_changes WHERE uid=NEW.uid AND nonce=NEW.nonce)
   OR EXISTS(SELECT 1 FROM withdrawal_book_changes WHERE challenge=NEW.challenge)
 BEGIN SELECT RAISE(ABORT,'withdrawal address history is immutable'); END;
CREATE TRIGGER IF NOT EXISTS withdrawal_book_receipt_repeat BEFORE INSERT ON withdrawal_book_receipts
 WHEN EXISTS(SELECT 1 FROM withdrawal_book_receipts WHERE wid=NEW.wid)
 BEGIN SELECT RAISE(ABORT,'withdrawal address receipt is immutable'); END;
