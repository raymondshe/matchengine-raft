"""Android hardware enrollment and request enforcement against an isolated ledger."""
import base64
from copy import copy
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import json
import sqlite3
import subprocess
import time
import unittest
import uuid

from fixture import Instance
from test_c2c_incoming import second_service
from signed_device import SignedClient, digest


def sign(key, text):
    signature = subprocess.check_output(['openssl', 'dgst', '-sha256', '-sign', key], input=text.encode())
    return base64.b64encode(signature).decode()


class HardwareClient(SignedClient):
    def __init__(self, fixture):
        super().__init__(fixture)
        self.cosigners = []

    def envelope(self, *args, **kwargs):
        path, method, headers, body = super().envelope(*args, **kwargs)
        fields = ['exchange-android-hardware-proof-v1', 'exchange-device-proof-v1',
                  headers['X-Device-Challenge'], method, path,
                  digest(headers.get('Authorization', '').encode()),
                  digest(headers.get('Idempotency-Key', '').encode()), digest(b''), digest(body or b'')]
        if self.cosigners:
            headers['X-Device-Hardware-Signature'] = ','.join(sign(k.key, '\n'.join(fields)) for k in self.cosigners)
        return path, method, headers, body


class AndroidAttestation(unittest.TestCase):
    def setUp(self):
        self.f = Instance().__enter__()
        self.addCleanup(self.f.__exit__, None, None, None)
        self.f.stop()
        self.f.env.update(EXCHANGE_ANDROID_PACKAGE='test.exchange.wallet', EXCHANGE_ANDROID_SIGNER_SHA256='ab' * 32)
        self.f.start()
        self.phone = HardwareClient(self.f)
        self.hardware = SignedClient(self.f)
        self.credentials = dict(email=uuid.uuid4().hex + '@hardware.test', password=uuid.uuid4().hex)
        self.token = self.phone.api('/register', data={**self.credentials, **self.phone.email('register', self.credentials)})['token']
        self.uid = self.phone.api('/auth/session', self.token)['owner']
        self.root = '/auth/android-attestation'

    def test_enrollment_challenges_are_scoped_and_untrusted_chains_cannot_send_mail(self):
        p = self.phone
        details = p.api('/auth/security', self.token)['androidHardware']
        self.assertEqual(details, {'state': 'available', 'debug': False})
        p.api(self.root + '/challenge', data={}, want=401)
        legacy = copy(self.f)
        legacy.signature_required = False
        self.assertEqual(legacy.api(self.root+'/challenge', self.token, {}, want=403)['code'], 'DEVICE_SIGNATURE_REQUIRED')
        other = SignedClient(self.f)
        other.api(self.root + '/challenge', self.token, {}, want=401)
        prev, current = [p.api(self.root + '/challenge', self.token, {}) for _ in range(2)]
        self.assertEqual(current['owner'], self.uid)
        self.assertEqual(current['package'], 'test.exchange.wallet')
        self.assertNotEqual(prev['nonce'], current['nonce'])
        letters = set((self.f.path / 'mailbox').glob('*.eml'))
        for nonce in (prev['nonce'], current['nonce']):
            proof = sign(self.hardware.key, '\n'.join(['exchange-android-enroll-v1', nonce, p.public, self.uid]))
            # The full supported chain envelope fits through both the signing middleware and JSON extractor.
            offer = dict(nonce=nonce, publicKey=self.hardware.public, certificates=['AAAA' * 1400] * 8, proof=proof)
            p.api(self.root + '/email', self.token, offer, want=422)
        p.api(self.root + '/confirm', self.token, dict(nonce=current['nonce'], challenge='none', code='00000000', proof=''), want=422)
        self.assertEqual(set((self.f.path / 'mailbox').glob('*.eml')), letters)
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute('SELECT nonce,evidence FROM android_hardware_pending').fetchall(), [(current['nonce'], None)])
            self.assertEqual(db.execute('SELECT COUNT(*) FROM android_hardware_keys').fetchone(), (0,))

    def use_verified_record(self):
        # Transport/ledger fixture only. Positive X.509 enrollment is tested separately on the handset.
        p, h, f = self.phone, self.hardware, self.f
        signer, key = (digest(base64.b64decode(v.public)) for v in (p, h))
        at = int(time.time())
        evidence = dict(publicKey=h.public, level='TEE', package=f.env['EXCHANGE_ANDROID_PACKAGE'],
                        signatures=['ab' * 32], patch=202602, serials=['abc'], until=at + 7200, debug=False,
                        root='cedb1cb6dc896ae5ec797348bce9286753c2b38ee71ce0fbe34a9a1248800dfc')
        with closing(sqlite3.connect(f.db)) as db, db:
            db.execute('INSERT INTO android_hardware_keys(signer,device_hash,key_hash,uid,nonce,evidence,activated) VALUES(?,?,?,?,?,?,?)',
                       (signer, uuid.uuid4().hex, key, self.uid, '12' * 32, json.dumps(evidence), at))
            db.execute('INSERT INTO android_attestation_status_cache VALUES(1,?,?,?)', (at, at + 3500, '{"entries":{}}'))
        self.assertEqual(p.api('/auth/session', self.token, want=403)['code'], 'ANDROID_HARDWARE_REQUIRED')
        p.cosigners = [h]
        # Authenticate the test composite installation through the ordinary device-change and email path.
        self.assertEqual(p.api('/login', data=self.credentials)['step'], 'verify_device')
        device_code = p.email('device', self.credentials)
        self.last_device_challenge = device_code['challenge']
        self.token = p.api('/login', data={**self.credentials, **device_code})['token']
        self.assertEqual(p.api('/auth/security', self.token)['androidHardware']['state'], 'verified')

    def test_funded_command_requires_current_hardware_signature_on_both_workers(self):
        self.use_verified_record()
        f, p, t = self.f, self.phone, self.token
        address = self.uid.replace('-', '').ljust(40, '1')
        f.cli('add-address', 'ERC20', '0x' + address)
        p.api('/command', t, dict(kind='address', network='ERC20'), uuid.uuid4().hex)
        tx = f.transfer_event('ERC20', address, '7')
        p.api('/deposits/verify', t, dict(network='ERC20', asset='USDT', txid=tx))
        transfer = {'kind': 'transfer', 'from': 'funding', 'to': 'spot', 'asset': 'USDT', 'quantity': '2'}
        nonce = uuid.uuid4().hex
        for keys in ([], [SignedClient(f)]):
            p.cosigners = keys
            self.assertEqual(p.api('/command', t, transfer, nonce, want=403)['code'], 'ANDROID_HARDWARE_REQUIRED')
        p.cosigners = [SignedClient(f), self.hardware]  # response-loss recovery while rotating
        packet = p.envelope('/command', t, transfer, nonce)
        with second_service(f) as peer, ThreadPoolExecutor(2) as pool:
            replies = list(pool.map(lambda server: p.send(packet, want=None, service=server), (f, peer)))
        self.assertEqual(sorted(s for s, _ in replies), [200, 428])
        receipt = next(v for s, v in replies if s == 200)
        self.assertEqual(p.api('/command', t, transfer, nonce)['id'], receipt['id'])
        balances = {r['wallet']: r['free'] for r in p.api('/me', t)['wallets'] if r['asset'] == 'USDT'}
        self.assertEqual((balances['funding'], balances['spot']), ('5', '2'))
        f.cli('audit-wallets')

    def test_revocation_survives_restart_and_allows_customer_device_recovery(self):
        self.use_verified_record()
        p, f = self.phone, self.f
        f.stop()
        with closing(sqlite3.connect(f.db)) as db, db:
            db.execute('UPDATE android_attestation_status_cache SET body=?', ('{"entries":{"000AbC":{"status":"SUSPENDED"}}}',))
            last_mail = db.execute('SELECT created FROM email_challenges WHERE id=?', (self.last_device_challenge,)).fetchone()[0]
        f.start()
        self.assertEqual(p.api('/auth/security', self.token)['androidHardware']['state'], 'revoked')
        self.assertEqual(p.api('/command', self.token, {}, uuid.uuid4().hex, want=403)['code'], 'ANDROID_HARDWARE_RECHECK')
        new = SignedClient(f)
        self.assertEqual(new.api('/login', data=self.credentials)['step'], 'verify_device')
        time.sleep(max(0, last_mail + 46 - time.time()))
        token = new.api('/login', data={**self.credentials, **new.email('device', self.credentials)})['token']
        self.assertEqual(new.api('/auth/session', token)['owner'], self.uid)
        p.api('/auth/session', self.token, want=401)
        f.cli('audit-device-activity')
