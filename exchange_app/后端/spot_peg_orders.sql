CREATE TABLE IF NOT EXISTS spot_peg_orders(
 order_id TEXT PRIMARY KEY NOT NULL REFERENCES orders(id),
 amendment INTEGER UNIQUE REFERENCES order_amendments(seq),
 snapshot TEXT NOT NULL CHECK(json_valid(snapshot) AND
   json_extract(snapshot,'$.source') IS 'venue-spot' AND
   json_extract(snapshot,'$.pegPriceType') IN ('PRIMARY_PEG','MARKET_PEG') AND
   json_extract(snapshot,'$.pegOffsetType') IS 'PRICE_LEVEL' AND
   json_type(snapshot,'$.pegOffsetValue') IS 'integer' AND json_extract(snapshot,'$.pegOffsetValue') BETWEEN 0 AND 100 AND
   json_type(snapshot,'$.levels') IS 'array' AND json_array_length(snapshot,'$.levels') IS json_extract(snapshot,'$.level') AND
   json_extract(snapshot,'$.level') IS json_extract(snapshot,'$.pegOffsetValue')+1 AND
   json_type(snapshot,'$.peggedPrice') IS 'text' AND
   json_extract(snapshot,'$.peggedPrice') IS json_extract(snapshot,'$.levels[#-1]'))
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS spot_peg_orders_no_update BEFORE UPDATE ON spot_peg_orders
 BEGIN SELECT RAISE(ABORT,'immutable spot peg'); END;
CREATE TRIGGER IF NOT EXISTS spot_peg_orders_no_delete BEFORE DELETE ON spot_peg_orders
 BEGIN SELECT RAISE(ABORT,'immutable spot peg'); END;
CREATE TRIGGER IF NOT EXISTS spot_peg_orders_no_replace BEFORE INSERT ON spot_peg_orders
 WHEN EXISTS(SELECT 1 FROM spot_peg_orders WHERE order_id=NEW.order_id OR amendment=NEW.amendment)
 BEGIN SELECT RAISE(ABORT,'duplicate spot peg'); END;
CREATE INDEX IF NOT EXISTS commands_spot_peg ON commands(json_extract(result,'$.id'))
 WHERE json_type(result,'$.spotPeg')='object';
