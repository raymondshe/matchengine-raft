-- Each batch is one signed instructions record. Each line reuses the existing
-- per-asset repayment journal. Its external transfers share the batch ID.
CREATE TABLE IF NOT EXISTS margin_repay_batches(
 seq INTEGER PRIMARY KEY CHECK(seq>0),id TEXT NOT NULL UNIQUE,uid TEXT NOT NULL REFERENCES users(id),
 nonce TEXT NOT NULL,at_ms INTEGER NOT NULL CHECK(at_ms>0),size INTEGER NOT NULL CHECK(size BETWEEN 1 AND 8),
 intent TEXT NOT NULL CHECK(json_valid(intent)),basis TEXT NOT NULL CHECK(json_valid(basis)),
 receipt TEXT NOT NULL CHECK(json_valid(receipt)),UNIQUE(uid,nonce),
 FOREIGN KEY(uid,nonce) REFERENCES commands(uid,nonce) DEFERRABLE INITIALLY DEFERRED
) STRICT;
CREATE INDEX IF NOT EXISTS mr_owner ON margin_repay_batches(uid,seq);
CREATE TABLE IF NOT EXISTS margin_repay_lines(
 batch TEXT NOT NULL REFERENCES margin_repay_batches(id),ordinal INTEGER NOT NULL CHECK(ordinal BETWEEN 0 AND 7),
 symbol TEXT NOT NULL CHECK(symbol IN('ETH','BTC','SOL','BNB')),asset TEXT NOT NULL CHECK(asset=symbol OR asset='USDT'),
 repayment TEXT NOT NULL UNIQUE REFERENCES margin_loan_events(reference),
 PRIMARY KEY(batch,ordinal),UNIQUE(batch,symbol,asset)
) STRICT;
CREATE INDEX IF NOT EXISTS mr_pair ON margin_repay_lines(symbol,asset,batch);
CREATE TRIGGER IF NOT EXISTS mr_batch_fixed BEFORE UPDATE ON margin_repay_batches BEGIN SELECT RAISE(ABORT,'fixed repayment batch');END;
CREATE TRIGGER IF NOT EXISTS mr_batch_keep BEFORE DELETE ON margin_repay_batches BEGIN SELECT RAISE(ABORT,'retain repayment batch');END;
CREATE TRIGGER IF NOT EXISTS mr_line_fixed BEFORE UPDATE ON margin_repay_lines BEGIN SELECT RAISE(ABORT,'fixed repayment line');END;
CREATE TRIGGER IF NOT EXISTS mr_line_keep BEFORE DELETE ON margin_repay_lines BEGIN SELECT RAISE(ABORT,'retain repayment line');END;
CREATE TRIGGER IF NOT EXISTS mr_match BEFORE INSERT ON margin_repay_lines WHEN NOT EXISTS(
 SELECT 1 FROM margin_repay_batches b JOIN margin_loan_events e ON e.reference=NEW.repayment
 WHERE b.id=NEW.batch AND e.uid=b.uid AND e.symbol=NEW.symbol AND e.asset=NEW.asset AND e.action='repay'
 AND e.source='wallet_repay' AND e.order_id IS NULL AND NEW.ordinal<b.size
 AND json_extract(b.receipt,'$.items['||NEW.ordinal||'].repayment')=e.reference
) BEGIN SELECT RAISE(ABORT,'unmatched repayment');END;
CREATE INDEX IF NOT EXISTS mr_audit ON audit(target,actor) WHERE action='wallet_repay';
CREATE INDEX IF NOT EXISTS mr_postings ON movements(ref) WHERE reason IN ('多账户还款划出','多账户还款划入');
