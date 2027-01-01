CREATE TABLE IF NOT EXISTS order_price_matches (
 order_id TEXT NOT NULL REFERENCES orders(id),
 revision INTEGER NOT NULL CHECK(revision>=0),
 mode TEXT NOT NULL CHECK(mode IN ('OPPONENT','OPPONENT_5','OPPONENT_10','OPPONENT_20','QUEUE','QUEUE_5','QUEUE_10','QUEUE_20')),
 snapshot TEXT NOT NULL CHECK(json_valid(snapshot) AND json_type(snapshot,'$.levels')='array'
   AND json_array_length(snapshot,'$.levels') BETWEEN 1 AND 20
   AND json_extract(snapshot,'$.priceMatch') IS mode
   AND json_extract(snapshot,'$.price') IS json_extract(snapshot,'$.levels[#-1]')),
 PRIMARY KEY(order_id,revision)
) WITHOUT ROWID;
