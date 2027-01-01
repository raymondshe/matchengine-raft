"""A sandbox provider cannot replace production or the origin of existing perpetual quotes."""
import sqlite3
import subprocess
import unittest
from contextlib import closing

from fixture import BIN,Instance


class ProviderBoundary(unittest.TestCase):
    def attempt(self,f,mode,feed):
        f.stop()
        check=subprocess.run([BIN,mode],env=dict(f.env,EXCHANGE_SANDBOX_PERP_PROVIDER=feed),
                             timeout=18,capture_output=True)
        self.assertNotEqual(check.returncode,0)
        with closing(sqlite3.connect(f.db)) as db:
            self.assertEqual(db.execute("SELECT COUNT(*) FROM sqlite_schema WHERE name='sandbox_bitget_quotes'").fetchone()[0],0)
        return check.stderr.decode()

    def test_primary_rejects_sandbox_data_even_with_empty_trading_history(self):
        with Instance(legacy_lan=True) as f:
            self.assertIn('只允许在 C2C 隔离账本',self.attempt(f,'serve-lan','bitget'))

    def test_invalid_provider_never_falls_back(self):
        with Instance(sandbox=True) as f:
            self.assertIn('只允许在 C2C 隔离账本',self.attempt(f,'serve-c2c-sandbox','invalid'))

    def test_default_perp_history_is_not_relabelled(self):
        with Instance(sandbox=True) as f:
            self.assertEqual(f.api('/health')['perpetualSource'],'usd-m-premium-index')
            with closing(sqlite3.connect(f.db)) as db,db:
                db.execute("INSERT OR IGNORE INTO perp_reference_quotes VALUES('ETH',1760000000000,100,101,1760000000020)")
            self.assertIn('不能切换',self.attempt(f,'serve-c2c-sandbox','bitget'))
            f.start()
            self.assertEqual(f.api('/health')['perpetualSource'],'usd-m-premium-index')
            f.cli('audit-funding')
