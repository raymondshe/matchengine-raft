"""Run the customer app and its UTS plugin on a fresh iOS simulator against an isolated Rust ledger."""
import argparse
import base64
import json
import os
import queue
import re
import secrets
import shutil
import sqlite3
import subprocess
import tempfile
import threading
import time
import uuid
from contextlib import ExitStack, closing, suppress
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlsplit

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
os.environ.setdefault('EXCHANGE_TEST_SERVER', str(HERE.parent / 'target/release/exchange-server'))
from fixture import Instance
from test_c2c_payees import ROOT as PAYEES, change, save
from test_platform import PlatformCase

CLI = os.environ.get('HBUILDER_CLI', '/Applications/HBuilderX.app/Contents/MacOS/cli')
BUNDLE = 'io.dcloud.HBuilder'


def sim(*args):
    return subprocess.check_output(['xcrun', 'simctl', *args], text=True).strip()


class Scenario:
    def __init__(self, f):
        self.f = f
        case = PlatformCase()
        case.f = f
        self.old, self.uid, self.account = case.user('ios-device')
        case.credit(self.old, 12)
        maker, _, _ = case.user('ios-iceberg-maker')
        case.credit(maker, 1, native=True)
        case.move(maker, 'spot', 1, 'ETH')
        case.order(maker, 'sell', '.003', 1990)
        method = save(f, self.old, change('wechat', fields={'qr': 'wxp://AppleDeviceQA'}))
        self.picture = base64.b64decode(f.api(PAYEES + '/' + method['id'] + '/qr', self.old)['base64'], validate=True)
        self.mail_identity = None
        self.phase = 'seed'
        self.results = queue.Queue()

    def mail(self, value):
        challenge = str(uuid.UUID(value['challenge']))
        with closing(sqlite3.connect(self.f.db)) as db:
            assert db.execute('SELECT email FROM email_challenges WHERE id=?', (challenge,)).fetchone() == (self.account['email'],)
        letter = (self.f.path / 'mailbox' / (challenge + '.eml')).read_text()
        from mail_code_fixture import has_marker, letter as local_message
        has_marker(local_message(self.f,challenge),self.mail_identity)
        return {'challenge': challenge, 'code': re.search(r'验证码 (\d{8})', letter)[1]}

    def respond(self, path, body):
        if path == '/stage':
            values = dict(phase=self.phase, uid=self.uid, nonce='ios-' + self.uid, account=self.account)
            if self.phase == 'seed':
                values.update(oldSession=self.old, oldInstallation=self.f.device)
            return values
        if path == '/mail':
            return self.mail(body)
        if path == '/result':
            self.results.put(body)
        elif path == '/mail-code-applied':
            with closing(sqlite3.connect(self.f.db)) as db:
                assert db.execute('SELECT revision FROM mail_code_changes WHERE uid=? AND operation=?',
                                  (self.uid,body['operation'])).fetchone()==(1,)
            self.mail_identity='Ios_7Q'
        elif path == '/ledger':
            self.f.api('/auth/session', self.old, want=401)
            with closing(sqlite3.connect(self.f.db)) as db:
                rows = db.execute('SELECT wallet,free_delta,held_delta,free_after FROM movements WHERE ref=? AND uid=? AND asset=? ORDER BY seq',
                                  (body['journal'], self.uid, 'USDT')).fetchall()
                assert rows == [('funding', -250000000, 0, 950000000), ('spot', 250000000, 0, 250000000)], rows
            self.f.cli('audit-wallets')
        elif path == '/iceberg':
            with closing(sqlite3.connect(self.f.db)) as db:
                assert db.execute("SELECT quantity,remaining,reserve,iceberg_qty,state FROM orders WHERE uid=? AND id=?",
                                  (self.uid,body['order'])).fetchone()==(560000,260000,0,280000,'cancelled')
                assert db.execute("SELECT quantity FROM fills WHERE buy=? ORDER BY seq",(body['order'],)).fetchall()==[(280000,),(20000,)]
                assert db.execute("SELECT free,held FROM wallets WHERE uid=? AND wallet='spot' AND asset='USDT'",(self.uid,)).fetchone()==(553000000,0)
            self.f.cli('audit-wallets')
            print('iOS simulator: signed iceberg, two fills, one replenishment and cancellation reconciled',flush=True)
        elif path == '/photo':
            with closing(sqlite3.connect(self.f.db)) as db:
                assert db.execute('SELECT COUNT(*) FROM support_photos WHERE ticket=? AND seq=? AND sender=?',
                                  (body['ticket'], body['id'], self.uid)).fetchone() == (1,)
            self.f.cli('audit-support')
            print('iOS simulator: signed image, personal transfer ticket, preview, readback and receipt verified',flush=True)
        elif path == '/masked':
            with closing(sqlite3.connect(self.f.db)) as db:
                rows=db.execute('SELECT original_hash FROM support_photos WHERE ticket=? AND sender=? ORDER BY seq',
                                (body['ticket'], self.uid)).fetchall()
                assert len(rows)==2 and rows[0]!=rows[1] and rows[1][0]==body['hash']
            self.f.cli('audit-support')
            print('iOS simulator: redacted photo digest matched the signed upload',flush=True)
        elif path == '/switch':
            assert self.f.api('/login', data=self.account)['step'] == 'verify_device'
            while True:
                challenge = self.f.api('/auth/challenge', data={**self.account, 'purpose': 'device'}, want=(200, 429))
                if 'challenge' in challenge:
                    break
                assert challenge['code'] == 'AUTH_RETRY_LATER' and 0 < challenge['retryAfterMs'] < 90000
                time.sleep(challenge['retryAfterMs'] / 1000 + .1)
            self.f.api('/login', data={**self.account, **self.mail(challenge)})
        else:
            raise ValueError('unknown test route')
        return {'ok': True}

    def await_result(self, phase):
        result = self.results.get(timeout=240)
        assert result.get('phase') == phase and result.get('passed') is True, result
        print('iOS simulator:', phase, flush=True)
        return result.get('publicKey')


def local_control(stack, scenario):
    prefix = '/' + secrets.token_hex(32)

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def send(self, data, kind):
            self.send_response(200)
            self.send_header('Content-Type', kind)
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            if self.path == prefix + '/qr.png':
                self.send(scenario.picture, 'image/png')
            else:
                self.send_error(404)

        def do_POST(self):
            if not self.path.startswith(prefix + '/'):
                return self.send_error(404)
            try:
                body = json.loads(self.rfile.read(int(self.headers.get('Content-Length', 0))) or '{}')
                self.send(json.dumps(scenario.respond(self.path[len(prefix):], body)).encode(), 'application/json')
            except Exception as error:
                scenario.results.put(dict(phase=scenario.phase, passed=False, error=str(error)))
                self.send_error(400)

    server = ThreadingHTTPServer(('127.0.0.1', 0), Handler)
    stack.callback(server.server_close)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    stack.callback(server.shutdown)
    return f'http://127.0.0.1:{server.server_port}{prefix}'


def stage_app(parent, api, control):
    project = parent / ('ExchangeIosVerify' + secrets.token_hex(4))
    shutil.copytree(ROOT / '前端', project, ignore=shutil.ignore_patterns(
        'node_modules', 'dist', 'unpackage', 'artifacts', '.DS_Store', '.hbuilderx', '.env*', 'tests'))
    (project / 'node_modules').symlink_to(ROOT / '前端/node_modules', target_is_directory=True)
    (parent / 'shared').symlink_to(ROOT / 'shared', target_is_directory=True)
    (project / 'config/debug-server.json').write_text(json.dumps({'host': '127.0.0.1', 'port': urlsplit(api).port}))
    version = json.loads((project / 'package.json').read_text())['dependencies']['vue-i18n']
    flow = (HERE / 'ios_device_flow.js').read_text().replace('__TEST_ORIGIN__', control)
    (project / 'ios-flow.js').write_text(flow.replace('__TEST_I18N_VERSION__', version))
    entry = project / 'App.vue'
    source = entry.read_text()
    assert source.count('export default {') == 1
    entry.write_text(source.replace('export default {', "import { run } from './ios-flow.js'\nexport default {\n  onLaunch() { setTimeout(run, 800) },"))
    from ios_photo_fixture import install
    install(project)
    return project


def new_simulator(stack, requested):
    runtimes = [r for r in json.loads(sim('list', '-j', 'runtimes'))['runtimes']
                if r['isAvailable'] and r['name'].startswith('iOS ') and (not requested or r['identifier'] == requested)]
    if not runtimes:
        raise RuntimeError('No matching iOS simulator runtime installed in Xcode')
    runtime = next((r for r in runtimes if r['version'] == '17.4'), runtimes[-1])
    phone = next(d for d in runtime['supportedDeviceTypes'] if d.get('productFamily') == 'iPhone')
    unit = sim('create', 'Exchange Device QA ' + uuid.uuid4().hex[:8], phone['identifier'], runtime['identifier'])
    stack.callback(sim, 'delete', unit)
    sim('boot', unit)
    sim('bootstatus', unit, '-b')
    return unit


def open_project(project, log):
    # HBuilderX may register the canonical /private/var path without acknowledging
    # a CLI import made through the /var alias. Inspect the IDE's actual project list.
    def listed():
        result = subprocess.run([CLI,'project','list'],capture_output=True,text=True,timeout=8,check=True)
        return re.search(r'^\s*\d+\s*-\s*'+re.escape(project.name)+r'\(',result.stdout,re.M) is not None
    try:
        subprocess.run([CLI,'project','open','--path',project],check=True,timeout=15,stdout=log,stderr=log)
    except subprocess.TimeoutExpired:
        if not listed():
            bundle = next((p for p in Path(CLI).resolve().parents if p.suffix=='.app'),None)
            if bundle is None:
                raise
            subprocess.run(['open','-g','-a',bundle,project],check=True,timeout=10,stdout=log,stderr=log)
    deadline=time.monotonic()+25
    while not listed():
        if time.monotonic()>=deadline:
            raise RuntimeError('HBuilderX did not register the disposable iOS project')
        time.sleep(.4)


def run(runtime):
    with ExitStack() as stack:
        work = Path(stack.enter_context(tempfile.TemporaryDirectory(prefix='exchange-ios-device-'))).resolve()
        unit = new_simulator(stack, runtime)
        f = stack.enter_context(Instance(legacy_lan=True))
        scenario = Scenario(f)
        f.stop()
        f.legacy_lan = False
        f.start()
        assert f.api('/health')['deviceSignatureRequired']
        project = stage_app(work, f.base, local_control(stack, scenario))
        log = stack.enter_context((work / 'hbuilder.log').open('w+'))
        open_project(project,log)
        stack.callback(subprocess.run, [CLI, 'project', 'close', '--path', project], stdout=log, timeout=15)

        def launch():
            # HBuilderX maintains its own device list. Refresh it after creating a
            # simulator so that the explicit UDID is selectable on the first run.
            deadline = time.monotonic() + 30
            while unit not in subprocess.check_output([CLI, 'devices', 'list', '--platform', 'ios-simulator'], text=True):
                if time.monotonic() >= deadline:
                    raise RuntimeError('HBuilderX did not discover the new simulator')
                time.sleep(.5)
            proc = subprocess.Popen([CLI, 'launch', 'app-ios', '--iosTarget', 'simulator',
                                     '--deviceId', unit, '--project', project.name, '--playground', 'standard'], stdout=log, stderr=log)
            print('iOS simulator: requested standard runtime for the isolated project', flush=True)
            def stop():
                if proc.poll() is None:
                    proc.terminate()
                    try:
                        proc.wait(timeout=8)
                    except subprocess.TimeoutExpired:
                        proc.kill()
                        proc.wait()
            stack.callback(stop)

        try:
            launch()
            scenario.await_result('seed')
            keys = []
            for phase in ('upgrade', 'restore', 'signed-out', 'reinstall'):
                scenario.phase = phase
                sim('terminate', unit, BUNDLE)
                if phase == 'reinstall':
                    sim('uninstall', unit, BUNDLE)
                    launch()
                else:
                    sim('launch', unit, BUNDLE)
                keys.append(scenario.await_result(phase))
            assert keys[0] and keys[0] == keys[1] == keys[2] and keys[3] and keys[3] != keys[0]
        except BaseException:
            log.flush()
            with suppress(OSError):
                print((work / 'hbuilder.log').read_text()[-2200:])
            raise


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--runtime', help='CoreSimulator runtime identifier')
    run(parser.parse_args().runtime)
