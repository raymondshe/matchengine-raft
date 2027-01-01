-- All orders for one direction commit together with the customer command.
CREATE TABLE IF NOT EXISTS position_reductions(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, uid TEXT NOT NULL REFERENCES users(id),
 symbol TEXT NOT NULL CHECK(symbol IN('BTC','ETH','BNB','SOL')),
 direction TEXT NOT NULL CHECK(direction IN('long','short')),
 quantity INTEGER NOT NULL CHECK(quantity>0), created_ms INTEGER NOT NULL, nonce TEXT NOT NULL,

 request TEXT NOT NULL CHECK(json_valid(request)), receipt TEXT NOT NULL CHECK(json_valid(receipt)),
 UNIQUE(uid,nonce)
) STRICT;
CREATE TABLE IF NOT EXISTS position_reduce_orders(
 reduction TEXT NOT NULL REFERENCES position_reductions(id), ordinal INTEGER NOT NULL CHECK(ordinal BETWEEN 0 AND 31),
 order_id TEXT NOT NULL UNIQUE REFERENCES orders(id), contract TEXT NOT NULL REFERENCES contracts(id),
 PRIMARY KEY(reduction, ordinal), UNIQUE(reduction,contract)
) STRICT;
CREATE INDEX IF NOT EXISTS reduction_origin ON position_reduce_orders(contract,reduction);
CREATE INDEX IF NOT EXISTS reduction_owner ON position_reductions(uid,seq DESC);
CREATE INDEX IF NOT EXISTS reduction_pair ON position_reductions(uid,symbol,seq DESC);
CREATE INDEX IF NOT EXISTS reduction_market ON position_reductions(symbol,seq DESC);
CREATE INDEX IF NOT EXISTS reduction_audit ON audit(target,actor) WHERE action='position_reduce';
CREATE TRIGGER IF NOT EXISTS reduction_keep BEFORE DELETE ON position_reductions BEGIN SELECT RAISE(ABORT,'retain reduction'); END;
CREATE TRIGGER IF NOT EXISTS reduction_fixed BEFORE UPDATE ON position_reductions BEGIN SELECT RAISE(ABORT,'immutable reduction'); END;
CREATE TRIGGER IF NOT EXISTS reduction_order_keep BEFORE DELETE ON position_reduce_orders BEGIN SELECT RAISE(ABORT,'retain reduction lot'); END;
CREATE TRIGGER IF NOT EXISTS reduction_order_fixed BEFORE UPDATE ON position_reduce_orders BEGIN SELECT RAISE(ABORT,'immutable reduction lot'); END;
