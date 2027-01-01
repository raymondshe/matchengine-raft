"""Upgrade funded accounts with existing support cases, then restore their private CSVs and queued work."""
import argparse
import os
import sqlite3
import uuid
from contextlib import closing
from pathlib import Path


def run(previous,current):
    os.environ['EXCHANGE_TEST_SERVER']=str(current)
    import fixture
    from test_platform import PlatformCase
    from run_ledger_recovery import handoff,keys,wait_for
    from statement_fixture import read_statement
    try:
        fixture.BIN=previous
        with fixture.Instance() as f:
            c=PlatformCase();c.f=f
            user,uid,_=c.user('upgrade-statement')
            c.credit(user,125)
            transfer=c.move(user,'spot',25)['id']
            old=f.cmd(user,'ticket',receipt={'type':'transfer','id':transfer},body='请核对升级前划转')['id']
            first=f.api('/tickets/'+old+'/messages',user)['caseReceipt']
            wallets=c.me(user)['wallets']
            with closing(sqlite3.connect(f.db)) as db:
                scope=db.execute("SELECT rowid,ticket,owner,kind,reference,open,snapshot FROM support_cases WHERE ticket=?",(old,)).fetchone()
                assert not db.execute("SELECT 1 FROM sqlite_schema WHERE name='account_statements'").fetchone()
            f.stop();fixture.BIN=current;f.start()
            assert f.api('/auth/session',user)['owner']==uid and c.me(user)['wallets']==wallets
            assert f.api('/tickets/'+old+'/messages',user)['caseReceipt']==first
            with closing(sqlite3.connect(f.db)) as db:
                assert db.execute("SELECT rowid,ticket,owner,kind,reference,open,snapshot FROM support_cases WHERE ticket=?",(old,)).fetchone()==scope
            day=f.api('/statements',user)['today']
            form=dict(kind='ledger',startDate=day,endDate=day)
            key=uuid.uuid4().hex
            ready=f.api('/statements',user,form,key)['item']['id']
            wait_for(lambda:f.api('/statements',user)['items'][0]['state']=='ready')
            rows=read_statement(f,user,ready)
            assert len(rows)==3 and all(r['账户UID']==uid for r in rows)
            case=f.cmd(user,'ticket',receipt={'type':'statement','id':ready},body='核对导出记录')['id']
            with closing(sqlite3.connect(f.db)) as db,db:
                db.execute("CREATE TRIGGER recovery_hold_statement AFTER INSERT ON account_statements BEGIN UPDATE account_statements SET next_ms=next_ms+600000 WHERE seq=NEW.seq; END")
            queued=f.api('/statements',user,{**form,'account':'spot'},uuid.uuid4().hex)['item']['id']
            private,recipient,pin=keys(f)
            f.stop()
            with closing(sqlite3.connect(f.db)) as db,db:
                db.execute('DROP TRIGGER recovery_hold_statement')
                db.execute("UPDATE account_statements SET next_ms=0 WHERE id=?",(queued,))
            handoff(f,private,recipient,pin)
            assert f.api('/statements',user,form,key)['item']['id']==ready
            assert read_statement(f,user,ready)==rows
            wait_for(lambda:all(r['state']=='ready' for r in f.api('/statements',user)['items']))
            filtered=read_statement(f,user,queued)
            assert len(filtered)==1 and filtered[0]['业务编号']==transfer
            assert c.me(user)['wallets']==wallets
            assert f.api('/tickets/'+case+'/messages',user)['caseReceipt']['current']['statement']['rows']=='3'
            f.cli('audit-support');f.cli('audit-wallets')
            print('Earlier signed account, transfer and support snapshot preserved. Encrypted restore delivered the original statement and finished queued work with the same funds.',flush=True)
    finally:
        fixture.BIN=current

if __name__=='__main__':
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('previous',type=Path);p.add_argument('current',type=Path);args=p.parse_args()
    run(args.previous.resolve(strict=True),args.current.resolve(strict=True))
