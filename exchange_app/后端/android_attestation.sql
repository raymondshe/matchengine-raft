CREATE TABLE IF NOT EXISTS android_hardware_keys(
  signer TEXT PRIMARY KEY, device_hash TEXT NOT NULL UNIQUE, key_hash TEXT NOT NULL UNIQUE,
  uid TEXT NOT NULL REFERENCES users(id), nonce TEXT NOT NULL UNIQUE, evidence TEXT NOT NULL, activated INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS android_hardware_pending(
  signer TEXT PRIMARY KEY, uid TEXT NOT NULL REFERENCES users(id), session_hash TEXT NOT NULL,
  nonce TEXT NOT NULL UNIQUE, expires INTEGER NOT NULL, evidence TEXT
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS android_hardware_expiry ON android_hardware_pending(expires);
CREATE TABLE IF NOT EXISTS android_attestation_status_cache(
  id INTEGER PRIMARY KEY CHECK(id=1), checked INTEGER NOT NULL, expires INTEGER NOT NULL, body TEXT NOT NULL
);
