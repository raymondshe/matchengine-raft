CREATE TABLE IF NOT EXISTS margin_call_rules (
 seq INTEGER PRIMARY KEY, uid TEXT NOT NULL REFERENCES users, symbol TEXT NOT NULL CHECK(symbol IN('BTC','ETH','BNB','SOL')),
 revision INTEGER NOT NULL CHECK(revision>0), threshold INTEGER NOT NULL CHECK(threshold BETWEEN 111 AND 200),
 hours INTEGER NOT NULL CHECK(hours IN(1,4,12,24)), changed_ms INTEGER NOT NULL, after_notice INTEGER NOT NULL CHECK(after_notice>=0),
 nonce TEXT NOT NULL, UNIQUE(uid,nonce), UNIQUE(uid,symbol,revision),
 FOREIGN KEY(uid,nonce) REFERENCES commands(uid,nonce) DEFERRABLE INITIALLY DEFERRED
);
CREATE TABLE IF NOT EXISTS margin_call_cycles (
 seq INTEGER PRIMARY KEY, uid TEXT NOT NULL REFERENCES users, symbol TEXT NOT NULL CHECK(symbol IN('BTC','ETH','BNB','SOL')),
 opened_ms INTEGER NOT NULL, closed_ms INTEGER, outcome TEXT CHECK(outcome IN('recovered','repaid')),
 CHECK((closed_ms IS NULL)=(outcome IS NULL)), CHECK(closed_ms>=opened_ms)
);
CREATE UNIQUE INDEX IF NOT EXISTS margin_call_active ON margin_call_cycles(uid,symbol) WHERE closed_ms IS NULL;
CREATE TABLE IF NOT EXISTS margin_call_notices (
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, uid TEXT NOT NULL REFERENCES users, symbol TEXT NOT NULL,
 cycle INTEGER NOT NULL REFERENCES margin_call_cycles, rule INTEGER REFERENCES margin_call_rules, previous INTEGER UNIQUE REFERENCES margin_call_notices,
 event TEXT NOT NULL CHECK(event IN('call','liquidation')), threshold INTEGER NOT NULL CHECK(threshold BETWEEN 111 AND 200),
 hours INTEGER NOT NULL CHECK(hours IN(1,4,12,24)), mark INTEGER NOT NULL CHECK(mark BETWEEN 1 AND 100000000000000000),
 observed_ms INTEGER NOT NULL, created_ms INTEGER NOT NULL CHECK(created_ms-observed_ms BETWEEN 0 AND 90000),
 journal_before INTEGER NOT NULL CHECK(journal_before>=0), quote_free INTEGER NOT NULL, quote_held INTEGER NOT NULL,
 base_free INTEGER NOT NULL, base_held INTEGER NOT NULL, quote_owed INTEGER NOT NULL, base_owed INTEGER NOT NULL,
 CHECK(min(quote_free,quote_held,base_free,base_held,quote_owed,base_owed)>=0)
);
CREATE UNIQUE INDEX IF NOT EXISTS margin_call_first ON margin_call_notices(cycle) WHERE previous IS NULL;
CREATE INDEX IF NOT EXISTS margin_call_latest ON margin_call_notices(cycle,seq DESC);
CREATE INDEX IF NOT EXISTS margin_call_owner ON margin_call_notices(uid,seq DESC);
CREATE INDEX IF NOT EXISTS margin_call_pair ON margin_call_notices(uid,symbol,seq DESC);
CREATE INDEX IF NOT EXISTS margin_call_market ON margin_call_notices(symbol,seq DESC);
CREATE TABLE IF NOT EXISTS margin_call_delivery (
 seq INTEGER PRIMARY KEY REFERENCES margin_call_notices, state TEXT NOT NULL DEFAULT 'queued' CHECK(state IN('queued','sending','sent','obsolete','unbound')),
 ready_ms INTEGER NOT NULL, attempts INTEGER NOT NULL DEFAULT 0 CHECK(attempts>=0),
 lease TEXT, delivered_ms INTEGER, transport TEXT CHECK(transport IN('smtp','local-mailbox')),
 CHECK((state='sending')=(lease IS NOT NULL)), CHECK((state='sent')=(delivered_ms IS NOT NULL)), CHECK((state='sent')=(transport IS NOT NULL))
);
CREATE INDEX IF NOT EXISTS margin_call_mail_due ON margin_call_delivery(ready_ms,seq) WHERE state IN('queued','sending');
CREATE TABLE IF NOT EXISTS margin_call_debt_checks (
 event INTEGER NOT NULL REFERENCES margin_call_notices, asset TEXT NOT NULL, through_event INTEGER NOT NULL CHECK(through_event>=0),
 loan_event INTEGER REFERENCES margin_loan_events, evaluated INTEGER NOT NULL, updated INTEGER NOT NULL,
 principal INTEGER NOT NULL CHECK(principal>=0), interest INTEGER NOT NULL CHECK(interest>=0),
 carry INTEGER NOT NULL CHECK(carry>=0 AND carry<3153600000), PRIMARY KEY(event,asset)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS margin_call_reads (
 uid TEXT PRIMARY KEY REFERENCES users, through_event INTEGER NOT NULL REFERENCES margin_call_notices
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS margin_call_seen (
 event INTEGER PRIMARY KEY REFERENCES margin_call_notices
);
CREATE TABLE IF NOT EXISTS margin_call_heads(uid TEXT PRIMARY KEY REFERENCES users, revision INTEGER NOT NULL CHECK(revision>0)) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS margin_call_arrived AFTER INSERT ON margin_call_notices BEGIN
 INSERT INTO margin_call_heads VALUES(NEW.uid,1) ON CONFLICT(uid) DO UPDATE SET revision=revision+1;
END;
CREATE TRIGGER IF NOT EXISTS margin_call_read_one AFTER INSERT ON margin_call_seen BEGIN
 INSERT INTO margin_call_heads SELECT uid,1 FROM margin_call_notices WHERE seq=NEW.event ON CONFLICT(uid) DO UPDATE SET revision=revision+1;
END;
CREATE TRIGGER IF NOT EXISTS margin_call_read_first AFTER INSERT ON margin_call_reads BEGIN
 INSERT INTO margin_call_heads VALUES(NEW.uid,1) ON CONFLICT(uid) DO UPDATE SET revision=revision+1;
END;
CREATE TRIGGER IF NOT EXISTS margin_call_read_more AFTER UPDATE OF through_event ON margin_call_reads WHEN NEW.through_event>OLD.through_event BEGIN
 UPDATE margin_call_heads SET revision=revision+1 WHERE uid=NEW.uid;
END;
