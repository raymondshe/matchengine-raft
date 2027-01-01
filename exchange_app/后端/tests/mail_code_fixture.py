"""Read only this disposable ledger's local delivery and verify its first body line."""
import re
import uuid
from email import policy
from email.parser import BytesParser

BASE = '/auth/mail-code'

def letter(f, message_id):
    return BytesParser(policy=policy.default).parsebytes((f.path/'mailbox'/(message_id+'.eml')).read_bytes())

def has_marker(message, expected):
    first = message.get_content().splitlines()[0]
    if expected is None:
        assert not first.startswith('交易所 Pro · 邮件防钓鱼码 ')
    else:
        assert first == '交易所 Pro · 邮件防钓鱼码 ' + expected

def request_change(f, token, revision, value, old=None):
    operation=uuid.uuid4().hex
    terms={'revision':revision,'newCode':value}
    r=f.api(BASE+'/challenge',token,terms,operation)
    message=letter(f,r['challenge'])
    has_marker(message,old)
    assert operation in message.get_content() and value not in message.get_content()
    return operation,{'terms':terms,'challenge':r['challenge'],'code':re.search(r'验证码 (\d{8})',message.get_content())[1]}

def set_marker(f, token, value, revision=0, old=None):
    op,proof=request_change(f,token,revision,value,old)
    r=f.api(BASE+'/confirm',token,proof,op)
    assert r['operation']==op and r['mailCode']['revision']==revision+1
    return r
