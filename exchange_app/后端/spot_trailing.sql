-- Prices have a 0.01 USDT tick (1,000,000 accounting units). Divide before multiplying
-- to retain the exact callback line even at the maximum supported price.
CREATE TABLE IF NOT EXISTS spot_trail_bands(
 id INTEGER PRIMARY KEY, symbol TEXT NOT NULL, side TEXT NOT NULL CHECK(side IN('buy','sell')),
 delta INTEGER NOT NULL CHECK(delta BETWEEN 10 AND 2000),
 extreme INTEGER NOT NULL CHECK(extreme>0 AND extreme%1000000=0 AND extreme<=100000000000000000),
 extreme_fill INTEGER NOT NULL REFERENCES fills(seq),
 stop INTEGER GENERATED ALWAYS AS ((extreme/10000)*(10000+CASE side WHEN 'buy' THEN delta ELSE -delta END)) STORED
);
CREATE INDEX IF NOT EXISTS spot_trail_extreme ON spot_trail_bands(symbol,side,extreme);
CREATE INDEX IF NOT EXISTS spot_trail_stop ON spot_trail_bands(symbol,side,stop);
CREATE INDEX IF NOT EXISTS spot_trail_cohort ON spot_trail_bands(symbol,side,delta,extreme_fill);

CREATE TABLE IF NOT EXISTS spot_trail_legs(
 plan TEXT NOT NULL REFERENCES spot_plans(id),leg TEXT NOT NULL CHECK(leg IN('takeProfit','stopLoss')),
 symbol TEXT NOT NULL,side TEXT NOT NULL CHECK(side IN('buy','sell')),delta INTEGER NOT NULL CHECK(delta BETWEEN 10 AND 2000),
 activation INTEGER CHECK(activation>0 AND activation%1000000=0),
 upper_gate INTEGER GENERATED ALWAYS AS (activation IS NULL OR ((side='sell')=(leg='takeProfit'))) STORED,
 gate INTEGER GENERATED ALWAYS AS (coalesce(activation,0)) STORED,
 start_fill INTEGER REFERENCES fills(seq),band INTEGER REFERENCES spot_trail_bands(id),
 end_fill INTEGER REFERENCES fills(seq),final_extreme INTEGER REFERENCES fills(seq),
 PRIMARY KEY(plan,leg), CHECK(end_fill IS NULL OR band IS NULL)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS spot_trail_wait ON spot_trail_legs(symbol,upper_gate,gate) WHERE end_fill IS NULL AND start_fill IS NULL;
CREATE INDEX IF NOT EXISTS spot_trail_members ON spot_trail_legs(band) WHERE band IS NOT NULL;

-- The first crossing of either leg and its resolution must commit together. An older
-- matcher may maintain the shared bands, but cannot skip a crossing in an intermediate print.
CREATE TABLE IF NOT EXISTS spot_trail_resolutions(
 plan TEXT NOT NULL REFERENCES spot_plans(id),fill INTEGER NOT NULL REFERENCES fills(seq),
 winner TEXT NOT NULL CHECK(winner IN('takeProfit','stopLoss')),PRIMARY KEY(plan,fill)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS spot_trail_hits(
 plan TEXT NOT NULL,leg TEXT NOT NULL,fill INTEGER NOT NULL REFERENCES fills(seq),
 PRIMARY KEY(plan,leg),FOREIGN KEY(plan,leg) REFERENCES spot_trail_legs(plan,leg),
 FOREIGN KEY(plan,fill) REFERENCES spot_trail_resolutions(plan,fill) DEFERRABLE INITIALLY DEFERRED
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS spot_trail_crossing ON spot_trail_hits(fill,plan,leg);
CREATE TABLE IF NOT EXISTS spot_trail_list_activations(
 working_id TEXT PRIMARY KEY NOT NULL REFERENCES spot_order_lists(working_id),fill INTEGER NOT NULL REFERENCES fills(seq)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS spot_trail_commands ON commands(json_extract(result,'$.id')) WHERE json_type(result,'$.trailingLegs')='object';

CREATE TRIGGER IF NOT EXISTS spot_trail_seed AFTER UPDATE OF start_fill ON spot_trail_legs
WHEN OLD.start_fill IS NULL AND NEW.start_fill IS NOT NULL BEGIN
 INSERT INTO spot_trail_bands(symbol,side,delta,extreme,extreme_fill)
 SELECT NEW.symbol,NEW.side,NEW.delta,f.price,f.seq FROM fills f WHERE f.seq=NEW.start_fill
 AND NOT EXISTS(SELECT 1 FROM spot_trail_bands WHERE symbol=NEW.symbol AND side=NEW.side AND delta=NEW.delta AND extreme_fill=f.seq);
 UPDATE spot_trail_legs SET band=(SELECT id FROM spot_trail_bands WHERE symbol=NEW.symbol AND side=NEW.side AND delta=NEW.delta AND extreme_fill=NEW.start_fill)
 WHERE plan=NEW.plan AND leg=NEW.leg;
END;
CREATE TRIGGER IF NOT EXISTS spot_trail_collect AFTER UPDATE OF band ON spot_trail_legs
WHEN OLD.band IS NOT NULL AND OLD.band IS NOT NEW.band BEGIN
 DELETE FROM spot_trail_bands WHERE id=OLD.band AND NOT EXISTS(SELECT 1 FROM spot_trail_legs WHERE band=OLD.band);
END;
CREATE TRIGGER IF NOT EXISTS spot_trail_merge AFTER UPDATE OF extreme_fill ON spot_trail_bands
WHEN EXISTS(SELECT 1 FROM spot_trail_bands WHERE symbol=NEW.symbol AND side=NEW.side AND delta=NEW.delta AND extreme_fill=NEW.extreme_fill AND id<>NEW.id) BEGIN
 UPDATE spot_trail_legs SET band=(SELECT id FROM spot_trail_bands WHERE symbol=NEW.symbol AND side=NEW.side AND delta=NEW.delta AND extreme_fill=NEW.extreme_fill AND id<>NEW.id LIMIT 1)
 WHERE band=NEW.id;
END;
CREATE TRIGGER IF NOT EXISTS spot_trail_print AFTER INSERT ON fills
WHEN NEW.venue='spot' AND (
 EXISTS(SELECT 1 FROM spot_trail_bands WHERE symbol=NEW.symbol) OR
 EXISTS(SELECT 1 FROM spot_trail_legs WHERE symbol=NEW.symbol AND end_fill IS NULL AND start_fill IS NULL)
) BEGIN
 UPDATE spot_trail_bands SET extreme=NEW.price,extreme_fill=NEW.seq WHERE symbol=NEW.symbol AND side='buy' AND extreme>NEW.price;
 UPDATE spot_trail_bands SET extreme=NEW.price,extreme_fill=NEW.seq WHERE symbol=NEW.symbol AND side='sell' AND extreme<NEW.price;
 UPDATE spot_trail_legs SET start_fill=NEW.seq WHERE symbol=NEW.symbol AND end_fill IS NULL AND start_fill IS NULL AND upper_gate=1 AND gate<=NEW.price;
 UPDATE spot_trail_legs SET start_fill=NEW.seq WHERE symbol=NEW.symbol AND end_fill IS NULL AND start_fill IS NULL AND upper_gate=0 AND gate>=NEW.price;
 INSERT INTO spot_trail_hits(plan,leg,fill)
 SELECT l.plan,l.leg,NEW.seq FROM spot_trail_bands b CROSS JOIN spot_trail_legs l ON l.band=b.id
 WHERE b.symbol=NEW.symbol AND b.side='buy' AND b.stop<=NEW.price
 UNION ALL SELECT l.plan,l.leg,NEW.seq FROM spot_trail_bands b CROSS JOIN spot_trail_legs l ON l.band=b.id
 WHERE b.symbol=NEW.symbol AND b.side='sell' AND b.stop>=NEW.price;
END;
CREATE TRIGGER IF NOT EXISTS spot_trail_finish AFTER UPDATE OF state ON spot_plans
WHEN OLD.state='armed' AND NEW.state<>'armed' AND EXISTS(SELECT 1 FROM spot_trail_legs WHERE plan=NEW.id) BEGIN
 SELECT RAISE(ABORT,'spot trailing stop requires a compatible writer') WHERE NEW.state='queued' AND NEW.winner='takeProfit'
 AND EXISTS(SELECT 1 FROM spot_trail_hits WHERE plan=NEW.id AND leg='stopLoss' AND fill=NEW.observed_seq);
 INSERT INTO spot_trail_resolutions(plan,fill,winner) SELECT NEW.id,NEW.observed_seq,NEW.winner
 WHERE EXISTS(SELECT 1 FROM spot_trail_hits WHERE fill=NEW.observed_seq AND plan=NEW.id);
 UPDATE spot_trail_legs SET end_fill=COALESCE(NEW.observed_seq,(SELECT seq FROM fills WHERE venue='spot' AND symbol=NEW.symbol ORDER BY seq DESC LIMIT 1)),
 final_extreme=(SELECT extreme_fill FROM spot_trail_bands WHERE id=band),band=NULL WHERE plan=NEW.id;
END;
CREATE TRIGGER IF NOT EXISTS spot_trail_list_guard BEFORE UPDATE OF state ON spot_order_lists
WHEN OLD.state='waiting' AND NEW.state IN ('activated','rejected') AND
 (json_type(NEW.take_leg,'$.trailingDelta') IS 'integer' OR json_type(NEW.stop_leg,'$.trailingDelta') IS 'integer')
 AND NOT EXISTS(SELECT 1 FROM spot_trail_list_activations WHERE working_id=NEW.working_id AND fill=NEW.activation_seq)
BEGIN SELECT RAISE(ABORT,'spot trailing follow-up requires a compatible writer'); END;
CREATE TRIGGER IF NOT EXISTS spot_trail_terms_locked BEFORE UPDATE OF plan,leg,symbol,side,delta,activation ON spot_trail_legs
BEGIN SELECT RAISE(ABORT,'immutable spot trailing authorization'); END;
CREATE TRIGGER IF NOT EXISTS spot_trail_ended BEFORE UPDATE ON spot_trail_legs WHEN OLD.end_fill IS NOT NULL
BEGIN SELECT RAISE(ABORT,'final spot trailing history'); END;
CREATE TRIGGER IF NOT EXISTS spot_trail_legs_delete BEFORE DELETE ON spot_trail_legs
BEGIN SELECT RAISE(ABORT,'immutable spot trailing history'); END;
CREATE TRIGGER IF NOT EXISTS spot_trail_legs_insert BEFORE INSERT ON spot_trail_legs WHEN EXISTS(SELECT 1 FROM spot_trail_legs WHERE plan=NEW.plan AND leg=NEW.leg)
BEGIN SELECT RAISE(ABORT,'immutable spot trailing history'); END;
CREATE TRIGGER IF NOT EXISTS spot_trail_hits_update BEFORE UPDATE ON spot_trail_hits
BEGIN SELECT RAISE(ABORT,'immutable spot trailing history'); END;
CREATE TRIGGER IF NOT EXISTS spot_trail_hits_delete BEFORE DELETE ON spot_trail_hits
BEGIN SELECT RAISE(ABORT,'immutable spot trailing history'); END;
CREATE TRIGGER IF NOT EXISTS spot_trail_hits_insert BEFORE INSERT ON spot_trail_hits WHEN EXISTS(SELECT 1 FROM spot_trail_hits WHERE plan=NEW.plan AND leg=NEW.leg)
BEGIN SELECT RAISE(ABORT,'immutable spot trailing history'); END;
CREATE TRIGGER IF NOT EXISTS spot_trail_resolutions_update BEFORE UPDATE ON spot_trail_resolutions
BEGIN SELECT RAISE(ABORT,'immutable spot trailing history'); END;
CREATE TRIGGER IF NOT EXISTS spot_trail_resolutions_delete BEFORE DELETE ON spot_trail_resolutions
BEGIN SELECT RAISE(ABORT,'immutable spot trailing history'); END;
CREATE TRIGGER IF NOT EXISTS spot_trail_resolutions_insert BEFORE INSERT ON spot_trail_resolutions WHEN EXISTS(SELECT 1 FROM spot_trail_resolutions WHERE plan=NEW.plan AND fill=NEW.fill)
BEGIN SELECT RAISE(ABORT,'immutable spot trailing history'); END;
CREATE TRIGGER IF NOT EXISTS spot_trail_list_activations_update BEFORE UPDATE ON spot_trail_list_activations
BEGIN SELECT RAISE(ABORT,'immutable spot trailing history'); END;
CREATE TRIGGER IF NOT EXISTS spot_trail_list_activations_delete BEFORE DELETE ON spot_trail_list_activations
BEGIN SELECT RAISE(ABORT,'immutable spot trailing history'); END;
CREATE TRIGGER IF NOT EXISTS spot_trail_list_activations_insert BEFORE INSERT ON spot_trail_list_activations WHEN EXISTS(SELECT 1 FROM spot_trail_list_activations WHERE working_id=NEW.working_id)
BEGIN SELECT RAISE(ABORT,'immutable spot trailing history'); END;
CREATE TRIGGER IF NOT EXISTS spot_trail_start_once BEFORE UPDATE OF start_fill ON spot_trail_legs
WHEN OLD.start_fill IS NOT NULL OR NEW.start_fill IS NULL OR NOT EXISTS(
 SELECT 1 FROM fills f JOIN spot_plans p ON p.id=NEW.plan
 WHERE f.seq=NEW.start_fill AND f.venue='spot' AND f.symbol=NEW.symbol AND f.seq>p.reference_seq AND p.state='armed'
 AND ((NEW.upper_gate=1 AND f.price>=NEW.gate) OR (NEW.upper_gate=0 AND f.price<=NEW.gate)))
BEGIN SELECT RAISE(ABORT,'invalid spot trailing activation print'); END;
CREATE TRIGGER IF NOT EXISTS spot_trail_band_owner BEFORE UPDATE OF band ON spot_trail_legs
WHEN NEW.band IS NOT NULL AND NOT EXISTS(SELECT 1 FROM spot_trail_bands b WHERE b.id=NEW.band AND b.symbol=NEW.symbol
 AND b.side=NEW.side AND b.delta=NEW.delta AND b.extreme_fill>=NEW.start_fill AND NEW.end_fill IS NULL)
BEGIN SELECT RAISE(ABORT,'inconsistent spot trailing price band'); END;
