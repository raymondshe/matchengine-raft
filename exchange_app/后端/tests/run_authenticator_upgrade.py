"""Verify upgrade fencing, existing funds, and restoring a signed ledger with its separate verifier key."""
import argparse
import socket
import sqlite3
import subprocess
import uuid
from contextlib import closing
from copy import copy
from pathlib import Path

import fixture
from authenticator_fixture import enable, otp, setup
from test_platform import PlatformCase


def run(previous, current):
    original = fixture.BIN
    case = PlatformCase()
    try:
        fixture.BIN = previous
        with fixture.Instance() as f:
            case.f = f
            token, uid, account = case.user('migration-owner')
            case.credit(token, 200)
            case.move(token, 'spot', 50)
            wallets = case.me(token)['wallets']
            with socket.socket() as listener:
                listener.bind(('127.0.0.1', 0))
                bind = '127.0.0.1:' + str(listener.getsockname()[1])
            adjacent = {**f.env, 'EXCHANGE_BIND': bind}
            busy = subprocess.run([current, 'serve'], env=adjacent, capture_output=True, text=True, timeout=12)
            assert busy.returncode and '独占账本' in busy.stderr
            f.stop()
            fixture.BIN = current
            f.start()
            assert f.api('/auth/session', token)['owner'] == uid
            assert not f.api('/auth/security', token)['authenticator']['enabled']
            assert case.me(token)['wallets'] == wallets
            settings = setup(f, token, account)
            enable(f, token, settings)
            keyfile = Path(str(f.db) + '.authenticator.key')
            assert keyfile.is_file()
            backup = f.path / 'restored.sqlite3'
            with closing(sqlite3.connect(f.db.as_uri() + '?mode=ro', uri=True)) as source, closing(sqlite3.connect(backup)) as target:
                source.backup(target)
            restored = copy(f)
            restored.db = backup
            restored.base = 'http://' + bind
            restored.env = {**adjacent, 'EXCHANGE_DB': str(backup)}
            for mode in ('serve', 'serve-lan'):
                old = subprocess.run([previous, mode], env=restored.env, capture_output=True, text=True, timeout=8)
                assert old.returncode and '账本' in old.stderr
            restored.cli('audit-wallets')
            # Keep the original signing key for the current device. A restored service
            # issues its own fresh challenges against its own database.
            for key, tickets, _ in restored.signers.values():
                key.f = restored
                tickets.clear()
            restored.start()
            try:
                assert restored.api('/auth/security', token)['authenticator']['enabled']
                restored.api('/login', data={**account, 'authenticatorCode': otp(settings['setupKey'])}, want=503)
                assert not Path(str(backup) + '.authenticator.key').exists()
            finally:
                restored.stop()
            # Restore the key through the same explicit location used by operators.
            restored.env['EXCHANGE_AUTHENTICATOR_KEY_FILE'] = str(keyfile)
            restored.start()
            try:
                device = uuid.uuid4().hex * 2
                step = restored.api('/login', data=account, device=device)
                assert step == {'step': 'verify_device', 'authenticatorRequired': True}
                email = restored.email_proof('device', account, device=device)
                result = restored.api('/login', data={**account, **email, 'authenticatorCode': otp(settings['setupKey'])}, device=device)
                me = restored.api('/me', result['token'], device=device)
                assert me['user']['id'] == uid and me['wallets'] == wallets and me['authenticatorEnabled']
                restored.api('/auth/session', token, want=401)
                restored.cli('audit-wallets')
                restored.cli('audit-device-activity')
            finally:
                restored.stop()
            print('Upgrade preserved signed sessions and funds. Both old writer modes refused the backup. Separate verifier key restored access from a new verified device.')
    finally:
        fixture.BIN = original


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('previous', type=Path)
    parser.add_argument('current', type=Path)
    args = parser.parse_args()
    run(args.previous.resolve(), args.current.resolve())
