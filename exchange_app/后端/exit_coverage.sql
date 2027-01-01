-- A new root is an explicit authorization. A child covers only the owner's passive
-- exposure on a new bilateral lot. Existing exit plans retain their original scope.
CREATE TABLE IF NOT EXISTS exit_coverage(
 seq INTEGER PRIMARY KEY, plan TEXT NOT NULL UNIQUE REFERENCES exit_plans(id),
 root TEXT NOT NULL REFERENCES exit_plans(id), parent TEXT REFERENCES exit_plans(id),
 granted INTEGER NOT NULL CHECK(granted>0 AND granted%10000=0),
 delegated INTEGER NOT NULL DEFAULT 0 CHECK(delegated BETWEEN 0 AND granted AND delegated%10000=0),
 active INTEGER NOT NULL DEFAULT 1 CHECK(active IN(0,1)), at_ms INTEGER NOT NULL CHECK(at_ms>0),
 journal TEXT, origin_size INTEGER, moved INTEGER, before_cap INTEGER, inherited_extreme INTEGER,
 CHECK((parent IS NULL AND root=plan AND journal IS NULL AND origin_size IS NULL AND moved IS NULL
              AND before_cap IS NULL AND inherited_extreme IS NULL)
    OR (parent IS NOT NULL AND root<>plan AND parent<>plan AND journal IS NOT NULL
              AND origin_size IS NOT NULL AND moved IS NOT NULL AND before_cap IS NOT NULL
              AND moved BETWEEN 1 AND origin_size AND before_cap BETWEEN 1 AND origin_size
              AND granted=before_cap-MIN(before_cap,origin_size-moved))),
 UNIQUE(parent,journal)
);
CREATE INDEX IF NOT EXISTS exit_coverage_root ON exit_coverage(root,seq);
CREATE INDEX IF NOT EXISTS exit_coverage_active ON exit_coverage(root,plan) WHERE active=1;
CREATE INDEX IF NOT EXISTS exit_coverage_parent ON exit_coverage(parent,seq);
CREATE INDEX IF NOT EXISTS exit_coverage_journal ON perp_close_receipts(journal,origin);
CREATE TRIGGER IF NOT EXISTS exit_coverage_ended AFTER UPDATE OF state ON exit_plans
 WHEN OLD.state='armed' AND NEW.state<>'armed' BEGIN
 UPDATE exit_coverage SET active=0 WHERE plan=NEW.id AND active=1;
END;
CREATE TRIGGER IF NOT EXISTS exit_coverage_terms BEFORE UPDATE OF plan,root,parent,granted,at_ms,journal,origin_size,moved,before_cap,inherited_extreme ON exit_coverage
 BEGIN SELECT RAISE(ABORT,'immutable exit protection terms'); END;
CREATE TRIGGER IF NOT EXISTS exit_coverage_keep BEFORE DELETE ON exit_coverage
 BEGIN SELECT RAISE(ABORT,'retained exit protection terms'); END;
CREATE INDEX IF NOT EXISTS exit_coverage_authority ON commands(uid,json_extract(result,'$.id')) WHERE json_extract(result,'$.followPosition')=1;
