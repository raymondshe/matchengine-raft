CREATE TABLE IF NOT EXISTS order_chart_drawings (
    order_id TEXT PRIMARY KEY REFERENCES order_chart_origins(order_id),
    tool TEXT NOT NULL CHECK(tool IN ('exchangeRangeRuler','segment','horizontalStraightLine','priceChannelLine','fibonacciLine','rayLine','straightLine','verticalStraightLine','horizontalRayLine','parallelStraightLine')),
    point INTEGER NOT NULL CHECK(point >= 0 AND point < CASE
        WHEN tool IN ('horizontalStraightLine','verticalStraightLine') THEN 1
        WHEN tool IN ('priceChannelLine','parallelStraightLine') THEN 3 ELSE 2 END),
    at_ms INTEGER NOT NULL CHECK(at_ms >= 1230739200000 AND at_ms % 1000 = 0)
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS chart_drawing_insert BEFORE INSERT ON order_chart_drawings
WHEN NOT EXISTS(SELECT 1 FROM order_chart_origins WHERE order_id=NEW.order_id AND field='cursor' AND open_ms<=NEW.at_ms)
  OR EXISTS(SELECT 1 FROM order_chart_drawings WHERE order_id=NEW.order_id)
BEGIN SELECT RAISE(ABORT,'invalid drawing reference'); END;
CREATE TRIGGER IF NOT EXISTS chart_drawing_no_update BEFORE UPDATE ON order_chart_drawings
BEGIN SELECT RAISE(ABORT,'immutable drawing anchor'); END;
CREATE TRIGGER IF NOT EXISTS chart_drawing_no_delete BEFORE DELETE ON order_chart_drawings
BEGIN SELECT RAISE(ABORT,'retained drawing anchor'); END;
CREATE TRIGGER IF NOT EXISTS chart_drawing_keep_origin BEFORE UPDATE ON order_chart_origins
WHEN EXISTS(SELECT 1 FROM order_chart_drawings WHERE order_id=OLD.order_id)
BEGIN SELECT RAISE(ABORT,'immutable drawing price'); END;
CREATE TRIGGER IF NOT EXISTS chart_drawing_retain_origin BEFORE DELETE ON order_chart_origins
WHEN EXISTS(SELECT 1 FROM order_chart_drawings WHERE order_id=OLD.order_id)
BEGIN SELECT RAISE(ABORT,'retained drawing price'); END;
CREATE TRIGGER IF NOT EXISTS chart_drawing_no_replace_origin BEFORE INSERT ON order_chart_origins
WHEN EXISTS(SELECT 1 FROM order_chart_drawings WHERE order_id=NEW.order_id)
BEGIN SELECT RAISE(ABORT,'retained drawing price'); END;
CREATE INDEX IF NOT EXISTS chart_drawing_receipts ON commands(json_extract(result,'$.id'))
WHERE json_extract(result,'$.chartPrice.field')='drawing';
