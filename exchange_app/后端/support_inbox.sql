CREATE TABLE IF NOT EXISTS support_inbox(
 seq INTEGER PRIMARY KEY, ticket TEXT NOT NULL UNIQUE REFERENCES tickets(id) ON DELETE CASCADE,
 owner TEXT NOT NULL REFERENCES users(id), state TEXT NOT NULL, agent TEXT REFERENCES users(id)
);
CREATE INDEX IF NOT EXISTS support_owner_page ON support_inbox(owner,seq);
CREATE INDEX IF NOT EXISTS support_owner_state ON support_inbox(owner,state,seq);
CREATE INDEX IF NOT EXISTS support_state_page ON support_inbox(state,seq);
CREATE INDEX IF NOT EXISTS support_agent_page ON support_inbox(agent,state,seq);
CREATE INDEX IF NOT EXISTS support_open_owner ON tickets(uid,state);

CREATE TABLE IF NOT EXISTS support_message_positions(
 seq INTEGER PRIMARY KEY REFERENCES messages(seq) ON DELETE CASCADE, ticket TEXT NOT NULL REFERENCES tickets(id),
 sender TEXT NOT NULL REFERENCES users(id), position INTEGER NOT NULL, sender_position INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS support_position ON support_message_positions(ticket,seq,position);
CREATE INDEX IF NOT EXISTS support_sender_position ON support_message_positions(ticket,sender,seq,sender_position);
CREATE TABLE IF NOT EXISTS support_owner_unread(
 ticket TEXT PRIMARY KEY REFERENCES tickets(id) ON DELETE CASCADE, owner TEXT NOT NULL REFERENCES users(id),
 through_seq INTEGER NOT NULL REFERENCES messages(seq)
);
CREATE INDEX IF NOT EXISTS support_unread_owner ON support_owner_unread(owner);
CREATE TABLE IF NOT EXISTS support_seen(
 ticket TEXT PRIMARY KEY REFERENCES tickets(id) ON DELETE CASCADE,
 customer_seq INTEGER NOT NULL DEFAULT 0, staff_seq INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS support_cases(
 ticket TEXT PRIMARY KEY REFERENCES tickets(id) ON DELETE CASCADE, owner TEXT NOT NULL REFERENCES users(id),
 kind TEXT NOT NULL CHECK(kind IN ('deposit','deposit_check','withdrawal','transfer','order','liquidation','convert','perp_condition','margin_topup','margin_call','statement','xlan','wallet_pay','position_leverage','earn','position_guard','launchpool','xlan_drop','margin_exit','wallet_repay','margin_interest','margin_limit','funding_cover','disconnect','exit_ladder','vip','position_reverse','position_reduce','convert_small','futures_income','trade_cooling','twap','spot_grid','outbound','scaled','reserve','invite','pnl_target')), reference TEXT NOT NULL,
 network TEXT NOT NULL DEFAULT '', entry INTEGER NOT NULL DEFAULT -1,
 open INTEGER NOT NULL CHECK(open IN (0,1)), snapshot TEXT NOT NULL CHECK(json_valid(snapshot)), recorded INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS support_case_open ON support_cases(owner,kind,reference,network,entry) WHERE open=1;
CREATE INDEX IF NOT EXISTS support_check_history ON support_cases(owner,kind) WHERE kind='deposit_check';
CREATE INDEX IF NOT EXISTS support_check_reference ON support_cases(owner,reference) WHERE kind='deposit_check';
CREATE INDEX IF NOT EXISTS support_transfer_reference ON movements(uid,ref,seq) WHERE reason IN ('账户划出','账户划入');

CREATE TRIGGER IF NOT EXISTS support_queue_new AFTER INSERT ON tickets BEGIN
 INSERT INTO support_inbox(ticket,owner,state,agent) VALUES(NEW.id,NEW.uid,NEW.state,NEW.agent);
END;
CREATE TRIGGER IF NOT EXISTS support_queue_changed AFTER UPDATE OF state,agent,updated ON tickets BEGIN
 UPDATE support_inbox SET seq=(SELECT MAX(seq)+1 FROM support_inbox),state=NEW.state,agent=NEW.agent WHERE ticket=NEW.id;
END;
CREATE TRIGGER IF NOT EXISTS support_case_state AFTER UPDATE OF state ON tickets WHEN NEW.state<>OLD.state BEGIN
 UPDATE support_cases SET open=(NEW.state='open') WHERE ticket=NEW.id;
END;
CREATE TRIGGER IF NOT EXISTS support_position_new AFTER INSERT ON messages BEGIN
 INSERT INTO support_message_positions(seq,ticket,sender,position,sender_position)
 VALUES(NEW.seq,NEW.ticket,NEW.sender,
   1+COALESCE((SELECT position FROM support_message_positions WHERE ticket=NEW.ticket ORDER BY seq DESC LIMIT 1),0),
   1+COALESCE((SELECT sender_position FROM support_message_positions WHERE ticket=NEW.ticket AND sender=NEW.sender ORDER BY seq DESC LIMIT 1),0));
 INSERT INTO support_owner_unread(ticket,owner,through_seq)
 SELECT id,uid,NEW.seq FROM tickets WHERE id=NEW.ticket AND NEW.sender<>uid
 ON CONFLICT(ticket) DO UPDATE SET through_seq=excluded.through_seq;
END;
CREATE TRIGGER IF NOT EXISTS support_read_new AFTER INSERT ON reads BEGIN
 DELETE FROM support_owner_unread WHERE ticket=NEW.ticket AND owner=NEW.uid AND through_seq<=NEW.seq;
END;
CREATE TRIGGER IF NOT EXISTS support_read_updated AFTER UPDATE OF seq ON reads BEGIN
 DELETE FROM support_owner_unread WHERE ticket=NEW.ticket AND owner=NEW.uid AND through_seq<=NEW.seq;
END;

-- The current queue has one row per room. Store the previous position before a
-- bump so an already issued cursor can still reach rooms that received a reply.
CREATE TABLE IF NOT EXISTS support_queue_history(
 seq INTEGER PRIMARY KEY, until_seq INTEGER NOT NULL CHECK(until_seq>seq),
 ticket TEXT NOT NULL REFERENCES tickets(id) ON DELETE CASCADE, owner TEXT NOT NULL,
 state TEXT NOT NULL, agent TEXT
);
CREATE INDEX IF NOT EXISTS support_changed ON support_queue_history(until_seq);
CREATE INDEX IF NOT EXISTS support_owner_changed ON support_queue_history(owner,until_seq);
CREATE INDEX IF NOT EXISTS support_state_changed ON support_queue_history(state,until_seq);
CREATE INDEX IF NOT EXISTS support_agent_changed ON support_queue_history(agent,state,until_seq);
CREATE TRIGGER IF NOT EXISTS support_remember_position AFTER UPDATE OF seq ON support_inbox BEGIN
 INSERT INTO support_queue_history(seq,until_seq,ticket,owner,state,agent) VALUES(OLD.seq,NEW.seq,OLD.ticket,OLD.owner,OLD.state,OLD.agent);
END;

-- Token log receipts and native dust share a single chronological cursor.
CREATE TABLE IF NOT EXISTS support_deposits(
 seq INTEGER PRIMARY KEY, owner TEXT NOT NULL REFERENCES users(id), network TEXT NOT NULL,
 reference TEXT NOT NULL, entry INTEGER NOT NULL, UNIQUE(network,reference,entry)
);
CREATE INDEX IF NOT EXISTS support_deposit_page ON support_deposits(owner,seq);
CREATE INDEX IF NOT EXISTS deposit_history_network ON support_deposits(owner,network,seq);
CREATE INDEX IF NOT EXISTS deposit_history_eth ON support_deposits(owner,seq) WHERE network='ERC20' AND entry=-1;
CREATE INDEX IF NOT EXISTS deposit_history_ethereum_tokens ON support_deposits(owner,seq) WHERE network='ERC20' AND entry>=0;
CREATE INDEX IF NOT EXISTS support_deposit_lookup ON support_deposits(owner,reference,seq);
CREATE INDEX IF NOT EXISTS support_transfer_page ON movements(uid,seq) WHERE reason='账户划出';
CREATE TRIGGER IF NOT EXISTS support_deposit_credit AFTER INSERT ON deposits BEGIN
 INSERT INTO support_deposits(owner,network,reference,entry) VALUES(NEW.uid,NEW.network,NEW.txid,NEW.idx);
END;
CREATE TRIGGER IF NOT EXISTS support_deposit_dust AFTER INSERT ON native_deposit_receipts WHEN NEW.amount=0 BEGIN
 INSERT INTO support_deposits(owner,network,reference,entry) VALUES(NEW.uid,NEW.network,NEW.txid,NEW.idx);
END;
CREATE TRIGGER IF NOT EXISTS support_deposit_removed AFTER DELETE ON deposits BEGIN
 DELETE FROM support_deposits WHERE network=OLD.network AND reference=OLD.txid AND entry=OLD.idx;
END;
CREATE TRIGGER IF NOT EXISTS support_dust_removed AFTER DELETE ON native_deposit_receipts WHEN OLD.amount=0 BEGIN
 DELETE FROM support_deposits WHERE network=OLD.network AND reference=OLD.txid AND entry=OLD.idx;
END;
