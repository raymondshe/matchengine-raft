-- Preserve the first accepted crossing even when the next price recovers before the worker runs.
CREATE TRIGGER IF NOT EXISTS grid_sample AFTER INSERT ON spot_reference_samples
BEGIN
 INSERT INTO spot_grid_hits(plan,observed_ms,price)
 SELECT id,NEW.observed_ms,NEW.price FROM spot_grids g WHERE g.state='active' AND symbol=NEW.symbol
 AND NEW.observed_ms>=g.created_ms AND (NEW.price<=g.down OR NEW.price>=g.up)
 AND NOT EXISTS(SELECT 1 FROM spot_grid_hits h WHERE h.plan=g.id);
END;
