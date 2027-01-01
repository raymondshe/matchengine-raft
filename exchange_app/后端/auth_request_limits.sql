CREATE VIEW auth_request_policy(scope,maximum) AS VALUES
 ('password_source',100), ('password_account',25), ('email_source',60),
 ('signup_source',45), ('recovery_source',40),
 ('protection_source',100), ('protection_challenge',25);

CREATE TABLE auth_request_windows (
 scope TEXT NOT NULL,
 subject BLOB NOT NULL CHECK(typeof(subject)='blob' AND length(subject)=32),
 period INTEGER NOT NULL CHECK(typeof(period)='integer' AND period>=0),
 used INTEGER NOT NULL CHECK(typeof(used)='integer' AND used>0),
 PRIMARY KEY(scope,subject)
) WITHOUT ROWID;
CREATE INDEX auth_request_expiry ON auth_request_windows(period,scope);

CREATE TRIGGER auth_request_first BEFORE INSERT ON auth_request_windows
 WHEN NEW.used<>1 OR NOT EXISTS(SELECT 1 FROM auth_request_policy WHERE scope=NEW.scope)
 BEGIN SELECT RAISE(ABORT,'invalid initial authentication allowance'); END;
CREATE TRIGGER auth_request_next BEFORE UPDATE ON auth_request_windows
 WHEN NEW.scope<>OLD.scope OR NEW.subject<>OLD.subject OR NEW.period<OLD.period
   OR NEW.used<>CASE WHEN NEW.period>OLD.period THEN 1 ELSE OLD.used+1 END
   OR NEW.used>(SELECT maximum FROM auth_request_policy WHERE scope=NEW.scope)
 BEGIN SELECT RAISE(ABORT,'invalid authentication allowance transition'); END;
CREATE TRIGGER auth_request_keep_active BEFORE DELETE ON auth_request_windows
 WHEN OLD.period>=unixepoch()/300
 BEGIN SELECT RAISE(ABORT,'active authentication allowance is retained'); END;
