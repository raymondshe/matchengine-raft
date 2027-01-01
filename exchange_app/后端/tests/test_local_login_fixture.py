import importlib.util
import json
import sqlite3
import stat
import unittest
from contextlib import closing
from pathlib import Path
from unittest.mock import patch
from urllib.parse import urlsplit

from fixture import Instance

script = Path(__file__).resolve().parents[2] / '前端/scripts/prepare-test-login.py'
spec = importlib.util.spec_from_file_location('local_test_login', script)
setup = importlib.util.module_from_spec(spec)
spec.loader.exec_module(setup)


class LocalTestLogin(unittest.TestCase):
    def test_preparation_is_repeatable_and_does_not_replace_the_trusted_device(self):
        with Instance(sandbox=True) as f:
            config = f.path / 'fixtures.json'
            port = urlsplit(f.base).port
            scope = f.api('/health')['testLoginScope']
            with patch.object(setup, 'private_dir', f.path), patch.object(setup, 'fixtures', config):
                setup.prepare(port, f.path / 'mailbox')
                record = json.loads(config.read_text())[scope]
                self.assertTrue(record['ready'])
                self.assertEqual(stat.S_IMODE(config.stat().st_mode), 0o600)
                creds = {k: record[k] for k in ('email', 'password')}
                self.assertEqual(f.api('/login', data=creds), {'step': 'verify_device'})
                token = f.api('/login', data={**creds, **f.email_proof('device', creds)})['token']
                setup.prepare(port, f.path / 'mailbox')
                self.assertEqual(json.loads(config.read_text())[scope], record)
                self.assertEqual(f.api('/me', token)['user']['role'], 'customer')
                with closing(sqlite3.connect(f.db)) as db:
                    self.assertEqual(db.execute('SELECT COUNT(*) FROM users WHERE login=?', (creds['email'],)).fetchone()[0], 1)
                    self.assertEqual(db.execute('SELECT COUNT(*) FROM wallets w JOIN users u ON w.uid=u.id WHERE u.login=? AND (w.free>0 OR w.held>0)', (creds['email'],)).fetchone()[0], 0)
                f.stop()
                f.start()
                self.assertEqual(f.api('/health')['testLoginScope'], scope)

    def test_release_server_does_not_announce_a_fixture_even_with_a_pickup_mailbox(self):
        with Instance() as f:
            self.assertNotIn('testLoginScope', f.api('/health'))
            with self.assertRaisesRegex(ValueError, '调试服务'):
                setup.prepare(urlsplit(f.base).port, f.path / 'mailbox')
