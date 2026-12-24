"""Upgrade an existing signed ledger and deliver personalized mail after an encrypted host handoff."""
import argparse
import os
import sqlite3
import subprocess
import uuid
from contextlib import closing
from pathlib import Path


def run(previous, current):
    os.environ['EXCHANGE_TEST_SERVER'] = str(current)
    import fixture
    from mail_code_fixture import BASE, has_marker, letter, set_marker
    from run_ledger_recovery import handoff, keys, wait_for
    from test_platform import PlatformCase

    try:
        fixture.BIN = previous
        with fixture.Instance() as f:
            case = PlatformCase()
            case.f = f
            token, uid, account = case.user('mail-upgrade')
            case.credit(token, 125)
            case.move(token, 'spot', 25)
            wallets = case.me(token)['wallets']
            with closing(sqlite3.connect(f.db)) as db, db:
                assert not db.execute("SELECT 1 FROM sqlite_schema WHERE name='account_mail_codes'").fetchone()
                db.execute("""CREATE TRIGGER fixture_legacy_ack BEFORE UPDATE OF state ON statement_ready_mail
                    WHEN NEW.state='sent' BEGIN SELECT RAISE(ABORT,'fixture legacy mail acknowledgment'); END""")
            today = f.api('/statements', token)['today']
            terms = dict(kind='ledger', startDate=today, endDate=today, notifyEmail=True)
            item = f.api('/statements', token, terms, uuid.uuid4().hex)['item']

            def published():
                with closing(sqlite3.connect(f.db)) as db:
                    row = db.execute("""SELECT m.mail_id FROM statement_ready_mail m JOIN account_statements s USING(seq)
                        WHERE s.id=? AND m.attempts=1""", (item['id'],)).fetchone()
                return row and (f.path/'mailbox'/(row[0]+'.eml')).is_file() and row[0]

            mail_id = wait_for(published)
            has_marker(letter(f, mail_id), None)
            original = (f.path/'mailbox'/(mail_id+'.eml')).read_bytes()
            f.stop()
            with closing(sqlite3.connect(f.db)) as db, db:
                db.execute('DROP TRIGGER fixture_legacy_ack')
            fixture.BIN = current
            f.start()
            assert f.api('/auth/security',token)['mailCode']['revision'] == 0
            enabled = set_marker(f, token, 'Rk7_C2')
            with closing(sqlite3.connect(f.db)) as db, db:
                db.execute('UPDATE statement_ready_mail SET ready_ms=0 WHERE mail_id=?',(mail_id,))
            def acknowledged():
                with closing(sqlite3.connect(f.db)) as db:
                    return db.execute('SELECT state FROM statement_ready_mail WHERE mail_id=?',(mail_id,)).fetchone()==('sent',)
            wait_for(acknowledged)
            assert (f.path/'mailbox'/(mail_id+'.eml')).read_bytes() == original
            keyfile = Path(str(f.db)+'.authenticator.key')
            assert keyfile.is_file() and keyfile.stat().st_mode & 0o077 == 0
            key, recipient, pin = keys(f)
            f.stop()
            dbcopy = f.path/'downgrade-check.sqlite3'
            with closing(sqlite3.connect(f.db)) as src, closing(sqlite3.connect(dbcopy)) as dst:
                src.backup(dst)
            for mode in ('serve', 'serve-lan'):
                result = subprocess.run([previous,mode],env={**f.env,'EXCHANGE_DB':str(dbcopy),'EXCHANGE_BIND':'127.0.0.1:0'},
                    capture_output=True,text=True,timeout=8)
                assert result.returncode and '账本' in result.stderr
            handoff(f, key, recipient, pin)
            assert f.api('/auth/security',token)['mailCode'] == enabled['mailCode']
            f.api('/auth/challenge',data={**account,'purpose':'recover'},want=503)
            assert not Path(str(f.db)+'.authenticator.key').exists()
            f.stop()
            f.env['EXCHANGE_AUTHENTICATOR_KEY_FILE'] = str(keyfile)
            f.start()
            assert f.api(BASE+'/receipt',token,{},enabled['operation'])['item'] == enabled
            notice = f.api('/auth/challenge',token,{**account,'purpose':'password'})
            has_marker(letter(f,notice['challenge']),'Rk7_C2')
            set_marker(f,token,'Yb9_8Q',1,'Rk7_C2')
            assert case.me(token)['wallets'] == wallets
            f.cli('audit-wallets')
            f.cli('audit-device-activity')
            print('Legacy signed sessions, funds and pending mail preserved. Previous writers refused the upgraded ledger. Restored mailbox identity and rotation passed with the separately restored key.')
    finally:
        fixture.BIN = current


if __name__ == '__main__':
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('previous',type=Path)
    p.add_argument('current',type=Path)
    args = p.parse_args()
    run(args.previous.resolve(strict=True),args.current.resolve(strict=True))
