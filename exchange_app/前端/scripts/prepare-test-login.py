"""Prepare one ordinary customer through the local exchange's email registration flow."""
import argparse
import fcntl
import json
import os
from pathlib import Path
import re
import secrets
import sys
import tempfile
from urllib.error import HTTPError, URLError
from urllib.request import ProxyHandler, Request, build_opener
from uuid import UUID

frontend = Path(__file__).resolve().parents[1]
private_dir = frontend.parent / '后端' / 'var'
fixtures = private_dir / 'login-fixtures.local.json'


def save(records):
    with tempfile.NamedTemporaryFile(mode='w', dir=private_dir, delete=False) as tmp:
        json.dump(records, tmp, indent=2)
        tmp.flush()
        os.fsync(tmp.fileno())
    os.replace(tmp.name, fixtures)


def prepare(port, mailbox):
    origin = f'http://127.0.0.1:{port}/api'
    opener = build_opener(ProxyHandler({}))
    headers = {'Content-Type': 'application/json'}

    def api(path, body=None, token=None):
        data = None if body is None else json.dumps(body).encode()
        auth = {'Authorization': 'Bearer ' + token} if token else {}
        with opener.open(Request(origin + path, data=data, headers=headers | auth), timeout=10) as response:
            return json.load(response)

    health = api('/health')
    scope = health.get('testLoginScope', '')
    if (health.get('service') != 'exchange' or not re.fullmatch('[0-9a-f]{64}', scope)
            or api('/auth/mail').get('delivery') != 'local-mailbox'):
        raise ValueError('请先启动使用开发信箱的本地交易所调试服务')
    sandbox = health['mode'] == 'c2c-sandbox'
    directory = 'c2c-sandbox' if sandbox else ''
    if sandbox and port == 9392 and health.get('perpetualSource') == 'bitget-usdt-futures':
        directory = 'perp-sandbox'
    if sandbox and port == 9393 and health.get('perpetualSource') == 'bitget-mexc-usdt-v1':
        directory = 'dual-sandbox'
    mailbox = mailbox or (private_dir / directory / '开发信箱')
    headers['X-Device-Key'] = api('/auth/device-key', {})['key']

    private_dir.mkdir(parents=True, exist_ok=True)
    with (private_dir / 'login-fixtures.lock').open('a') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        records = json.loads(fixtures.read_text()) if fixtures.exists() else {}
        record = records.get(scope)
        if record:
            if not re.fullmatch(r'app-test-[0-9a-f]{16}@example\.test', record['email']):
                raise ValueError('本机配置中的账号不是专用测试顾客')
            try:
                step = api('/login', {'email': record['email'], 'password': record['password']})
            except HTTPError as e:
                if e.code != 401:
                    raise
                # If its password was changed, prepare a new fixture without resetting the old one.
                if record['ready']:
                    record = None
            else:
                if step.get('step') != 'verify_device':
                    raise ValueError('测试账户没有返回预期的新设备验证')
                if not record['ready']:
                    record['ready'] = True
                    save(records)
                print(f'端口 {port} 的测试顾客已就绪')
                return
        if record is None:
            record = {'email': 'app-test-' + secrets.token_hex(8) + '@example.test',
                      'password': secrets.token_urlsafe(24), 'ready': False}
            records[scope] = record
            save(records)
        email = record['email']
        challenge = api('/auth/challenge', {'purpose': 'register', 'email': email})
        cid = str(UUID(challenge['challenge']))
        message = (mailbox / (cid + '.eml')).read_text()
        code = re.search(r'验证码 (\d{8})', message)
        if not code or ('To: ' + email + '\n') not in message:
            raise ValueError('开发信箱中的注册邮件与测试账号不符')
        account = api('/register', {'email': email, 'password': record['password'], 'nick': '测试顾客',
                                    'deviceLabel': '本机测试账号初始化', 'challenge': cid, 'code': code[1]})
        api('/logout', {}, token=account['token'])
        record['ready'] = True
        save(records)
        print(f'端口 {port} 的测试顾客已注册，初始化会话已退出')


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description='准备本机登录页的测试顾客')
    parser.add_argument('--port', type=int, default=json.loads((frontend / 'config/debug-server.json').read_text())['port'])
    parser.add_argument('--mailbox', type=Path, help='此调试账本的开发信箱目录')
    args = parser.parse_args()
    try:
        prepare(args.port, args.mailbox)
    except HTTPError as exc:
        sys.exit(f'本地交易所返回 HTTP {exc.code}，请检查服务状态和测试顾客状态后重试')
    except (URLError, OSError, ValueError, KeyError) as exc:
        sys.exit(f'测试顾客未就绪。{exc}')
