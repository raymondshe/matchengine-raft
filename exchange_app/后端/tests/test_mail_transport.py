"""Exercise account security through an isolated TLS SMTP receiver."""
from email import policy
from email.parser import BytesParser
import re
import secrets
import shutil
import socketserver
import ssl
import subprocess
import threading
import unittest
import uuid

from fixture import Instance


class Relay(socketserver.BaseRequestHandler):
    def handle(self):
        relay = self.server
        sock = self.request
        reader = None
        try:
            if relay.mode == 'implicit':
                sock = relay.context.wrap_socket(sock, server_side=True)
            reader = sock.makefile('rb')
            sock.sendall(b'220 localhost ESMTP\r\n')
            while line := reader.readline(8192):
                verb = line.split(maxsplit=1)[0].upper()
                if verb == b'EHLO':
                    features = b'250-localhost\r\n'
                    if getattr(relay,'smtp_utf8',False):features += b'250-SMTPUTF8\r\n'
                    if relay.mode == 'starttls' and not isinstance(sock, ssl.SSLSocket):
                        features += b'250-STARTTLS\r\n'
                    sock.sendall(features+b'250 8BITMIME\r\n')
                elif verb == b'STARTTLS' and relay.mode == 'starttls':
                    sock.sendall(b'220 Begin TLS\r\n')
                    reader.close()
                    sock = relay.context.wrap_socket(sock, server_side=True)
                    reader = sock.makefile('rb')
                elif verb == b'MAIL' and getattr(relay,'temporarily_unavailable',False):
                    sock.sendall(b'451 temporary test relay outage\r\n')
                elif verb in (b'MAIL', b'RCPT'):
                    sock.sendall(b'250 accepted\r\n')
                elif verb == b'DATA':
                    self.server.received_plaintext |= not isinstance(sock, ssl.SSLSocket)
                    sock.sendall(b'354 End with dot\r\n')
                    data = bytearray()
                    while line := reader.readline(8192):
                        if line == b'.\r\n':
                            break
                        data.extend(line[1:] if line.startswith(b'..') else line)
                    relay.messages.append(bytes(data))
                    sock.sendall(b'250 queued\r\n')
                elif verb == b'QUIT':
                    sock.sendall(b'221 closing\r\n')
                    return
                else:
                    sock.sendall(b'502 unavailable\r\n')
        except (ssl.SSLError, ConnectionError):
            pass
        finally:
            if reader:
                reader.close()
            if sock is not self.request:
                sock.close()


def certificate(folder):
    exe = shutil.which('openssl')
    def run(*args):
        subprocess.run([exe, *args], cwd=folder, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    run('req','-new','-x509','-newkey','rsa:2048','-nodes','-keyout','root.key','-out','root.crt',
        '-days','2','-subj','/CN=Exchange Integration CA','-addext','basicConstraints=critical,CA:TRUE')
    run('req','-new','-newkey','rsa:2048','-nodes','-keyout','leaf.key','-out','leaf.csr','-subj','/CN=localhost')
    (folder/'server.ext').write_text('subjectAltName=DNS:localhost\nbasicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\n')
    run('x509','-req','-in','leaf.csr','-CA','root.crt','-CAkey','root.key','-CAcreateserial','-days','2',
        '-extfile','server.ext','-out','leaf.crt')
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(folder/'leaf.crt',folder/'leaf.key')
    return ctx


@unittest.skipUnless(shutil.which('openssl'),'SMTP integration uses openssl for disposable local certificates')
class MailTransport(unittest.TestCase):
    def challenge_letter(self,messages,challenge):
        received=[BytesParser(policy=policy.default).parsebytes(raw) for raw in messages]
        selected=[m for m in received if str(m['Message-ID'])=='<'+challenge['challenge']+'@notify.exchange.invalid>']
        self.assertEqual(len(selected),1)
        return selected[0]

    def verify_account_protection(self, f, relay, email, password, token):
        from run_account_protection import advance_fixture_clock
        device = secrets.token_hex(32)
        uid = f.api('/me', token)['user']['id']

        def proof(purpose, wording, **fields):
            previous = len(relay.messages)
            request = f.api('/auth/challenge', device=device,
                            data={'email': email, 'purpose': purpose, **fields})
            self.assertNotIn('code', request)
            message = self.challenge_letter(relay.messages[previous:],request)
            self.assertEqual(str(message['To']), email)
            body = message.get_content()
            self.assertIn(wording, body)
            self.assertNotIn(password, body)
            return {'email': email, 'purpose': purpose, 'challenge': request['challenge'],
                    'code': re.search(r'验证码 (\d{8})', body).group(1)}

        stop = proof('disable', '紧急停用账户并撤回挂单', password=password)
        f.api('/auth/protection', data=stop, device=device)
        f.api('/me', token, want=401)
        contact = proof('protection_help', '进入账户停用专属客服会话')
        room = f.api('/auth/protection/help', device=device, data={**contact, 'body': '请核对紧急停用回执'})
        messages = f.api('/auth/protection/help/messages', device=device, help_access=room['access'])
        self.assertEqual([m['body'] for m in messages['items']], ['请核对紧急停用回执'])
        restore = {**proof('restore', '恢复已停用账户并重设密码'), 'password': uuid.uuid4().hex}
        f.api('/auth/protection', device=device, data=restore, want=422)
        advance_fixture_clock(f, uid)
        f.api('/auth/protection', device=device, data=restore)
        f.api('/auth/protection/help/messages', device=device, help_access=room['access'], want=403)
        fresh = f.api('/login', device=device, data={'email': email, 'password': restore['password']})['token']
        self.assertGreater(f.api('/auth/security', fresh, device=device)['restorationHoldUntil'], 0)

    def test_implicit_starttls_and_refused_unverified_relays(self):
        with Instance() as f:
            ctx = certificate(f.path)
            original = f.env.copy()
            with socketserver.ThreadingTCPServer(('127.0.0.1',0),Relay) as relay:
                relay.daemon_threads=True
                relay.context=ctx
                relay.received_plaintext=False
                relay.messages=[]
                threading.Thread(target=relay.serve_forever,daemon=True).start()
                try:
                    for mode,tls,trusted,success in [('implicit','implicit',True,True),('starttls','starttls',True,True),
                                                     ('implicit','implicit',False,False),('plain','starttls',True,False)]:
                        with self.subTest(mode=mode,tls=tls,trusted=trusted):
                            f.stop()
                            relay.mode=mode
                            f.env={**original,'EXCHANGE_SMTP_HOST':'localhost','EXCHANGE_SMTP_TLS':tls,
                                   'EXCHANGE_SMTP_PORT':str(relay.server_address[1]),'EXCHANGE_MAIL_FROM':'exchange@integration.test'}
                            if trusted:f.env['EXCHANGE_SMTP_CA_FILE']=str(f.path/'root.crt')
                            f.start()
                            creds={'email':uuid.uuid4().hex+'@customer.test','password':uuid.uuid4().hex}
                            self.assertEqual(f.api('/auth/mail')['delivery'],'smtp')
                            before=len(relay.messages)
                            challenge=f.api('/auth/challenge',data={**creds,'purpose':'register'},want=200 if success else 503)
                            if not success:
                                letters=[BytesParser(policy=policy.default).parsebytes(raw) for raw in relay.messages[before:]]
                                self.assertFalse(any(str(letter['To'])==creds['email'] for letter in letters))
                            self.assertFalse(relay.received_plaintext)
                            if success:
                                mail=self.challenge_letter(relay.messages[before:],challenge)
                                self.assertEqual(str(mail['To']),creds['email'])
                                proof=re.search(r'验证码 (\d{8})',mail.get_content())
                                self.assertIsNotNone(proof)
                                self.assertNotIn('code',challenge)
                                token=f.api('/register',data={**creds,'code':proof.group(1),'challenge':challenge['challenge']})['token']
                                self.assertEqual(f.api('/auth/security',token)['email'],creds['email'])
                                from mail_code_fixture import BASE,has_marker
                                marker='Smtp_4R'
                                operation=uuid.uuid4().hex
                                terms={'revision':0,'newCode':marker}
                                setup=f.api(BASE+'/challenge',token,terms,operation)
                                first=self.challenge_letter(relay.messages,setup)
                                has_marker(first,None)
                                self.assertNotIn(marker,first.get_content())
                                f.api(BASE+'/confirm',token,{'terms':terms,'challenge':setup['challenge'],
                                    'code':re.search(r'验证码 (\d{8})',first.get_content())[1]},operation)
                                change=f.api('/auth/challenge',token,{**creds,'purpose':'password'})
                                message=self.challenge_letter(relay.messages,change)
                                has_marker(message,marker)
                                self.assertEqual(str(message['To']),creds['email'])
                                self.assertIn('当前登录设备更换密码',message.get_content())
                                self.assertNotIn(creds['password'],message.get_content())
                                code=re.search(r'验证码 (\d{8})',message.get_content()).group(1)
                                new_password=uuid.uuid4().hex
                                self.assertTrue(f.api('/auth/password',token,{**creds,'newPassword':new_password,
                                    'code':code,'challenge':change['challenge']})['ok'])
                                f.api('/me',token,want=401)
                                fresh=f.api('/login',data={**creds,'password':new_password})['token']
                                self.assertGreater(f.api('/auth/security',fresh)['withdrawalCooldownUntil'],0)
                                self.verify_account_protection(f, relay, creds['email'], new_password, fresh)
                                self.assertFalse(relay.received_plaintext)
                finally:
                    relay.shutdown()
