-- The order book owns every reserve. Legs identify the corresponding ordinary
-- spot orders. A single position on the ladder can only advance once per fill.
CREATE TABLE IF NOT EXISTS spot_grids(
 seq INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, uid TEXT NOT NULL REFERENCES users,
 symbol TEXT NOT NULL, quantity INTEGER NOT NULL CHECK(quantity>0),
 nonce TEXT NOT NULL, request TEXT NOT NULL CHECK(json_valid(request)),
 created_ms INTEGER NOT NULL, expires_ms INTEGER NOT NULL CHECK(expires_ms>created_ms),
 floors INTEGER NOT NULL CHECK(floors BETWEEN 2 AND 32), rounds INTEGER NOT NULL CHECK(rounds BETWEEN 1 AND 100),
 down INTEGER, up INTEGER, state TEXT NOT NULL DEFAULT 'active' CHECK(state IN('active','stopped','completed','expired','protected','failed')),
 ended_ms INTEGER, reason TEXT NOT NULL DEFAULT '', stop_nonce TEXT, cancelled INTEGER NOT NULL DEFAULT 0,
 UNIQUE(uid,nonce), CHECK((state='active')=(ended_ms IS NULL)), CHECK(ended_ms IS NULL OR ended_ms>=created_ms)
);
CREATE INDEX IF NOT EXISTS spot_grids_owner ON spot_grids(uid,seq);
CREATE INDEX IF NOT EXISTS spot_grids_active ON spot_grids(symbol,seq) WHERE state='active';
CREATE UNIQUE INDEX IF NOT EXISTS spot_grids_one ON spot_grids(uid,symbol) WHERE state='active';
CREATE TABLE IF NOT EXISTS spot_grid_legs(
 seq INTEGER PRIMARY KEY, plan TEXT NOT NULL REFERENCES spot_grids(id),
 cell INTEGER NOT NULL CHECK(cell BETWEEN 1 AND 32), leg INTEGER NOT NULL CHECK(leg BETWEEN 1 AND 200),
 child TEXT NOT NULL UNIQUE REFERENCES orders(id), at_ms INTEGER NOT NULL, UNIQUE(plan,cell,leg)
);
CREATE INDEX IF NOT EXISTS grid_history ON spot_grid_legs(plan,seq);
CREATE TABLE IF NOT EXISTS spot_grid_hits(
 plan TEXT PRIMARY KEY REFERENCES spot_grids(id), observed_ms INTEGER NOT NULL, price INTEGER NOT NULL
);
CREATE VIEW IF NOT EXISTS spot_grid_heads AS
 SELECT g.id plan,l.cell,l.leg,l.child,o.state,o.stp_prevented,o.reserve,o.side,o.remaining,o.price,o.quantity,
   (o.state='filled' AND o.stp_prevented=0 AND l.leg<2*g.rounds) renew
 FROM spot_grids g JOIN json_each(g.request,'$.terms.layout.cells') j
 JOIN spot_grid_legs l ON l.seq=(SELECT x.seq FROM spot_grid_legs x WHERE x.plan=g.id AND x.cell=j.key+1 ORDER BY x.leg DESC LIMIT 1)
 JOIN orders o ON o.id=l.child;
CREATE TRIGGER IF NOT EXISTS grid_finish BEFORE UPDATE ON spot_grids
WHEN OLD.state<>'active' OR NEW.state='active' OR NEW.id<>OLD.id OR NEW.seq<>OLD.seq OR NEW.uid<>OLD.uid OR NEW.nonce<>OLD.nonce
 OR NEW.request<>OLD.request OR NEW.symbol<>OLD.symbol OR NEW.quantity<>OLD.quantity OR NEW.created_ms<>OLD.created_ms
 OR NEW.expires_ms<>OLD.expires_ms OR NEW.floors<>OLD.floors OR NEW.rounds<>OLD.rounds OR NEW.down IS NOT OLD.down OR NEW.up IS NOT OLD.up
 OR EXISTS(SELECT 1 FROM spot_grid_heads WHERE plan=OLD.id AND state='open')
BEGIN SELECT RAISE(ABORT,'grid termination mismatch'); END;
CREATE TRIGGER IF NOT EXISTS grid_preserve BEFORE DELETE ON spot_grids BEGIN SELECT RAISE(ABORT,'immutable grid'); END;
CREATE TRIGGER IF NOT EXISTS grid_leg_proof BEFORE INSERT ON spot_grid_legs
WHEN NOT EXISTS(SELECT 1 FROM spot_grids g JOIN orders o ON o.id=NEW.child
 WHERE g.id=NEW.plan AND g.state='active' AND g.uid=o.uid AND g.symbol=o.symbol AND o.wallet='spot' AND o.venue='spot'
 AND NEW.cell<=g.floors AND NEW.leg<=2*g.rounds AND NEW.at_ms>=g.created_ms AND NEW.at_ms<g.expires_ms
 AND (NEW.leg=1 OR EXISTS(SELECT 1 FROM spot_grid_legs l JOIN orders p ON p.id=l.child WHERE l.plan=g.id AND l.cell=NEW.cell
 AND l.leg=NEW.leg-1 AND l.at_ms<=NEW.at_ms AND p.state='filled' AND p.stp_prevented=0 AND p.side<>o.side)))
BEGIN SELECT RAISE(ABORT,'grid leg mismatch'); END;
CREATE TRIGGER IF NOT EXISTS grid_leg_keep BEFORE UPDATE ON spot_grid_legs BEGIN SELECT RAISE(ABORT,'immutable grid leg'); END;
CREATE TRIGGER IF NOT EXISTS grid_leg_preserve BEFORE DELETE ON spot_grid_legs BEGIN SELECT RAISE(ABORT,'immutable grid leg'); END;
CREATE TRIGGER IF NOT EXISTS grid_hit_keep BEFORE UPDATE ON spot_grid_hits BEGIN SELECT RAISE(ABORT,'immutable grid trigger'); END;
CREATE TRIGGER IF NOT EXISTS grid_hit_preserve BEFORE DELETE ON spot_grid_hits BEGIN SELECT RAISE(ABORT,'immutable grid trigger'); END;
