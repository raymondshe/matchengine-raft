"""Old ledger with a live hold, signed backup, real settlement on private Anvil only."""
from contextlib import ExitStack, closing
from pathlib import Path
from unittest.mock import patch
import argparse
import os
import re
import sqlite3

def run(previous,current):
    os.environ['EXCHANGE_TEST_SERVER']=str(current)
    import fixture
    from run_evm_withdrawals import PayoutLab
    from run_spot_order_lists import buy_from_merchant, fund_from_chain
    from run_ledger_recovery import keys,handoff
    from test_outbound import apply,summary,ROOT,op,authorization,BASE,issue,policy
    from test_c2c_express import ExpressCase
    with ExitStack() as stack:
        with patch.object(fixture,'BIN',previous):
            case=ExpressCase()
            case.setUp()
            stack.callback(case.doCleanups)
            f=case.f
            lab=PayoutLab(f)
            stack.callback(lab.close)
            merchant,mid,_=case.user('old-shop')
            a,uid,_=case.user('old-payer')
            b,_,_=case.user('new-wallet')
            fund_from_chain(case,lab.eth,merchant,'USDT',1000)
            fund_from_chain(case,lab.eth,b,'USDT',100)
            buy_from_merchant(case,merchant,mid,a)
            q=f.cmd(merchant,'pay_request',asset='USDT',amount='5')
            k=op()
            f.api(BASE+'/confirm',a,authorization(f,a,q,k),k)
            def draft(t,amt='12',want=200):
                args=dict(network='ERC20',asset='USDT',amount=amt,fee='0.5',address=lab.eth.dest)
                r=f.api('/withdrawals/challenge',t,args,op(),want=want)
                if want==200:
                    text=(f.path/'mailbox'/(r['challenge']+'.eml')).read_text()
                    return '/withdrawals/'+r['item']['id'],dict(challenge=r['challenge'],code=re.search(r'验证码 (\d{8})',text)[1])
            path,proof=draft(a)
            f.api(path+'/confirm',a,proof)
            balances=case.me(a)['wallets']
            f.stop()
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT count(*) FROM sqlite_schema WHERE name='outbound_rules'").fetchone()==(0,)
        f.start()
        assert case.me(a)['wallets']==balances
        assert summary(f,merchant)['settled']=='300'
        assert all(r['legacy'] for r in f.api(ROOT+'/usage',a)['items'])
        apply(f,a,'17.5')
        s=summary(f,a)
        assert (s['held'],s['settled'],s['remaining'])==('12.5','5','0')
        apply(f,a,action='lock',days=1)
        approve=dict(action='approve',revision=0)
        f.api(path+'/prepare',case.admin,approve,want=422)
        f.api(path+'/decision',a,dict(action='cancel'))
        assert summary(f,a)['remaining']=='12.5'
        # The address and fee are covered at both the challenge and confirmation boundaries.
        apply(f,b,'13')
        draft(b,'13',want=422)
        path,proof=draft(b)
        original=apply(f,b,'12.5')
        f.api(path+'/confirm',b,proof)
        f.api(path+'/confirm',b,proof)
        assert summary(f,b)['remaining']=='0'
        assert summary(f,b)['held']=='12.5'
        q=f.cmd(merchant,'pay_request',asset='USDT',amount='0.00000001')
        f.api(BASE+'/challenge',b,q,op(),want=422)
        key=op()
        terms=policy(f,b,'none')
        mail=issue(f,b,terms,key)
        f.api(ROOT+'/resolve',b,terms,key)
        secure=keys(f)
        f.stop()
        handoff(f,*secure)
        assert f.api(ROOT,b)['items'][0]==original
        assert summary(f,b)['held']=='12.5'
        assert summary(f,a)['remaining']=='12.5'
        assert f.api(ROOT,a)['summary']['lockedUntil']>0
        f.api(ROOT+'/confirm',b,mail,key,want=409)
        before=lab.eth.received('USDT')
        signed=lab.sign(f.api(path+'/prepare',case.admin,approve),http=True)
        f.api(path+'/signed',case.admin,signed)
        lab.mine_payout('USDT',signed['txHash'])
        case.wait_for(lambda:f.api(path,b)['item']['state']=='done',20)
        assert lab.eth.received('USDT')-before==12000000
        s=summary(f,b)
        assert (s['held'],s['settled'],s['remaining'])==('0','12.5','0')
        assert case.wallet(b)==87.5
        report=f.api('/staff/ledger/audit',case.admin)
        assert (report['outboundRules'],report['outboundEvents'],report['mismatches'])==(4,11,0)
        for cmd in ['audit-wallets','audit-support','audit-c2c','audit-withdrawals']:
            f.cli(cmd)
        print('Private chain and signed restore OK. Legacy C2C 300, pay 5, cancellation 12.5, fresh payout 12 + fee 0.5. 4 rules and 11 entries, no differences.')

if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('previous',type=Path)
    parser.add_argument('current',type=Path)
    args=parser.parse_args()
    run(args.previous.resolve(strict=True),args.current.resolve(strict=True))
