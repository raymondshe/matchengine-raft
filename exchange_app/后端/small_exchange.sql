-- An exchange batch owns one immutable instant fill per selected source.
-- Neither quotes nor unsuccessful attempts consume the hourly allowance.
CREATE TABLE IF NOT EXISTS small_batches(
 seq INTEGER PRIMARY KEY, id TEXT UNIQUE NOT NULL, owner TEXT NOT NULL REFERENCES users(id),
 wallet TEXT NOT NULL CHECK(wallet IN ('funding','spot')),
 target TEXT NOT NULL CHECK(target IN ('BNB','BTC','ETH','USDT')),
 ceiling INTEGER NOT NULL CHECK(ceiling IN (5,10,20)),
 n INTEGER NOT NULL CHECK(n BETWEEN 1 AND 4), receive INTEGER NOT NULL CHECK(receive>0),
 fee INTEGER NOT NULL CHECK(fee>=0), quoted_ms INTEGER NOT NULL,
 booked_ms INTEGER NOT NULL CHECK(booked_ms>=quoted_ms AND booked_ms<quoted_ms+10000),
 nonce TEXT NOT NULL, request TEXT NOT NULL CHECK(json_valid(request)), receipt TEXT NOT NULL CHECK(json_valid(receipt)), UNIQUE(owner,nonce)
) STRICT;
CREATE TABLE IF NOT EXISTS small_legs(
 batch TEXT NOT NULL REFERENCES small_batches(id), ordinal INTEGER NOT NULL CHECK(ordinal BETWEEN 0 AND 3),
 source TEXT NOT NULL CHECK(source IN ('USDT','BTC','ETH','BNB','SOL')),
 fill TEXT UNIQUE NOT NULL REFERENCES convert_fills(id),
 held INTEGER NOT NULL CHECK(held>=0),
 live_from INTEGER NOT NULL CHECK(live_from>0), live_to INTEGER NOT NULL CHECK(live_to>0),
 from_ms INTEGER NOT NULL, to_ms INTEGER NOT NULL,
 PRIMARY KEY(batch,ordinal), UNIQUE(batch,source)
) STRICT;
CREATE INDEX IF NOT EXISTS small_owner_seq ON small_batches(owner,seq DESC);
CREATE INDEX IF NOT EXISTS small_history_target ON small_batches(target,seq DESC);
CREATE INDEX IF NOT EXISTS small_event ON audit(target,actor) WHERE action='convert_small';
CREATE TRIGGER IF NOT EXISTS small_interval BEFORE INSERT ON small_batches
 WHEN NEW.booked_ms < (SELECT booked_ms+3600000 FROM small_batches WHERE owner=NEW.owner ORDER BY seq DESC LIMIT 1)
 BEGIN SELECT RAISE(ABORT,'small exchange cooldown'); END;
CREATE TRIGGER IF NOT EXISTS small_batch_fixed BEFORE UPDATE ON small_batches BEGIN SELECT RAISE(ABORT,'immutable small exchange'); END;
CREATE TRIGGER IF NOT EXISTS small_batch_keep BEFORE DELETE ON small_batches BEGIN SELECT RAISE(ABORT,'retain small exchange'); END;
CREATE TRIGGER IF NOT EXISTS small_leg_fixed BEFORE UPDATE ON small_legs BEGIN SELECT RAISE(ABORT,'immutable small fill'); END;
CREATE TRIGGER IF NOT EXISTS small_leg_keep BEFORE DELETE ON small_legs BEGIN SELECT RAISE(ABORT,'retain small fill'); END;
