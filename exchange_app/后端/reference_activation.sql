-- Protect the old series and its boundary after first binding, without writing
-- a synthetic price or replacing any pre-existing observation.
CREATE TRIGGER reference_activation_mark_insert BEFORE INSERT ON mark_samples
 WHEN EXISTS(SELECT 1 FROM reference_cutovers l,dual_policy d WHERE l.symbol=NEW.symbol
     AND NEW.observed_ms<=l.legacy_ms AND d.id=1 AND d.activation IS NOT NULL)
 BEGIN SELECT RAISE(ABORT,'fixed legacy mark archive'); END;
CREATE TRIGGER reference_activation_mark_update BEFORE UPDATE ON mark_samples
 WHEN EXISTS(SELECT 1 FROM reference_cutovers l WHERE
   (l.symbol=OLD.symbol AND OLD.observed_ms<=l.legacy_ms)
    OR (l.symbol=NEW.symbol AND NEW.observed_ms<=l.legacy_ms))
 BEGIN SELECT RAISE(ABORT,'fixed legacy mark archive'); END;
CREATE TRIGGER reference_activation_mark_delete BEFORE DELETE ON mark_samples
 WHEN EXISTS(SELECT 1 FROM reference_cutovers l WHERE l.symbol=OLD.symbol AND OLD.observed_ms<=l.legacy_ms)
 BEGIN SELECT RAISE(ABORT,'fixed legacy mark archive'); END;
CREATE TRIGGER reference_activation_cutover_insert BEFORE INSERT ON reference_cutovers
 BEGIN SELECT RAISE(ABORT,'fixed legacy price boundary'); END;
CREATE TRIGGER reference_activation_cutover_update BEFORE UPDATE ON reference_cutovers
 BEGIN SELECT RAISE(ABORT,'fixed legacy price boundary'); END;
CREATE TRIGGER reference_activation_cutover_delete BEFORE DELETE ON reference_cutovers
 BEGIN SELECT RAISE(ABORT,'fixed legacy price boundary'); END;
