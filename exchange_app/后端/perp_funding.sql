-- Each symbol has one persistent, in-progress eight-hour UTC window.
CREATE TABLE IF NOT EXISTS perp_funding_windows(
 symbol TEXT PRIMARY KEY, ends_ms INTEGER NOT NULL, last_slot INTEGER NOT NULL DEFAULT 0,
 last_good INTEGER NOT NULL DEFAULT 0, samples INTEGER NOT NULL DEFAULT 0,
 weights INTEGER NOT NULL DEFAULT 0, weighted INTEGER NOT NULL DEFAULT 0,
 quality TEXT NOT NULL DEFAULT 'waiting', bid INTEGER, ask INTEGER, index_price INTEGER
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS funding_due ON perp_funding_windows(ends_ms);
CREATE TABLE IF NOT EXISTS perp_funding_observations(
 symbol TEXT NOT NULL, slot_ms INTEGER NOT NULL, index_price INTEGER NOT NULL,
 bid INTEGER NOT NULL, ask INTEGER NOT NULL, premium INTEGER NOT NULL,
 observed_ms INTEGER NOT NULL, marked_ms INTEGER NOT NULL,
 PRIMARY KEY(symbol,slot_ms), CHECK(index_price>0 AND bid>0 AND ask>=bid),
 CHECK(observed_ms>=slot_ms AND observed_ms<slot_ms+5000 AND marked_ms BETWEEN observed_ms-90000 AND observed_ms)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS perp_funding_periods(
 seq INTEGER PRIMARY KEY, symbol TEXT NOT NULL, ends_ms INTEGER NOT NULL, through_ms INTEGER NOT NULL,
 state TEXT NOT NULL CHECK(state IN ('settled','coverage','closing_depth','mark','offline')),
 samples INTEGER NOT NULL, premium INTEGER, rate INTEGER, mark INTEGER, marked_ms INTEGER, mark_watermark INTEGER,
 contracts INTEGER NOT NULL DEFAULT 0, paid TEXT NOT NULL DEFAULT '0', shortfall TEXT NOT NULL DEFAULT '0',
 UNIQUE(symbol,ends_ms), CHECK(through_ms>=ends_ms)
);
CREATE INDEX IF NOT EXISTS funding_market_history ON perp_funding_periods(symbol,seq DESC);
CREATE TABLE IF NOT EXISTS perp_funding_payments(
 seq INTEGER PRIMARY KEY, period INTEGER NOT NULL REFERENCES perp_funding_periods(seq),
 contract TEXT NOT NULL REFERENCES contracts(id), payer TEXT NOT NULL REFERENCES users(id),
 payee TEXT NOT NULL REFERENCES users(id), quantity INTEGER NOT NULL CHECK(quantity>0),
 expected INTEGER NOT NULL CHECK(expected>=0), from_free INTEGER NOT NULL CHECK(from_free>=0),
 from_margin INTEGER NOT NULL CHECK(from_margin>=0), ref TEXT NOT NULL UNIQUE,
 UNIQUE(period,contract), CHECK(payer<>payee AND from_free+from_margin<=expected)
);
CREATE INDEX IF NOT EXISTS funding_payer_history ON perp_funding_payments(payer,seq DESC);
CREATE INDEX IF NOT EXISTS funding_payee_history ON perp_funding_payments(payee,seq DESC);
CREATE INDEX IF NOT EXISTS funding_lot_history ON perp_funding_payments(contract,seq DESC);
CREATE INDEX IF NOT EXISTS funding_journal_refs ON movements(ref,seq)
 WHERE substr(ref,1,3)='PF-' OR reason IN ('永续资金费支出','永续资金费收入');
CREATE INDEX IF NOT EXISTS futures_wallet_journal ON movements(uid,seq) WHERE wallet='futures' AND asset='USDT';
