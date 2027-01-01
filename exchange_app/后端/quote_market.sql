CREATE TABLE IF NOT EXISTS spot_quote_orders(
 order_id TEXT PRIMARY KEY REFERENCES orders(id), requested INTEGER NOT NULL CHECK(requested>0),
 sized_base INTEGER NOT NULL CHECK(sized_base>0), estimated_base INTEGER NOT NULL CHECK(estimated_base>=0), estimated_quote INTEGER NOT NULL CHECK(estimated_quote BETWEEN 0 AND requested),
 gross INTEGER NOT NULL CHECK(gross BETWEEN 0 AND requested), executed INTEGER NOT NULL CHECK(executed>=0),
 prevented_quote INTEGER NOT NULL CHECK(prevented_quote BETWEEN 0 AND requested-gross),
 fee INTEGER NOT NULL CHECK(fee>=0), fee_asset TEXT NOT NULL, max_base INTEGER CHECK(max_base>0),
 outcome TEXT NOT NULL CHECK(outcome IN ('target','step','liquidity','prevention','sized')),
 hold_move INTEGER NOT NULL UNIQUE REFERENCES movements(seq), return_move INTEGER UNIQUE REFERENCES movements(seq),
 returned INTEGER NOT NULL CHECK(returned>=0), at_ms INTEGER NOT NULL CHECK(at_ms>0)
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS spot_quote_fixed BEFORE UPDATE ON spot_quote_orders
 BEGIN SELECT RAISE(ABORT,'immutable quote market authorization'); END;
CREATE TRIGGER IF NOT EXISTS spot_quote_keep BEFORE DELETE ON spot_quote_orders
 BEGIN SELECT RAISE(ABORT,'retained quote market authorization'); END;
CREATE INDEX IF NOT EXISTS spot_quote_command_receipt ON commands(uid,json_extract(result,'$.id')) WHERE json_type(result,'$.quoteOrder')='object';
