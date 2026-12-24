CREATE TABLE IF NOT EXISTS c2c_order_events(
  seq INTEGER PRIMARY KEY, order_id TEXT NOT NULL REFERENCES p2p_orders(id),
  previous TEXT, state TEXT NOT NULL, at_ms INTEGER NOT NULL, price INTEGER,
  action TEXT, actor TEXT REFERENCES users(id), payer_reference TEXT, settled_to TEXT
);
CREATE INDEX IF NOT EXISTS c2c_event_order ON c2c_order_events(order_id,seq);
CREATE TRIGGER IF NOT EXISTS c2c_record_created AFTER INSERT ON p2p_orders
BEGIN
  INSERT INTO c2c_order_events(order_id,state,at_ms,price,action)
    SELECT NEW.id,NEW.state,CAST(unixepoch('subsec')*1000 AS INTEGER),price,'create' FROM ads WHERE id=NEW.ad;
END;
CREATE TRIGGER IF NOT EXISTS c2c_record_state AFTER UPDATE OF state ON p2p_orders WHEN OLD.state<>NEW.state
BEGIN
  INSERT INTO c2c_order_events(order_id,previous,state,at_ms,action,settled_to) VALUES
    (NEW.id,OLD.state,NEW.state,CAST(unixepoch('subsec')*1000 AS INTEGER),
     CASE WHEN NEW.state='expired' THEN 'expiry'
          WHEN NEW.state='disputed' AND EXISTS(SELECT 1 FROM c2c_reviews WHERE order_id=NEW.id AND phase='escrow' AND restricted_at IS NOT NULL) THEN 'restriction' END,
     CASE WHEN NEW.state='filled' THEN 'buyer' END);
END;
CREATE TABLE IF NOT EXISTS c2c_operations(
  uid TEXT NOT NULL, nonce TEXT NOT NULL, action TEXT NOT NULL, target TEXT NOT NULL,
  order_id TEXT REFERENCES p2p_orders(id), status TEXT NOT NULL CHECK(status IN ('posted','abandoned')),
  at_ms INTEGER NOT NULL, PRIMARY KEY(uid,nonce), FOREIGN KEY(uid,nonce) REFERENCES commands(uid,nonce)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS c2c_release_challenges(
  id TEXT PRIMARY KEY, seller TEXT NOT NULL REFERENCES users(id), order_id TEXT NOT NULL REFERENCES p2p_orders(id),
  nonce TEXT NOT NULL, session_hash TEXT NOT NULL, binding BLOB NOT NULL, mac BLOB NOT NULL,
  created INTEGER NOT NULL, expires INTEGER NOT NULL,
  attempts INTEGER NOT NULL DEFAULT 0, status TEXT NOT NULL CHECK(status IN ('sending','ready','used','superseded','failed'))
);
CREATE INDEX IF NOT EXISTS c2c_release_order_time ON c2c_release_challenges(seller,order_id,created DESC);
CREATE INDEX IF NOT EXISTS c2c_release_expiry ON c2c_release_challenges(expires);

CREATE INDEX IF NOT EXISTS c2c_principal_reference ON movements(ref,seq) WHERE asset='USDT' AND wallet='funding';
CREATE INDEX IF NOT EXISTS c2c_abandoned_owner ON c2c_operations(uid,at_ms) WHERE status='abandoned';
