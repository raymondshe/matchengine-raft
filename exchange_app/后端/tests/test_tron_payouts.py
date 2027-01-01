"""Cold private-network and signer checks with no external nodes."""
import sqlite3
import subprocess
import unittest
import uuid
from contextlib import closing

from fixture import BIN, Instance, tron_address


class TronIsolation(unittest.TestCase):
    def test_lab_ledger_pins_genesis_and_token_and_separates_every_service_mode(self):
        genesis='0'*16+'18'*24
        public=tron_address('93'*20)
        route={'EXCHANGE_TRON_LAB_GENESIS':genesis,'EXCHANGE_TRON_LAB_CONTRACT':public,
               'EXCHANGE_TRON_PAYOUT_ADDRESS':tron_address('87'*20),'EXCHANGE_TRON_PAYOUT_MAX_FEE_SUN':'30000000',
               'EXCHANGE_WITHDRAW_USDT_TRC20_FEE':'0.5'}
        with Instance(tron_lab=route) as f:
            def refused(command,env):
                r=subprocess.run([BIN,*command],env={**f.env,**env},capture_output=True,timeout=5)
                self.assertNotEqual(r.returncode,0)
            u=f.signup({'email':uuid.uuid4().hex+'@lab.test','password':uuid.uuid4().hex})['token']
            self.assertEqual(f.api('/health')['mode'],'tron-lab')
            activity=f.api('/withdrawals',u)
            self.assertEqual(activity['environment'],'tron-lab')
            self.assertTrue(all(not v['enabled'] for v in activity['options']))
            self.assertFalse(f.api('/me',u)['networks']['ERC20'])
            f.cli('add-tron-lab-address',tron_address('a6'*20))
            refused(['init-staff'],{})
            refused(['serve-c2c-sandbox'],{'EXCHANGE_SANDBOX_DB':str(f.db)})
            refused(['add-tron-lab-address',tron_address('37'*20)],{'EXCHANGE_TRON_LAB_GENESIS':'0'*16+'78'*24})
            refused(['add-tron-lab-address',tron_address('37'*20)],{'EXCHANGE_TRON_LAB_CONTRACT':tron_address('73'*20)})
            refused(['add-tron-lab-address',route['EXCHANGE_TRON_PAYOUT_ADDRESS']],{})
            with closing(sqlite3.connect(f.db)) as db:
                self.assertEqual(db.execute('PRAGMA application_id').fetchone()[0],0x7cf2ecb1)
                self.assertEqual(db.execute('SELECT genesis,token FROM tron_lab_identity').fetchone(),(genesis,public))
                self.assertEqual(db.execute('SELECT COUNT(*) FROM addresses').fetchone()[0],1)
        with Instance() as main:
            refused(['serve-tron-lab'],{**main.env,**route,'EXCHANGE_TRON_LAB_DB':str(main.db)})
            with closing(sqlite3.connect(main.db)) as db:
                self.assertEqual(db.execute('PRAGMA application_id').fetchone()[0],0x6df8f0b1)
                self.assertEqual(db.execute('SELECT COUNT(*) FROM tron_lab_identity').fetchone()[0],0)

    def test_four_byte_chain_id_with_a_leading_zero_still_requires_the_full_genesis(self):
        genesis = '0'*16 + '18'*20 + '0123abcd'
        token_contract = '93'*20
        with Instance(tron_lab={
            'EXCHANGE_TRON_LAB_GENESIS':genesis,
            'EXCHANGE_TRON_LAB_CONTRACT':tron_address(token_contract),
            'EXCHANGE_TRON_PAYOUT_ADDRESS':tron_address('87'*20),
            'EXCHANGE_TRON_PAYOUT_MAX_FEE_SUN':'30000000'
        }) as f:
            who=f.signup({'email':uuid.uuid4().hex+'@lab.test','password':uuid.uuid4().hex})['token']
            raw='ab'*20
            f.cli('add-tron-lab-address',tron_address(raw))
            self.assertEqual(f.cmd(who,'address',network='TRC20')['address'],tron_address(raw))
            receipt=f.transfer_event('TRC20',raw,'1',contract=token_contract)
            f.tron_genesis=genesis
            f.tron_chain='0x0123abcd'
            self.assertEqual(f.verify(who,'TRC20',receipt)['new'],1)
            f.tron_chain='0x123abcd'
            self.assertEqual(f.verify(who,'TRC20',receipt)['new'],0)
            for invalid in ('0x123abce','0x','0x000123abcd','123abcd'):
                f.tron_chain=invalid
                f.verify(who,'TRC20',receipt,want=422)
            f.tron_chain='0x0123abcd'
            f.tron_genesis='0'*16+'19'*20+'0123abcd'
            f.verify(who,'TRC20',receipt,want=422)
