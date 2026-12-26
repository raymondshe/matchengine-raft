CREATE TABLE IF NOT EXISTS order_balance_sizes (
 order_id TEXT PRIMARY KEY REFERENCES orders(id),
 percent INTEGER NOT NULL CHECK(percent BETWEEN 1 AND 100),
 asset TEXT NOT NULL CHECK(asset IN ('USDT','BTC','ETH','BNB','SOL')),
 authorized INTEGER NOT NULL CHECK(authorized>0),
 available INTEGER NOT NULL CHECK(available>=0),
 borrowable INTEGER NOT NULL CHECK(borrowable>=0),
 used INTEGER NOT NULL CHECK(used BETWEEN 1 AND authorized),
 borrowed INTEGER NOT NULL CHECK(borrowed BETWEEN 0 AND used AND borrowed<=borrowable),
 price INTEGER NOT NULL CHECK(price>0),
 quantity INTEGER NOT NULL CHECK(quantity>0),
 fee_revision INTEGER NOT NULL CHECK(fee_revision>=0),
 hold_move INTEGER REFERENCES movements(seq)
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS balance_size_no_update BEFORE UPDATE ON order_balance_sizes
BEGIN SELECT RAISE(ABORT,'immutable balance sizing'); END;
CREATE TRIGGER IF NOT EXISTS balance_size_no_delete BEFORE DELETE ON order_balance_sizes
BEGIN SELECT RAISE(ABORT,'immutable balance sizing'); END;
CREATE TRIGGER IF NOT EXISTS balance_size_no_replace BEFORE INSERT ON order_balance_sizes
WHEN EXISTS(SELECT 1 FROM order_balance_sizes WHERE order_id=NEW.order_id)
BEGIN SELECT RAISE(ABORT,'immutable balance sizing'); END;

CREATE INDEX IF NOT EXISTS balance_size_receipts ON commands(json_extract(result,'$.id'))
WHERE json_type(result,'$.balanceSizing')='object';
