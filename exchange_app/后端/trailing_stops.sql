-- Followers with the same extreme and callback share one moving price band.
CREATE TABLE IF NOT EXISTS trailing_bands(
 id INTEGER PRIMARY KEY, symbol TEXT NOT NULL, working TEXT NOT NULL CHECK(working IN ('contract','mark')),
 is_long INTEGER NOT NULL CHECK(is_long IN (0,1)), bps INTEGER NOT NULL CHECK(bps BETWEEN 10 AND 2000),
 extreme INTEGER NOT NULL CHECK(extreme>0), stop INTEGER NOT NULL CHECK(stop>=0),
 UNIQUE(symbol,working,is_long,bps,extreme)
);
CREATE INDEX IF NOT EXISTS trailing_extreme ON trailing_bands(symbol,working,is_long,extreme);
CREATE INDEX IF NOT EXISTS trailing_stop ON trailing_bands(symbol,working,is_long,stop);
CREATE TABLE IF NOT EXISTS trailing_terms(
 plan_seq INTEGER PRIMARY KEY REFERENCES exit_plans(seq), symbol TEXT NOT NULL, working TEXT NOT NULL,
 is_long INTEGER NOT NULL CHECK(is_long IN (0,1)), bps INTEGER NOT NULL CHECK(bps BETWEEN 10 AND 2000),
 activation INTEGER CHECK(activation>0), reference_price INTEGER NOT NULL CHECK(reference_price>0),
 reference_ms INTEGER NOT NULL, reference_seq INTEGER, active INTEGER NOT NULL DEFAULT 1 CHECK(active IN (0,1)),
 band INTEGER REFERENCES trailing_bands(id), activated_price INTEGER CHECK(activated_price>0), activated_ms INTEGER,
 activated_seq INTEGER, final_extreme INTEGER, final_stop INTEGER,
 CHECK((activated_price IS NULL)=(activated_ms IS NULL)),
 CHECK((band IS NOT NULL)=(active=1 AND activated_ms IS NOT NULL)),
 CHECK((final_extreme IS NOT NULL)=(active=0 AND activated_ms IS NOT NULL)),
 CHECK((final_extreme IS NULL)=(final_stop IS NULL))
);
CREATE INDEX IF NOT EXISTS trailing_activation ON trailing_terms(symbol,working,is_long,activation) WHERE active=1 AND band IS NULL;
CREATE INDEX IF NOT EXISTS trailing_members ON trailing_terms(band,plan_seq) WHERE band IS NOT NULL;
CREATE TRIGGER IF NOT EXISTS trailing_terminal AFTER UPDATE OF state ON exit_plans
WHEN OLD.strategy='trailing' AND OLD.state='armed' AND NEW.state<>'armed' BEGIN
 UPDATE trailing_terms SET active=0,final_extreme=(SELECT extreme FROM trailing_bands WHERE id=band),
   final_stop=(SELECT stop FROM trailing_bands WHERE id=band),band=NULL WHERE plan_seq=NEW.seq;
END;
CREATE TRIGGER IF NOT EXISTS trailing_empty_band AFTER UPDATE OF band ON trailing_terms
WHEN OLD.band IS NOT NULL AND OLD.band IS NOT NEW.band BEGIN
 DELETE FROM trailing_bands WHERE id=OLD.band AND NOT EXISTS(SELECT 1 FROM trailing_terms WHERE band=OLD.band);
END;
