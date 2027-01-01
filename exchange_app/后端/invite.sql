-- A registration has at most one direct referral. Link terms are permanent.
-- Closing a link ends new registrations only. Sequence numbers, not wall clocks,
-- determine the applicable rules for existing and deferred fees.
CREATE TABLE IF NOT EXISTS invite_programs(
 seq INTEGER PRIMARY KEY, actor TEXT NOT NULL REFERENCES users, nonce TEXT NOT NULL,
 active INTEGER NOT NULL CHECK(active IN(0,1)), after_fill INTEGER NOT NULL CHECK(after_fill>=0),
 created_ms INTEGER NOT NULL, UNIQUE(actor,nonce)
);
CREATE INDEX IF NOT EXISTS invite_policy_fill ON invite_programs(after_fill,seq);
CREATE TABLE IF NOT EXISTS invite_links(
 seq INTEGER PRIMARY KEY,code TEXT NOT NULL UNIQUE CHECK(length(code)=14 AND code LIKE 'XL%' AND substr(code,3) NOT GLOB '*[^A-F0-9]*'),
 owner TEXT NOT NULL REFERENCES users,policy INTEGER NOT NULL REFERENCES invite_programs,nonce TEXT NOT NULL,
 spot INTEGER NOT NULL CHECK(spot BETWEEN 0 AND 10),perp INTEGER NOT NULL CHECK(perp BETWEEN 0 AND 10),
 created_ms INTEGER NOT NULL, UNIQUE(owner,nonce)
);
CREATE INDEX IF NOT EXISTS invite_owner ON invite_links(owner,seq DESC);
CREATE TABLE IF NOT EXISTS invite_retired(
 seq INTEGER PRIMARY KEY,code TEXT NOT NULL UNIQUE REFERENCES invite_links(code),nonce TEXT NOT NULL,
 last_member INTEGER NOT NULL,created_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS invite_members(
 seq INTEGER PRIMARY KEY,uid TEXT NOT NULL UNIQUE REFERENCES users,code TEXT NOT NULL REFERENCES invite_links(code),
 policy INTEGER NOT NULL REFERENCES invite_programs,after_fill INTEGER NOT NULL CHECK(after_fill>=0),
 created_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS invite_by_code ON invite_members(code,seq);
-- Save only changes to eligibility. One account suspension is one write, even
-- if thousands of customers used a link. This table is never exposed over HTTP.
CREATE TABLE IF NOT EXISTS invite_risk(
 seq INTEGER PRIMARY KEY,uid TEXT NOT NULL REFERENCES users,after_fill INTEGER NOT NULL CHECK(after_fill>=0),
 device TEXT NOT NULL, restricted INTEGER NOT NULL CHECK(restricted IN (0,1))
);
CREATE INDEX IF NOT EXISTS invite_risk_fill ON invite_risk(uid,after_fill DESC,seq DESC);
CREATE TABLE IF NOT EXISTS invite_awards(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, member INTEGER NOT NULL REFERENCES invite_members,
 owner TEXT NOT NULL REFERENCES users, guest TEXT NOT NULL REFERENCES users, policy INTEGER NOT NULL REFERENCES invite_programs,
 fill_seq INTEGER NOT NULL, order_id TEXT NOT NULL, asset TEXT NOT NULL,market TEXT NOT NULL CHECK(market IN('spot','margin','perp')),
 basis INTEGER NOT NULL CHECK(basis>=0),xlan INTEGER NOT NULL CHECK(xlan>=0),
 rate INTEGER NOT NULL CHECK(rate IN(10,15,20)),share INTEGER NOT NULL CHECK(share BETWEEN 0 AND 10),
 reason TEXT NOT NULL CHECK(reason IN('ok','direct','device','restricted')),
 inviter INTEGER NOT NULL CHECK(inviter>=0),friend INTEGER NOT NULL CHECK(friend>=0),
 debit INTEGER UNIQUE REFERENCES movements, inviter_move INTEGER UNIQUE REFERENCES movements, friend_move INTEGER UNIQUE REFERENCES movements,
 at_ms INTEGER NOT NULL, UNIQUE(fill_seq,order_id),
 FOREIGN KEY(fill_seq,order_id) REFERENCES trade_fill_fees(fill_seq,order_id),
 CHECK(guest<>owner AND inviter+friend<=basis AND (reason='ok' OR inviter+friend=0)),
 CHECK((debit IS NULL)=(inviter+friend=0) AND (inviter_move IS NULL)=(inviter=0) AND (friend_move IS NULL)=(friend=0))
);
CREATE INDEX IF NOT EXISTS invite_by_owner ON invite_awards(owner,seq DESC) WHERE inviter>0;
CREATE INDEX IF NOT EXISTS invite_by_guest ON invite_awards(guest,seq DESC);
CREATE INDEX IF NOT EXISTS invite_by_member ON invite_awards(member,seq);
CREATE INDEX IF NOT EXISTS invite_xlan_balance ON xlan_settlements(uid,fill_seq);
CREATE VIEW IF NOT EXISTS invite_conditions AS
 SELECT u.id uid,COALESCE((SELECT MAX(seq) FROM fills),0) after_fill,d.device_hash device,
 (u.frozen OR u.banned OR u.role<>'customer') restricted FROM users u JOIN account_devices d ON d.uid=u.id;

CREATE TRIGGER IF NOT EXISTS invite_first_link AFTER INSERT ON invite_links
 WHEN NOT EXISTS(SELECT 1 FROM invite_risk WHERE uid=NEW.owner) BEGIN
 INSERT INTO invite_risk(uid,after_fill,device,restricted) SELECT * FROM invite_conditions WHERE uid=NEW.owner;
END;
CREATE TRIGGER IF NOT EXISTS invite_joined AFTER INSERT ON invite_members BEGIN
 INSERT INTO invite_risk(uid,after_fill,device,restricted) SELECT * FROM invite_conditions WHERE uid=NEW.uid;
END;
CREATE TRIGGER IF NOT EXISTS invite_access AFTER UPDATE OF frozen,banned,role ON users
 WHEN (NEW.frozen,NEW.banned,NEW.role) IS NOT (OLD.frozen,OLD.banned,OLD.role) AND EXISTS(SELECT 1 FROM invite_risk WHERE uid=NEW.id) BEGIN
 INSERT INTO invite_risk(uid,after_fill,device,restricted) SELECT * FROM invite_conditions WHERE uid=NEW.id;
END;
CREATE TRIGGER IF NOT EXISTS invite_installation AFTER UPDATE OF device_hash ON account_devices
 WHEN OLD.device_hash<>NEW.device_hash AND EXISTS(SELECT 1 FROM invite_risk WHERE uid=NEW.uid) BEGIN
 INSERT INTO invite_risk(uid,after_fill,device,restricted) SELECT * FROM invite_conditions WHERE uid=NEW.uid;
END;

CREATE VIEW IF NOT EXISTS invite_credits AS
 SELECT seq,id,owner uid,'inviter' direction,asset,market,inviter amount,rate-share pct,inviter_move movement,at_ms,'credited' state
 FROM invite_awards WHERE inviter>0
 UNION ALL
 SELECT seq,id,guest,'friend',asset,market,friend,share,friend_move,at_ms,
 CASE WHEN reason<>'ok' THEN 'excluded' WHEN share=0 THEN 'zero' WHEN friend=0 THEN 'dust' ELSE 'credited' END
 FROM invite_awards;

CREATE TRIGGER IF NOT EXISTS invite_programs_keep BEFORE DELETE ON invite_programs BEGIN SELECT RAISE(ABORT,'retain referral evidence'); END;
CREATE TRIGGER IF NOT EXISTS invite_programs_fixed BEFORE UPDATE ON invite_programs BEGIN SELECT RAISE(ABORT,'immutable referral evidence'); END;
CREATE TRIGGER IF NOT EXISTS invite_links_keep BEFORE DELETE ON invite_links BEGIN SELECT RAISE(ABORT,'retain referral evidence'); END;
CREATE TRIGGER IF NOT EXISTS invite_links_fixed BEFORE UPDATE ON invite_links BEGIN SELECT RAISE(ABORT,'immutable referral evidence'); END;
CREATE TRIGGER IF NOT EXISTS invite_retired_keep BEFORE DELETE ON invite_retired BEGIN SELECT RAISE(ABORT,'retain referral evidence'); END;
CREATE TRIGGER IF NOT EXISTS invite_retired_fixed BEFORE UPDATE ON invite_retired BEGIN SELECT RAISE(ABORT,'immutable referral evidence'); END;
CREATE TRIGGER IF NOT EXISTS invite_members_keep BEFORE DELETE ON invite_members BEGIN SELECT RAISE(ABORT,'retain referral evidence'); END;
CREATE TRIGGER IF NOT EXISTS invite_members_fixed BEFORE UPDATE ON invite_members BEGIN SELECT RAISE(ABORT,'immutable referral evidence'); END;
CREATE TRIGGER IF NOT EXISTS invite_risk_keep BEFORE DELETE ON invite_risk BEGIN SELECT RAISE(ABORT,'retain referral evidence'); END;
CREATE TRIGGER IF NOT EXISTS invite_risk_fixed BEFORE UPDATE ON invite_risk BEGIN SELECT RAISE(ABORT,'immutable referral evidence'); END;
CREATE TRIGGER IF NOT EXISTS invite_awards_keep BEFORE DELETE ON invite_awards BEGIN SELECT RAISE(ABORT,'retain referral evidence'); END;
CREATE TRIGGER IF NOT EXISTS invite_awards_fixed BEFORE UPDATE ON invite_awards BEGIN SELECT RAISE(ABORT,'immutable referral evidence'); END;
-- Require a corresponding settlement at COMMIT even when a previous release is
-- running another writer. Margin BNB has no payable fee until its final update.
CREATE TABLE IF NOT EXISTS invite_due(
 fill_seq INTEGER NOT NULL, order_id TEXT NOT NULL, PRIMARY KEY(fill_seq,order_id),
 FOREIGN KEY(fill_seq,order_id) REFERENCES invite_awards(fill_seq,order_id) DEFERRABLE INITIALLY DEFERRED
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS invite_require_paid AFTER INSERT ON trade_fill_fees
 WHEN NEW.paid>0 AND EXISTS(SELECT 1 FROM invite_members m JOIN orders o ON o.uid=m.uid
      WHERE o.id=NEW.order_id AND m.after_fill<NEW.fill_seq)
 AND (SELECT active FROM invite_programs WHERE after_fill<NEW.fill_seq ORDER BY after_fill DESC,seq DESC LIMIT 1)=1
 BEGIN INSERT INTO invite_due VALUES(NEW.fill_seq,NEW.order_id); END;
CREATE TRIGGER IF NOT EXISTS invite_require_bnb AFTER INSERT ON bnb_fee_fills
 WHEN NEW.state='applied' AND EXISTS(SELECT 1 FROM invite_members m JOIN orders o ON o.uid=m.uid
      WHERE o.id=NEW.order_id AND m.after_fill<NEW.fill_seq)
 AND (SELECT active FROM invite_programs WHERE after_fill<NEW.fill_seq ORDER BY after_fill DESC,seq DESC LIMIT 1)=1
 BEGIN INSERT INTO invite_due VALUES(NEW.fill_seq,NEW.order_id) ON CONFLICT DO NOTHING; END;
CREATE TRIGGER IF NOT EXISTS invite_wait_bnb AFTER INSERT ON bnb_fee_fills
 WHEN NEW.state='pending'
 BEGIN DELETE FROM invite_due WHERE fill_seq=NEW.fill_seq AND order_id=NEW.order_id; END;
CREATE TRIGGER IF NOT EXISTS invite_require_result AFTER UPDATE OF state ON bnb_fee_fills
 WHEN OLD.state='pending' AND NEW.state<>'pending' AND (NEW.state='applied' OR EXISTS(
    SELECT 1 FROM trade_fill_fees WHERE fill_seq=NEW.fill_seq AND order_id=NEW.order_id AND paid>0))
 AND EXISTS(SELECT 1 FROM invite_members m JOIN orders o ON o.uid=m.uid
      WHERE o.id=NEW.order_id AND m.after_fill<NEW.fill_seq)
 AND (SELECT active FROM invite_programs WHERE after_fill<NEW.fill_seq ORDER BY after_fill DESC,seq DESC LIMIT 1)=1
 BEGIN INSERT INTO invite_due VALUES(NEW.fill_seq,NEW.order_id); END;
