CREATE TABLE IF NOT EXISTS c2c_payees(
 id TEXT PRIMARY KEY, owner TEXT NOT NULL REFERENCES users(id),
 channel TEXT NOT NULL CHECK(channel IN('alipay','wechat','bank')),
 revision INTEGER NOT NULL CHECK(revision>0), created_ms INTEGER NOT NULL, removed_ms INTEGER, removed_nonce TEXT,
 CHECK((removed_ms IS NULL)=(removed_nonce IS NULL))
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS c2c_payee_owner ON c2c_payees(owner,channel,created_ms,id) WHERE removed_ms IS NULL;
CREATE TABLE IF NOT EXISTS c2c_payee_versions(
 method TEXT NOT NULL REFERENCES c2c_payees(id), revision INTEGER NOT NULL CHECK(revision>0),
 label TEXT NOT NULL, account TEXT NOT NULL, bank TEXT NOT NULL, qr TEXT NOT NULL, at_ms INTEGER NOT NULL, nonce TEXT NOT NULL,
 CHECK(account<>'' OR qr<>''), PRIMARY KEY(method,revision)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS c2c_ad_payees(
 ad TEXT NOT NULL, channel TEXT NOT NULL, method TEXT NOT NULL REFERENCES c2c_payees(id),
 FOREIGN KEY(ad,channel) REFERENCES c2c_ad_channels(ad,channel), PRIMARY KEY(ad,channel)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS c2c_ad_payee_use ON c2c_ad_payees(method,ad);
CREATE TABLE IF NOT EXISTS c2c_order_payees(
 order_id TEXT PRIMARY KEY REFERENCES p2p_orders(id), method TEXT NOT NULL, revision INTEGER NOT NULL,
 FOREIGN KEY(method,revision) REFERENCES c2c_payee_versions(method,revision)
) WITHOUT ROWID;

-- Payment instructions follow the same two cutoffs as a buyer's payment
-- confirmation, even while the expiry worker has another batch in progress.
CREATE VIEW IF NOT EXISTS c2c_receivable_orders AS
 SELECT o.id FROM p2p_orders o
 WHERE o.state IN ('paid','disputed') OR (o.state='pending' AND o.deadline>unixepoch()
   AND NOT EXISTS(SELECT 1 FROM c2c_cancellations c WHERE c.order_id=o.id AND c.state='waiting'
     AND c.due_ms<=CAST(unixepoch('subsec')*1000 AS INTEGER)));

CREATE TRIGGER IF NOT EXISTS c2c_payee_version_keep_insert BEFORE INSERT ON c2c_payee_versions
 WHEN EXISTS(SELECT 1 FROM c2c_payee_versions WHERE method=NEW.method AND revision=NEW.revision)
 BEGIN SELECT RAISE(ABORT,'receiving method versions are append-only'); END;
CREATE TRIGGER IF NOT EXISTS c2c_payee_version_keep_update BEFORE UPDATE ON c2c_payee_versions
 BEGIN SELECT RAISE(ABORT,'receiving method versions are append-only'); END;
CREATE TRIGGER IF NOT EXISTS c2c_payee_version_keep_delete BEFORE DELETE ON c2c_payee_versions
 BEGIN SELECT RAISE(ABORT,'receiving method versions are append-only'); END;
CREATE TRIGGER IF NOT EXISTS c2c_order_payee_keep_insert BEFORE INSERT ON c2c_order_payees
 WHEN EXISTS(SELECT 1 FROM c2c_order_payees WHERE order_id=NEW.order_id)
 BEGIN SELECT RAISE(ABORT,'an order retains its original receiving method'); END;
CREATE TRIGGER IF NOT EXISTS c2c_order_payee_keep_update BEFORE UPDATE ON c2c_order_payees
 BEGIN SELECT RAISE(ABORT,'an order retains its original receiving method'); END;
CREATE TRIGGER IF NOT EXISTS c2c_order_payee_keep_delete BEFORE DELETE ON c2c_order_payees
 BEGIN SELECT RAISE(ABORT,'an order retains its original receiving method'); END;
