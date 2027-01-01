CREATE TABLE IF NOT EXISTS position_margin_terms(
 contract_id TEXT PRIMARY KEY REFERENCES contracts(id),
 long_leverage INTEGER CHECK(long_leverage IN (1,2,3,5,10)), short_leverage INTEGER CHECK(short_leverage IN (1,2,3,5,10)),
 long_floor INTEGER NOT NULL CHECK(long_floor>=0), short_floor INTEGER NOT NULL CHECK(short_floor>=0),
 CHECK(long_leverage IS NULL OR long_floor=0), CHECK(short_leverage IS NULL OR short_floor=0)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS position_margin_changes(
 seq INTEGER PRIMARY KEY, ref TEXT NOT NULL UNIQUE, quote_tag TEXT NOT NULL UNIQUE, contract_id TEXT NOT NULL REFERENCES contracts(id),
 uid TEXT NOT NULL REFERENCES users(id), symbol TEXT NOT NULL, side TEXT NOT NULL CHECK(side IN ('long','short')),
 direction TEXT NOT NULL CHECK(direction IN ('add','remove')), amount INTEGER NOT NULL CHECK(amount>0),
 margin_before INTEGER NOT NULL, margin_after INTEGER NOT NULL, free_after INTEGER NOT NULL,
 lot_quantity INTEGER NOT NULL, mark INTEGER NOT NULL, marked_ms INTEGER NOT NULL,
 trigger_before INTEGER, trigger_after INTEGER, created_ms INTEGER NOT NULL,
 CHECK(margin_after=margin_before+CASE direction WHEN 'add' THEN amount ELSE -amount END)
);
CREATE INDEX IF NOT EXISTS position_margin_owner ON position_margin_changes(uid,seq DESC);
CREATE INDEX IF NOT EXISTS position_margin_lot ON position_margin_changes(contract_id,seq DESC);
CREATE INDEX IF NOT EXISTS position_margin_party ON position_margin_changes(uid,contract_id,seq DESC);
