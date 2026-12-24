-- Fixed TP/SL and a trailing stop have independent identities on the same bilateral lot.
CREATE TABLE IF NOT EXISTS exit_plans(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE,
 uid TEXT NOT NULL REFERENCES users(id), contract_id TEXT NOT NULL REFERENCES contracts(id),
 strategy TEXT NOT NULL DEFAULT 'fixed' CHECK(strategy IN ('fixed','trailing')),
 symbol TEXT NOT NULL, working TEXT NOT NULL CHECK(working IN ('mark','contract')), is_long INTEGER NOT NULL CHECK(is_long IN (0,1)),
 quantity INTEGER CHECK(quantity>0 AND quantity%10000=0),
 high_trigger INTEGER CHECK(high_trigger>0), low_trigger INTEGER CHECK(low_trigger>0),
 high_limit INTEGER CHECK(high_limit IS NULL OR (high_limit>0 AND high_trigger IS NOT NULL)),
 low_limit INTEGER CHECK(low_limit IS NULL OR (low_limit>0 AND low_trigger IS NOT NULL)),
 high_tif TEXT NOT NULL DEFAULT 'GTC' CHECK(high_tif IN ('GTC','IOC','FOK')),
 low_tif TEXT NOT NULL DEFAULT 'GTC' CHECK(low_tif IN ('GTC','IOC','FOK')),
 state TEXT NOT NULL CHECK(state IN ('armed','triggered','expired','cancelled','replaced')),
 leg TEXT CHECK(leg IN ('takeProfit','stopLoss','trailingStop')), observed_price INTEGER, observed_ms INTEGER, observed_seq INTEGER,
 order_id TEXT UNIQUE REFERENCES orders(id), reason TEXT NOT NULL DEFAULT '',
 created_ms INTEGER NOT NULL, updated_ms INTEGER NOT NULL,
 stp_mode TEXT CHECK(stp_mode IN ('EXPIRE_MAKER','EXPIRE_TAKER','EXPIRE_BOTH')),
 CHECK((strategy='fixed')=(high_trigger IS NOT NULL OR low_trigger IS NOT NULL)), CHECK(high_trigger>low_trigger),
 CHECK(leg IS NULL OR ((leg='trailingStop')=(strategy='trailing')))
);
