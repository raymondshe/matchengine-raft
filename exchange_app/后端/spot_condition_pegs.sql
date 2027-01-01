CREATE TABLE IF NOT EXISTS spot_condition_peg_legs(
 plan TEXT NOT NULL REFERENCES spot_plans(id), leg TEXT NOT NULL CHECK(leg IN ('takeProfit','stopLoss')),
 terms TEXT NOT NULL CHECK(json_valid(terms) AND json_type(terms,'$.pegPriceType') IS 'text'
 AND json_extract(terms,'$.pegPriceType') IN ('PRIMARY_PEG','MARKET_PEG') AND json_extract(terms,'$.pegOffsetType') IS 'PRICE_LEVEL'
 AND json_type(terms,'$.pegOffsetValue') IS 'integer' AND json_extract(terms,'$.pegOffsetValue') BETWEEN 0 AND 100),
 reserve_price INTEGER NOT NULL CHECK(reserve_price>0 AND reserve_price%1000000=0),
 PRIMARY KEY(plan,leg)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS spot_condition_peg_samples(
 plan TEXT NOT NULL,leg TEXT NOT NULL,fill INTEGER NOT NULL REFERENCES fills(seq),at_ms INTEGER NOT NULL CHECK(at_ms>0),
 snapshot TEXT,reason TEXT NOT NULL,
 CHECK((snapshot IS NULL AND length(reason)>0) OR (snapshot IS NOT NULL AND json_valid(snapshot) AND reason='')),
 PRIMARY KEY(plan,leg), FOREIGN KEY(plan,leg) REFERENCES spot_condition_peg_legs(plan,leg)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS spot_list_peg_activations(
 working_id TEXT PRIMARY KEY NOT NULL REFERENCES spot_order_lists(working_id), fill INTEGER NOT NULL REFERENCES fills(seq)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS command_condition_peg_owner ON commands(json_extract(result,'$.id')) WHERE json_type(result,'$.pegLegs')='object';
CREATE TRIGGER IF NOT EXISTS spot_peg_trigger_sample BEFORE UPDATE OF state ON spot_plans
 WHEN NEW.state='queued' AND EXISTS(SELECT 1 FROM spot_condition_peg_legs WHERE plan=NEW.id AND leg=NEW.winner)
 AND NOT EXISTS(SELECT 1 FROM spot_condition_peg_samples WHERE plan=NEW.id AND leg=NEW.winner AND fill=NEW.observed_seq)
 BEGIN SELECT RAISE(ABORT,'spot peg trigger requires a compatible writer'); END;
CREATE TRIGGER IF NOT EXISTS spot_peg_trigger_child BEFORE UPDATE OF child_id,state ON spot_plans
 WHEN OLD.state='queued' AND NEW.child_id IS NOT NULL AND EXISTS(SELECT 1 FROM spot_condition_peg_legs WHERE plan=NEW.id AND leg=NEW.winner)
 AND NOT EXISTS(SELECT 1 FROM spot_condition_peg_samples s JOIN spot_peg_orders g ON g.order_id=NEW.child_id
 WHERE s.plan=NEW.id AND s.leg=NEW.winner AND s.snapshot=g.snapshot)
 BEGIN SELECT RAISE(ABORT,'spot peg child does not match its trigger'); END;
CREATE TRIGGER IF NOT EXISTS spot_peg_list_activation BEFORE UPDATE OF state ON spot_order_lists
 WHEN OLD.state='waiting' AND NEW.state IN ('activated','rejected') AND
 (json_type(NEW.take_leg,'$.pegPriceType') IS 'text' OR json_type(NEW.stop_leg,'$.pegPriceType') IS 'text')
 AND NOT EXISTS(SELECT 1 FROM spot_list_peg_activations WHERE working_id=NEW.working_id AND fill=NEW.activation_seq)
 BEGIN SELECT RAISE(ABORT,'spot peg follow-up requires a compatible writer'); END;
CREATE TRIGGER IF NOT EXISTS spot_condition_peg_legs_update BEFORE UPDATE ON spot_condition_peg_legs
 BEGIN SELECT RAISE(ABORT,'immutable condition pricing evidence'); END;
CREATE TRIGGER IF NOT EXISTS spot_condition_peg_legs_delete BEFORE DELETE ON spot_condition_peg_legs
 BEGIN SELECT RAISE(ABORT,'immutable condition pricing evidence'); END;
CREATE TRIGGER IF NOT EXISTS spot_condition_peg_legs_insert BEFORE INSERT ON spot_condition_peg_legs WHEN EXISTS(SELECT 1 FROM spot_condition_peg_legs WHERE plan=NEW.plan AND leg=NEW.leg)
 BEGIN SELECT RAISE(ABORT,'immutable condition pricing evidence'); END;
CREATE TRIGGER IF NOT EXISTS spot_condition_peg_samples_update BEFORE UPDATE ON spot_condition_peg_samples
 BEGIN SELECT RAISE(ABORT,'immutable condition pricing evidence'); END;
CREATE TRIGGER IF NOT EXISTS spot_condition_peg_samples_delete BEFORE DELETE ON spot_condition_peg_samples
 BEGIN SELECT RAISE(ABORT,'immutable condition pricing evidence'); END;
CREATE TRIGGER IF NOT EXISTS spot_condition_peg_samples_insert BEFORE INSERT ON spot_condition_peg_samples WHEN EXISTS(SELECT 1 FROM spot_condition_peg_samples WHERE plan=NEW.plan AND leg=NEW.leg)
 BEGIN SELECT RAISE(ABORT,'immutable condition pricing evidence'); END;
CREATE TRIGGER IF NOT EXISTS spot_list_peg_activations_update BEFORE UPDATE ON spot_list_peg_activations
 BEGIN SELECT RAISE(ABORT,'immutable condition pricing evidence'); END;
CREATE TRIGGER IF NOT EXISTS spot_list_peg_activations_delete BEFORE DELETE ON spot_list_peg_activations
 BEGIN SELECT RAISE(ABORT,'immutable condition pricing evidence'); END;
CREATE TRIGGER IF NOT EXISTS spot_list_peg_activations_insert BEFORE INSERT ON spot_list_peg_activations WHEN EXISTS(SELECT 1 FROM spot_list_peg_activations WHERE working_id=NEW.working_id)
 BEGIN SELECT RAISE(ABORT,'immutable condition pricing evidence'); END;
