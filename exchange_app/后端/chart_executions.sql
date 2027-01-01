CREATE TABLE IF NOT EXISTS order_chart_executions (
 order_id TEXT PRIMARY KEY REFERENCES order_chart_origins(order_id),
 fill_seq INTEGER NOT NULL REFERENCES fills(seq),
 at_ms INTEGER NOT NULL CHECK(at_ms>0),
 precision TEXT NOT NULL CHECK(precision IN ('ms','s'))
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS chart_execution_fill ON order_chart_executions(fill_seq);
CREATE TRIGGER IF NOT EXISTS chart_execution_verify BEFORE INSERT ON order_chart_executions
 WHEN NOT EXISTS(SELECT 1 FROM fills f JOIN orders o ON o.id=NEW.order_id
   JOIN order_chart_origins p ON p.order_id=o.id
   WHERE f.seq=NEW.fill_seq AND f.venue=o.venue AND f.symbol=o.symbol AND f.price=p.price
     AND p.source='venue-'||o.venue AND p.field='cursor'
     AND NEW.at_ms=f.created*1000+coalesce(f.subsecond_ms,0)
     AND NEW.precision=CASE WHEN f.subsecond_ms IS NULL THEN 's' ELSE 'ms' END)
 BEGIN SELECT RAISE(ABORT,'invalid chart execution reference'); END;
CREATE TRIGGER IF NOT EXISTS chart_execution_immutable BEFORE UPDATE ON order_chart_executions
 BEGIN SELECT RAISE(ABORT,'chart execution reference is immutable'); END;
CREATE TRIGGER IF NOT EXISTS chart_execution_retain BEFORE DELETE ON order_chart_executions
 BEGIN SELECT RAISE(ABORT,'chart execution reference is retained'); END;
CREATE TRIGGER IF NOT EXISTS chart_execution_keep_fill BEFORE UPDATE ON fills
 WHEN EXISTS(SELECT 1 FROM order_chart_executions WHERE fill_seq=OLD.seq)
 BEGIN SELECT RAISE(ABORT,'referenced execution is immutable'); END;
CREATE TRIGGER IF NOT EXISTS chart_execution_retain_fill BEFORE DELETE ON fills
 WHEN EXISTS(SELECT 1 FROM order_chart_executions WHERE fill_seq=OLD.seq)
 BEGIN SELECT RAISE(ABORT,'referenced execution is retained'); END;
CREATE TRIGGER IF NOT EXISTS chart_execution_keep_origin BEFORE UPDATE ON order_chart_origins
 WHEN EXISTS(SELECT 1 FROM order_chart_executions WHERE order_id=OLD.order_id)
 BEGIN SELECT RAISE(ABORT,'execution price origin is immutable'); END;
CREATE TRIGGER IF NOT EXISTS chart_execution_retain_origin BEFORE DELETE ON order_chart_origins
 WHEN EXISTS(SELECT 1 FROM order_chart_executions WHERE order_id=OLD.order_id)
 BEGIN SELECT RAISE(ABORT,'execution price origin is retained'); END;
