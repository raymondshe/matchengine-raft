PRAGMA foreign_keys=ON;
CREATE TABLE IF NOT EXISTS users(
 id TEXT PRIMARY KEY, login TEXT NOT NULL UNIQUE, nick TEXT NOT NULL, hash TEXT NOT NULL,
 role TEXT NOT NULL DEFAULT 'customer' CHECK(role IN ('customer','support','admin')),
 merchant TEXT NOT NULL DEFAULT 'none' CHECK(merchant IN ('none','pending','approved','rejected')),
 frozen INTEGER NOT NULL DEFAULT 0, banned INTEGER NOT NULL DEFAULT 0, created INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS sessions(token TEXT PRIMARY KEY, uid TEXT NOT NULL REFERENCES users, expires INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS sessions_owner ON sessions(uid);
CREATE TABLE IF NOT EXISTS wallets(
 uid TEXT NOT NULL REFERENCES users, wallet TEXT NOT NULL, asset TEXT NOT NULL,
 free INTEGER NOT NULL DEFAULT 0 CHECK(typeof(free)='integer' AND free>=0),
 held INTEGER NOT NULL DEFAULT 0 CHECK(typeof(held)='integer' AND held>=0), PRIMARY KEY(uid,wallet,asset)
);
CREATE TABLE IF NOT EXISTS movements(
 seq INTEGER PRIMARY KEY, ref TEXT NOT NULL, uid TEXT NOT NULL REFERENCES users, wallet TEXT NOT NULL, asset TEXT NOT NULL,
 free_delta INTEGER NOT NULL, held_delta INTEGER NOT NULL, free_after INTEGER NOT NULL, held_after INTEGER NOT NULL,
 reason TEXT NOT NULL, created INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS margin_interest_journal ON movements(ref,uid,asset,wallet) WHERE reason IN('逐仓借款','逐仓还款');
CREATE INDEX IF NOT EXISTS movements_user ON movements(uid,seq);
CREATE INDEX IF NOT EXISTS futures_pnl_days ON movements(uid,asset,created,seq) WHERE wallet='futures';
CREATE INDEX IF NOT EXISTS wallet_balance_dates ON movements(uid,asset,wallet,created,seq);
CREATE INDEX IF NOT EXISTS wallet_journal_history ON movements(uid,wallet,asset,seq);
CREATE INDEX IF NOT EXISTS wallet_external_receipts ON movements(ref,uid,wallet,asset,free_delta,held_delta)
 WHERE reason IN ('链上充值确认','原生币链上充值确认','领取隔离联调 USDT','链上提币最终到账');
CREATE TABLE IF NOT EXISTS ledger_authority(
 singleton INTEGER PRIMARY KEY CHECK(singleton=1), seed BLOB NOT NULL CHECK(length(seed)=32),
 generation INTEGER NOT NULL DEFAULT 1 CHECK(generation>0),
 state TEXT NOT NULL DEFAULT 'active' CHECK(state IN ('active','fenced','review')),
 fence TEXT, target TEXT, checkpoint TEXT, grant_target TEXT
);
CREATE TABLE IF NOT EXISTS ledger_activations(
 generation INTEGER PRIMARY KEY, checkpoint TEXT NOT NULL, target TEXT NOT NULL UNIQUE,
 method TEXT NOT NULL CHECK(method IN ('handoff','disaster')), evidence TEXT NOT NULL, created INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS commands(uid TEXT NOT NULL REFERENCES users, nonce TEXT NOT NULL, fingerprint TEXT NOT NULL, result TEXT NOT NULL, PRIMARY KEY(uid,nonce));
CREATE TABLE IF NOT EXISTS audit(seq INTEGER PRIMARY KEY, actor TEXT NOT NULL REFERENCES users, action TEXT NOT NULL, target TEXT NOT NULL, reason TEXT NOT NULL, created INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS addresses(network TEXT NOT NULL, address TEXT NOT NULL, uid TEXT REFERENCES users, assigned INTEGER, PRIMARY KEY(network,address), UNIQUE(network,uid));
CREATE TABLE IF NOT EXISTS deposits(network TEXT NOT NULL, txid TEXT NOT NULL, idx INTEGER NOT NULL, uid TEXT NOT NULL REFERENCES users, address TEXT NOT NULL, asset TEXT NOT NULL, amount INTEGER NOT NULL CHECK(amount>0), height INTEGER NOT NULL, created INTEGER NOT NULL, PRIMARY KEY(network,txid,idx));
CREATE TABLE IF NOT EXISTS ads(id TEXT PRIMARY KEY, owner TEXT NOT NULL REFERENCES users, side TEXT NOT NULL, price INTEGER NOT NULL,
 remaining INTEGER NOT NULL CHECK(remaining>=0), minimum INTEGER NOT NULL, maximum INTEGER NOT NULL, method TEXT NOT NULL, payinfo TEXT NOT NULL, active INTEGER NOT NULL, created INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS p2p_orders(id TEXT PRIMARY KEY, ad TEXT NOT NULL REFERENCES ads, buyer TEXT NOT NULL REFERENCES users, seller TEXT NOT NULL REFERENCES users,
 quantity INTEGER NOT NULL, fiat INTEGER NOT NULL, method TEXT NOT NULL, payinfo TEXT NOT NULL, state TEXT NOT NULL, deadline INTEGER NOT NULL, created INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS p2p_expiry ON p2p_orders(state,deadline);
CREATE TABLE IF NOT EXISTS tickets(id TEXT PRIMARY KEY, uid TEXT NOT NULL REFERENCES users, subject TEXT NOT NULL, linked TEXT NOT NULL DEFAULT '', state TEXT NOT NULL DEFAULT 'open',
 agent TEXT REFERENCES users, created INTEGER NOT NULL, updated INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS messages(seq INTEGER PRIMARY KEY, ticket TEXT NOT NULL REFERENCES tickets, sender TEXT NOT NULL REFERENCES users, body TEXT NOT NULL, created INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS chat_ticket ON messages(ticket,seq);
CREATE TABLE IF NOT EXISTS reads(uid TEXT NOT NULL REFERENCES users,ticket TEXT NOT NULL REFERENCES tickets,seq INTEGER NOT NULL,PRIMARY KEY(uid,ticket));
CREATE TABLE IF NOT EXISTS orders(seq INTEGER PRIMARY KEY,id TEXT NOT NULL UNIQUE,uid TEXT NOT NULL REFERENCES users,venue TEXT NOT NULL,symbol TEXT NOT NULL,
 wallet TEXT NOT NULL,side TEXT NOT NULL,kind TEXT NOT NULL,price INTEGER NOT NULL,quantity INTEGER NOT NULL,remaining INTEGER NOT NULL,
 reserve INTEGER NOT NULL,lev INTEGER NOT NULL,intent TEXT NOT NULL,contract_id TEXT NOT NULL DEFAULT '',state TEXT NOT NULL,created INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS book ON orders(venue,symbol,state,side,price,seq);
CREATE INDEX IF NOT EXISTS open_book_desc ON orders(venue,symbol,side,price DESC,seq ASC) WHERE state='open';
CREATE INDEX IF NOT EXISTS orders_owner_seq ON orders(uid,seq DESC);
CREATE TABLE IF NOT EXISTS order_chart_origins(
 order_id TEXT PRIMARY KEY REFERENCES orders(id), source TEXT NOT NULL, interval TEXT NOT NULL,
 open_ms INTEGER NOT NULL, field TEXT NOT NULL, price INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS mark_samples (
 symbol TEXT NOT NULL, observed_ms INTEGER NOT NULL, price INTEGER NOT NULL CHECK(price>0),
 PRIMARY KEY(symbol,observed_ms)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS fills(seq INTEGER PRIMARY KEY,buy TEXT NOT NULL REFERENCES orders(id),sell TEXT NOT NULL REFERENCES orders(id),venue TEXT NOT NULL,symbol TEXT NOT NULL,
 price INTEGER NOT NULL,quantity INTEGER NOT NULL,created INTEGER NOT NULL,taker_side TEXT CHECK(taker_side IN ('buy','sell')),
 subsecond_ms INTEGER CHECK(subsecond_ms IS NULL OR (typeof(subsecond_ms)='integer' AND subsecond_ms BETWEEN 0 AND 999)));
CREATE TABLE IF NOT EXISTS cursors(network TEXT NOT NULL, address TEXT NOT NULL, value INTEGER NOT NULL, PRIMARY KEY(network,address));
CREATE TABLE IF NOT EXISTS contracts(id TEXT PRIMARY KEY,symbol TEXT NOT NULL,buyer TEXT NOT NULL REFERENCES users,seller TEXT NOT NULL REFERENCES users,quantity INTEGER NOT NULL,entry INTEGER NOT NULL,long_margin INTEGER NOT NULL,short_margin INTEGER NOT NULL,state TEXT NOT NULL,exit INTEGER,pnl INTEGER,created INTEGER NOT NULL,closed INTEGER);
CREATE INDEX IF NOT EXISTS active_contracts ON contracts(state,symbol);

CREATE INDEX IF NOT EXISTS fills_chart_time ON fills(venue,symbol,created,seq);
CREATE INDEX IF NOT EXISTS fills_market_sequence ON fills(venue,symbol,seq DESC);
-- Executions normally append. A historical correction invalidates any shared live window.
CREATE TABLE IF NOT EXISTS candle_corrections(
 venue TEXT NOT NULL,symbol TEXT NOT NULL,generation INTEGER NOT NULL,PRIMARY KEY(venue,symbol)
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS candle_correct_fill AFTER UPDATE ON fills BEGIN
 INSERT INTO candle_corrections VALUES(OLD.venue,OLD.symbol,1)
 ON CONFLICT(venue,symbol) DO UPDATE SET generation=generation+1;
 INSERT INTO candle_corrections SELECT NEW.venue,NEW.symbol,1 WHERE NEW.venue<>OLD.venue OR NEW.symbol<>OLD.symbol
 ON CONFLICT(venue,symbol) DO UPDATE SET generation=generation+1;
END;
CREATE TRIGGER IF NOT EXISTS candle_remove_fill AFTER DELETE ON fills BEGIN
 INSERT INTO candle_corrections VALUES(OLD.venue,OLD.symbol,1)
 ON CONFLICT(venue,symbol) DO UPDATE SET generation=generation+1;
END;
CREATE TABLE IF NOT EXISTS market_cursor_key(
 singleton INTEGER PRIMARY KEY CHECK(singleton=1),
 secret BLOB NOT NULL CHECK(typeof(secret)='blob' AND length(secret)=32));

CREATE TABLE IF NOT EXISTS merchant_terms(
 uid TEXT PRIMARY KEY REFERENCES users, required INTEGER NOT NULL CHECK(typeof(required)='integer' AND required>0),
 reviewer TEXT NOT NULL REFERENCES users, updated INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS ads_owner_active ON ads(owner,active);
CREATE INDEX IF NOT EXISTS p2p_ad_state ON p2p_orders(ad,state);
CREATE INDEX IF NOT EXISTS p2p_buyer_orders ON p2p_orders(buyer,created DESC);
CREATE INDEX IF NOT EXISTS p2p_seller_orders ON p2p_orders(seller,created DESC);
CREATE INDEX IF NOT EXISTS ticket_order_party ON tickets(linked,uid,updated);
CREATE TABLE IF NOT EXISTS c2c_ad_channels(
 ad TEXT NOT NULL REFERENCES ads, channel TEXT NOT NULL CHECK(channel IN ('alipay','wechat','bank')),
 PRIMARY KEY(ad,channel));
CREATE TABLE IF NOT EXISTS sandbox_grants(uid TEXT PRIMARY KEY REFERENCES users,ref TEXT UNIQUE NOT NULL,created INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS sandbox_cash(
 uid TEXT NOT NULL REFERENCES users,channel TEXT NOT NULL CHECK(channel IN ('alipay','wechat','bank')),
 cents INTEGER NOT NULL CHECK(typeof(cents)='integer' AND cents>=0),PRIMARY KEY(uid,channel));
CREATE TABLE IF NOT EXISTS sandbox_intents(order_id TEXT PRIMARY KEY REFERENCES p2p_orders,channel TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS sandbox_receipts(
 order_id TEXT PRIMARY KEY REFERENCES sandbox_intents,reference TEXT NOT NULL UNIQUE,
 cents INTEGER NOT NULL CHECK(typeof(cents)='integer' AND cents>0),paid INTEGER NOT NULL,
 refund_ref TEXT UNIQUE,refunded INTEGER);

-- Price-watch checkpoints are separate from the matching engine. Local feeds replay committed
-- executions or accepted mark samples directly, so a rolled-back match cannot produce an alert.
CREATE TABLE IF NOT EXISTS alert_heads(
 source TEXT NOT NULL, symbol TEXT NOT NULL, metric TEXT NOT NULL,
 cursor INTEGER NOT NULL, observed_ms INTEGER, price INTEGER, value INTEGER,
 PRIMARY KEY(source,symbol,metric)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS price_alerts(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, uid TEXT NOT NULL REFERENCES users,
 source TEXT NOT NULL, symbol TEXT NOT NULL, interval TEXT NOT NULL,
 condition TEXT NOT NULL, frequency TEXT NOT NULL CHECK(frequency IN ('once','repeat','daily')),
 metric TEXT NOT NULL CHECK(metric IN ('price','day')), value INTEGER NOT NULL, target INTEGER NOT NULL,
 base_price INTEGER, after_cursor INTEGER NOT NULL, created_ms INTEGER NOT NULL, expires_ms INTEGER NOT NULL,
 state TEXT NOT NULL DEFAULT 'active' CHECK(state IN ('active','fired','cancelled','expired')),
 last_fired_ms INTEGER, last_cursor INTEGER NOT NULL DEFAULT -1, fire_count INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS alerts_threshold ON price_alerts(source,symbol,metric,target) WHERE state='active';
CREATE INDEX IF NOT EXISTS alerts_active_owner ON price_alerts(uid,symbol) WHERE state='active';
CREATE INDEX IF NOT EXISTS alerts_owner_seq ON price_alerts(uid,seq DESC);
CREATE TABLE IF NOT EXISTS price_alert_events(
 seq INTEGER PRIMARY KEY, rule_id TEXT NOT NULL REFERENCES price_alerts(id), uid TEXT NOT NULL REFERENCES users,
 cursor INTEGER NOT NULL, at_ms INTEGER NOT NULL, price INTEGER NOT NULL, value INTEGER NOT NULL,
 seen INTEGER NOT NULL DEFAULT 0 CHECK(seen IN (0,1)), UNIQUE(rule_id,cursor)
);
CREATE INDEX IF NOT EXISTS alert_events_owner ON price_alert_events(uid,seq DESC);
CREATE INDEX IF NOT EXISTS alert_events_unread ON price_alert_events(uid,seq) WHERE seen=0;
CREATE TABLE IF NOT EXISTS alert_inbox_reads(uid TEXT PRIMARY KEY REFERENCES users, through_seq INTEGER NOT NULL) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS account_devices(
 uid TEXT PRIMARY KEY REFERENCES users, email TEXT NOT NULL UNIQUE COLLATE NOCASE, device_hash TEXT NOT NULL,
 device_label TEXT NOT NULL, generation INTEGER NOT NULL, session_hash TEXT, bound_ms INTEGER NOT NULL, login_ms INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS email_challenges(
 id TEXT PRIMARY KEY, email TEXT NOT NULL COLLATE NOCASE, purpose TEXT NOT NULL, device_hash TEXT NOT NULL,
 uid TEXT REFERENCES users, generation INTEGER NOT NULL, mac BLOB NOT NULL, created INTEGER NOT NULL, expires INTEGER NOT NULL,
 attempts INTEGER NOT NULL DEFAULT 0, status TEXT NOT NULL CHECK(status IN ('sending','ready','used','failed'))
);
CREATE INDEX IF NOT EXISTS challenges_recipient_time ON email_challenges(email,created DESC);
CREATE INDEX IF NOT EXISTS challenges_expiry ON email_challenges(expires);
CREATE TABLE IF NOT EXISTS device_audit(
 seq INTEGER PRIMARY KEY, uid TEXT NOT NULL REFERENCES users, action TEXT NOT NULL, label TEXT NOT NULL, at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS device_audit_owner ON device_audit(uid,seq DESC);
CREATE INDEX IF NOT EXISTS device_funds_protection ON device_audit(uid,at_ms DESC) WHERE action IN ('device','recover','migrate','password');
DROP INDEX IF EXISTS device_payout_cooldown;
DROP INDEX IF EXISTS withdrawal_device_protection;
CREATE INDEX IF NOT EXISTS sessions_expiry ON sessions(expires);
CREATE INDEX IF NOT EXISTS c2c_market_ask ON ads(side,price ASC) WHERE active=1;
CREATE INDEX IF NOT EXISTS c2c_market_bid ON ads(side,price DESC) WHERE active=1;
CREATE INDEX IF NOT EXISTS c2c_merchant_ads ON ads(owner,id);
CREATE INDEX IF NOT EXISTS c2c_shop_asks ON ads(owner,side,price ASC) WHERE active=1;
CREATE INDEX IF NOT EXISTS c2c_shop_bids ON ads(owner,side,price DESC) WHERE active=1;
CREATE INDEX IF NOT EXISTS c2c_ad_volume ON p2p_orders(ad,created,state);
CREATE TABLE IF NOT EXISTS c2c_ad_payment(
 ad TEXT NOT NULL REFERENCES ads(id),channel TEXT NOT NULL,details TEXT NOT NULL,PRIMARY KEY(ad,channel)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS c2c_channel_migration(id INTEGER PRIMARY KEY CHECK(id=1));
CREATE TABLE IF NOT EXISTS c2c_messages(
 seq INTEGER PRIMARY KEY,order_id TEXT NOT NULL REFERENCES p2p_orders(id),sender TEXT NOT NULL REFERENCES users(id),
 body TEXT NOT NULL,at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS c2c_messages_order ON c2c_messages(order_id,seq DESC);
CREATE INDEX IF NOT EXISTS c2c_messages_sender ON c2c_messages(order_id,sender,at_ms);
CREATE INDEX IF NOT EXISTS c2c_buyer_orders ON p2p_orders(buyer);
CREATE INDEX IF NOT EXISTS c2c_seller_orders ON p2p_orders(seller);

CREATE TABLE IF NOT EXISTS account_protection_cases(
 seq INTEGER PRIMARY KEY, uid TEXT NOT NULL REFERENCES users(id),
 disabled_ms INTEGER NOT NULL, disabled_challenge TEXT NOT NULL UNIQUE,
 restored_ms INTEGER, restored_challenge TEXT UNIQUE, manual_ban INTEGER NOT NULL DEFAULT 0 CHECK(manual_ban IN(0,1)),
 impact TEXT NOT NULL CHECK(json_valid(impact)),
 CHECK((restored_ms IS NULL)=(restored_challenge IS NULL)), CHECK(restored_ms IS NULL OR restored_ms>=disabled_ms)
);
CREATE UNIQUE INDEX IF NOT EXISTS account_protection_active ON account_protection_cases(uid) WHERE restored_ms IS NULL;
CREATE INDEX IF NOT EXISTS account_protection_history ON account_protection_cases(uid,seq DESC);
CREATE INDEX IF NOT EXISTS account_protection_outbound ON account_protection_cases(uid,restored_ms DESC) WHERE restored_ms IS NOT NULL;

CREATE TABLE IF NOT EXISTS account_protection_funds(
 seq INTEGER PRIMARY KEY, protection INTEGER NOT NULL REFERENCES account_protection_cases(seq),
 escrow TEXT REFERENCES p2p_orders(id), withdrawal TEXT REFERENCES withdrawals(id), prior_state TEXT NOT NULL,
 CHECK((escrow IS NOT NULL AND withdrawal IS NULL AND prior_state IN('pending','paid','disputed'))
  OR (withdrawal IS NOT NULL AND escrow IS NULL AND prior_state IN('review','sign','broadcast'))),
 UNIQUE(protection,escrow), UNIQUE(protection,withdrawal)
);
CREATE INDEX IF NOT EXISTS account_protection_funds_page ON account_protection_funds(protection,seq DESC);

CREATE INDEX IF NOT EXISTS protection_operator_events ON audit(target,actor,action) WHERE action IN('account_disabled','account_restored');
CREATE INDEX IF NOT EXISTS protection_device_events ON device_audit(uid,action,at_ms) WHERE action IN('disable','restore');
CREATE TABLE IF NOT EXISTS account_protection_help(
 protection INTEGER PRIMARY KEY REFERENCES account_protection_cases(seq), ticket TEXT NOT NULL UNIQUE REFERENCES tickets(id),
 challenge TEXT NOT NULL UNIQUE, access_hash TEXT NOT NULL UNIQUE, device_hash TEXT NOT NULL, generation INTEGER NOT NULL,
 expires_ms INTEGER NOT NULL, first_message INTEGER NOT NULL REFERENCES messages(seq)
);
CREATE TABLE IF NOT EXISTS account_protection_replies(
 ticket TEXT NOT NULL REFERENCES tickets(id), nonce TEXT NOT NULL, message INTEGER NOT NULL UNIQUE REFERENCES messages(seq), PRIMARY KEY(ticket,nonce)
) WITHOUT ROWID;
