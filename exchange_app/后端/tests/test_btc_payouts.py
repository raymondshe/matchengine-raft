"""Bitcoin ledger identity and public API checks run without a Bitcoin installation."""
import json
import sqlite3
import subprocess
import unittest
import uuid
from contextlib import closing
from pathlib import Path
from fixture import BIN, Instance

GOLD=json.loads((Path(__file__).parent/'fixtures/bitcoin-regtest-withdrawal.json').read_text())['intent']


class BitcoinIsolation(unittest.TestCase):
    def test_regtest_pins_the_chain_and_separates_deposit_and_payout_wallets(self):
        route={'BTC_RPC_URL':'http://127.0.0.1:9/wallet/watch','EXCHANGE_BTC_REGTEST_ANCHOR':GOLD['anchor'],
               'EXCHANGE_BTC_PAYOUT_ADDRESS':GOLD['source'],'EXCHANGE_BTC_PAYOUT_MAX_FEE_SAT':'70000',
               'EXCHANGE_BTC_PAYOUT_FEE_RATE_SAT_VB':'3','EXCHANGE_WITHDRAW_BTC_FEE':'0.0001'}
        def refused(args,env):
            r=subprocess.run([BIN,*args],env=env,capture_output=True,timeout=8)
            self.assertNotEqual(r.returncode,0)
        with Instance(btc_lab=route) as f:
            self.assertEqual(f.api('/health')['mode'],'btc-regtest')
            u=f.signup({'email':uuid.uuid4().hex+'@lab.test','password':uuid.uuid4().hex})['token']
            options=f.api('/withdrawals',u)['options']
            self.assertEqual([(v['network'],v['decimals'],v['fee']) for v in options if v['enabled']],[('BTC',8,'0.0001')])
            f.cli('add-btc-regtest-address',GOLD['address'])
            refused(['add-btc-regtest-address',GOLD['source']],f.env)
            refused(['add-btc-regtest-address','1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa'],f.env)
            refused(['add-btc-regtest-address',GOLD['address']],{**f.env,'EXCHANGE_BTC_REGTEST_ANCHOR':'13'*32})
            refused(['init-staff'],f.env)
            refused(['serve-c2c-sandbox'],{**f.env,'EXCHANGE_SANDBOX_DB':str(f.db)})
            with closing(sqlite3.connect(f.db)) as db:
                self.assertEqual(db.execute('PRAGMA application_id').fetchone()[0],0x6af4f2b1)
                self.assertEqual(db.execute('SELECT anchor FROM btc_lab_identity').fetchone(),(GOLD['anchor'],))
                self.assertEqual(db.execute('SELECT COUNT(*) FROM addresses').fetchone()[0],1)
        with Instance() as main:
            refused(['serve-btc-regtest'],{**main.env,**route,'EXCHANGE_BTC_REGTEST_DB':str(main.db)})
            with closing(sqlite3.connect(main.db)) as db:
                self.assertEqual(db.execute('PRAGMA application_id').fetchone()[0],0x6df8f0b1)
                self.assertEqual(db.execute('SELECT COUNT(*) FROM btc_lab_identity').fetchone()[0],0)
