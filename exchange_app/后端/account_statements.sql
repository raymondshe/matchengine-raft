CREATE TABLE IF NOT EXISTS account_statements(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, uid TEXT NOT NULL REFERENCES users(id),
 request_key TEXT NOT NULL, terms TEXT NOT NULL, kind TEXT NOT NULL CHECK(kind IN('ledger','trades')),
 start_sec INTEGER NOT NULL, end_sec INTEGER NOT NULL, watermark INTEGER NOT NULL,
 cursor_sec INTEGER NOT NULL, cursor_seq INTEGER NOT NULL DEFAULT 0, cursor_side TEXT NOT NULL DEFAULT '',
 parts INTEGER NOT NULL DEFAULT 0, rows_written INTEGER NOT NULL DEFAULT 0, byte_count INTEGER NOT NULL DEFAULT 0,
 state TEXT NOT NULL DEFAULT 'generating' CHECK(state IN('generating','ready','expired','failed')),
 created_ms INTEGER NOT NULL, next_ms INTEGER NOT NULL, ready_ms INTEGER, expires_ms INTEGER, purged INTEGER NOT NULL DEFAULT 0,
 UNIQUE(uid,request_key)
);
CREATE INDEX IF NOT EXISTS statements_history ON account_statements(uid,seq DESC);
CREATE INDEX IF NOT EXISTS statements_month ON account_statements(uid,created_ms);
CREATE INDEX IF NOT EXISTS statements_due ON account_statements(next_ms,seq) WHERE state='generating';
CREATE INDEX IF NOT EXISTS statements_expiry ON account_statements(expires_ms,seq) WHERE state='ready';
CREATE INDEX IF NOT EXISTS statements_cleanup ON account_statements(seq) WHERE state='failed' AND purged=0;
CREATE INDEX IF NOT EXISTS statement_movement_dates ON movements(uid,created,seq);

CREATE TABLE IF NOT EXISTS statement_csv_parts(
 statement INTEGER NOT NULL REFERENCES account_statements(seq), part INTEGER NOT NULL, sha256 TEXT NOT NULL, data BLOB NOT NULL,
 PRIMARY KEY(statement,part)
) WITHOUT ROWID;
-- A pending isolated-margin fee can settle after the export was requested.
CREATE TABLE IF NOT EXISTS statement_pending_fees(
 statement INTEGER NOT NULL REFERENCES account_statements(seq), fee INTEGER NOT NULL REFERENCES bnb_fee_fills(seq),
 PRIMARY KEY(statement,fee)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS statement_unsettled_fees ON bnb_fee_fills(uid,fill_seq) WHERE state='pending';
CREATE TABLE IF NOT EXISTS statement_ready_mail(
 seq INTEGER PRIMARY KEY REFERENCES account_statements(seq), mail_id TEXT NOT NULL UNIQUE,
 state TEXT NOT NULL DEFAULT 'queued', attempts INTEGER NOT NULL DEFAULT 0, ready_ms INTEGER NOT NULL,
 lease TEXT, delivered_ms INTEGER, transport TEXT
);
CREATE INDEX IF NOT EXISTS statement_mail_due ON statement_ready_mail(ready_ms,seq) WHERE state IN('queued','sending');
