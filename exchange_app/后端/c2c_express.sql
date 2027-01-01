CREATE TABLE IF NOT EXISTS c2c_express_orders(
 order_id TEXT PRIMARY KEY REFERENCES p2p_orders(id),quote_id TEXT NOT NULL UNIQUE,
 taker TEXT NOT NULL REFERENCES users(id),unit TEXT NOT NULL CHECK(unit IN ('CNY','USDT')),
 requested INTEGER NOT NULL CHECK(requested>0),price INTEGER NOT NULL CHECK(price>0),
 channel TEXT NOT NULL CHECK(channel IN ('alipay','wechat','bank')),bond INTEGER NOT NULL CHECK(bond>0),
 issued_ms INTEGER NOT NULL,expires_ms INTEGER NOT NULL,accepted_ms INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS c2c_open_takers(
 order_id TEXT PRIMARY KEY REFERENCES p2p_orders(id) ON DELETE CASCADE,
 uid TEXT NOT NULL REFERENCES users(id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS c2c_open_by_taker ON c2c_open_takers(uid,order_id);
CREATE TRIGGER IF NOT EXISTS c2c_active_taker_insert AFTER INSERT ON p2p_orders
WHEN NEW.state IN ('pending','paid','disputed') BEGIN
 INSERT INTO c2c_open_takers SELECT NEW.id,CASE side WHEN 'sell' THEN NEW.buyer ELSE NEW.seller END FROM ads WHERE id=NEW.ad;
END;
CREATE TRIGGER IF NOT EXISTS c2c_active_taker_state AFTER UPDATE OF state ON p2p_orders
WHEN (OLD.state IN ('pending','paid','disputed'))<>(NEW.state IN ('pending','paid','disputed')) BEGIN
 DELETE FROM c2c_open_takers WHERE order_id=NEW.id;
 INSERT INTO c2c_open_takers SELECT NEW.id,CASE side WHEN 'sell' THEN NEW.buyer ELSE NEW.seller END FROM ads
 WHERE id=NEW.ad AND NEW.state IN ('pending','paid','disputed');
END;

CREATE TABLE IF NOT EXISTS c2c_quote_book(
 ad TEXT NOT NULL,channel TEXT NOT NULL,side TEXT NOT NULL,price INTEGER NOT NULL,queue_seq INTEGER NOT NULL,
 PRIMARY KEY(ad,channel),FOREIGN KEY(ad,channel) REFERENCES c2c_ad_channels(ad,channel) ON DELETE CASCADE ON UPDATE CASCADE
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS c2c_quote_asks ON c2c_quote_book(channel,side,price ASC,queue_seq ASC);
CREATE INDEX IF NOT EXISTS c2c_quote_bids ON c2c_quote_book(channel,side,price DESC,queue_seq ASC);
CREATE TRIGGER IF NOT EXISTS c2c_quote_channel_insert AFTER INSERT ON c2c_ad_channels BEGIN
 INSERT INTO c2c_quote_book SELECT a.id,NEW.channel,a.side,a.price,a.rowid FROM ads a
 WHERE a.id=NEW.ad AND a.active=1 AND a.remaining>=a.minimum;
END;
CREATE TRIGGER IF NOT EXISTS c2c_quote_channel_change AFTER UPDATE OF channel,ad ON c2c_ad_channels BEGIN
 DELETE FROM c2c_quote_book WHERE (ad=OLD.ad AND channel=OLD.channel) OR (ad=NEW.ad AND channel=NEW.channel);
 INSERT INTO c2c_quote_book SELECT a.id,NEW.channel,a.side,a.price,a.rowid FROM ads a
 WHERE a.id=NEW.ad AND a.active=1 AND a.remaining>=a.minimum;
END;
CREATE TRIGGER IF NOT EXISTS c2c_quote_offer_change AFTER UPDATE OF active,remaining,minimum,price,side ON ads
WHEN (NEW.active=1 AND NEW.remaining>=NEW.minimum)<>(OLD.active=1 AND OLD.remaining>=OLD.minimum)
 OR OLD.price<>NEW.price OR OLD.side<>NEW.side BEGIN
 DELETE FROM c2c_quote_book WHERE ad=NEW.id;
 INSERT INTO c2c_quote_book SELECT NEW.id,m.channel,NEW.side,NEW.price,NEW.rowid FROM c2c_ad_channels m
 WHERE m.ad=NEW.id AND NEW.active=1 AND NEW.remaining>=NEW.minimum;
END;
CREATE TRIGGER IF NOT EXISTS c2c_quote_channel_removed AFTER DELETE ON c2c_ad_channels BEGIN
 DELETE FROM c2c_quote_book WHERE ad=OLD.ad AND channel=OLD.channel;
END;
