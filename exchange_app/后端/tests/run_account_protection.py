"""Stop a funded merchant from another installation, reconcile escrow, then restore on a private EVM fixture."""
from contextlib import ExitStack, closing
import json
import secrets
import sqlite3
import uuid

from run_insurance_settlements import FundedExchange
from run_trade_commissions import spot_traders


def prepare(e):
    client, owner, credentials, counter, _ = spot_traders(e)
    f, case = e.f, e.case
    case.move(client,'funding',250,source='spot')
    case.order(client,'buy','.1',1900)
    f.cmd(client,'merchant_apply')
    f.cmd(e.admin,'merchant_review',target=owner,decision='approved',required='50',reason='已核对联调保证金')
    f.cmd(client,'merchant_pledge',quantity='50')
    ad=f.cmd(client,'ad',side='sell',price='7.1',quantity='50',minimum='1',maximum='20',method='转账',payment='隔离联调收款说明')['id']
    order=f.cmd(counter,'p2p_order',ad=ad,quantity='10')['id']
    f.cmd(counter,'p2p_step',id=order,step='paid')
    return client,owner,credentials,counter,order


def check(e,owner,escrow):
    with closing(sqlite3.connect(e.f.db)) as db:
        assert db.execute("SELECT free,held FROM wallets WHERE uid=? AND wallet='spot' AND asset='USDT'",(owner,)).fetchone()==(750*10**8,0)
        assert db.execute("SELECT free,held FROM wallets WHERE uid=? AND wallet='funding' AND asset='USDT'",(owner,)).fetchone()==(190*10**8,10*10**8)
        assert db.execute("SELECT held FROM wallets WHERE uid=? AND wallet='merchant_bond' AND asset='USDT'",(owner,)).fetchone()==(50*10**8,)
        assert db.execute("SELECT state FROM p2p_orders WHERE id=?",(escrow,)).fetchone()==('disputed',)
        assert db.execute("SELECT COUNT(*) FROM account_protection_funds WHERE escrow=?",(escrow,)).fetchone()==(1,)
    e.f.cli('audit-c2c')
    e.f.cli('audit-account-protection')
    e.case.tearDown()


def advance_fixture_clock(f,owner):
    # Age the matching records only in the disposable test database. Production
    # uses its own clock and has no configuration switch to shorten these waits.
    with closing(sqlite3.connect(f.db)) as db,db:
        t=db.execute('SELECT disabled_ms FROM account_protection_cases WHERE uid=? AND restored_ms IS NULL',(owner,)).fetchone()[0]
        db.execute("UPDATE account_protection_cases SET disabled_ms=? WHERE uid=? AND disabled_ms=?",(t-7200001,owner,t))
        db.execute("UPDATE device_audit SET at_ms=? WHERE uid=? AND at_ms=? AND action='disable'",(t-7200001,owner,t))


def expire_fixture_hold(f,owner):
    with closing(sqlite3.connect(f.db)) as db,db:
        case,disabled,restored=db.execute('SELECT seq,disabled_ms,restored_ms FROM account_protection_cases WHERE uid=? ORDER BY seq DESC LIMIT 1',(owner,)).fetchone()
        assert restored is not None
        delta=172800001
        db.execute('UPDATE account_protection_cases SET disabled_ms=?,restored_ms=? WHERE seq=?',(disabled-delta,restored-delta,case))
        for action,t in [('disable',disabled),('restore',restored)]:
            db.execute('UPDATE device_audit SET at_ms=? WHERE uid=? AND action=? AND at_ms=?',(t-delta,owner,action,t))


def main():
    with ExitStack() as stack:
        e=FundedExchange(stack)
        f=e.f
        old,owner,creds,counter,escrow=prepare(e)
        device=secrets.token_hex(32)
        command=lambda data: f.api('/auth/protection',data=data,device=device)
        form={'purpose':'disable','email':creds['email'],**f.email_proof('disable',creds,device)}
        r=command(form)
        assert (r['impact']['orders'],r['impact']['ads'],r['impact']['escrows'])==(1,1,1)
        f.api('/me',old,want=401);check(e,owner,escrow)
        new=uuid.uuid4().hex
        unlock={'purpose':'restore','email':creds['email'],'password':new,**f.email_proof('restore',creds,device)}
        assert '2 小时' in f.api('/auth/protection',data=unlock,device=device,want=422)['error']
        advance_fixture_clock(f,owner);result=command(unlock)
        f.stop();f.start()
        assert f.api('/auth/protection/receipt',data=unlock,device=device)==result
        fresh=f.api('/login',data={**creds,'password':new},device=device)['token']
        doc=f.api('/auth/security',fresh,device=device)
        assert doc['lastProtection']==result and doc['restorationHoldUntil']>0
        entry=f.api('/auth/protection/funds?case='+r['id'],fresh,device=device)['items'][0]
        assert (entry['id'],entry['amount'],entry['state'])==(escrow,'10','disputed')
        f.api('/command',fresh,{'kind':'p2p_order','ad':'closed','quantity':'1'},uuid.uuid4().hex,422,device)
        check(e,owner,escrow)
        print(json.dumps(dict(confirmedETH=1,confirmedUSDT=1000,escrowUSDT=10,bondUSDT=50,
                 returnedOpenOrderUSDT=190,recoveryDelayHours=2,outboundHoldHours=48,mismatches=0)))


def verify_chain_withdrawals():
    from fixture import Instance
    from run_evm_withdrawals import PayoutLab
    from test_platform import PlatformCase
    import re
    with Instance() as f:
        lab=PayoutLab(f)
        case=PlatformCase();case.f=f
        try:
            node=lab.eth
            admin=f.api('/login',data=f.staff['平台管理员'])['token']
            def reserve(asset,amount,fee):
                token,uid,creds=case.user('protected-payout-'+asset)
                receive='0x'+uuid.uuid4().hex+'aa'*4
                f.cli('add-address','ERC20',receive)
                assert f.cmd(token,'address',network='ERC20')['address']==receive
                tx=node.send_asset(asset,receive,80 if asset=='USDT' else 1)
                node.finalize()
                f.verify(token,'ERC20',tx)
                dest={'network':'ERC20','asset':asset,'amount':amount,'fee':fee,'address':node.dest}
                asked=f.api('/withdrawals/challenge',token,dest,uuid.uuid4().hex)
                letter=(f.path/'mailbox'/(asked['challenge']+'.eml')).read_text()
                proof={'challenge':asked['challenge'],'code':re.search(r'验证码 (\d{8})',letter).group(1)}
                path='/withdrawals/'+asked['item']['id']
                assert f.api(path+'/confirm',token,proof)['state']=='review'
                return token,uid,creds,path
            def disable(t,uid,creds,path):
                device=secrets.token_hex(32)
                form=dict(email=creds['email'],purpose='disable',**f.email_proof('disable',creds,device))
                result=f.api('/auth/protection',data=form,device=device)
                f.api(path,t,want=401)
                return result['impact']
            pending=reserve('USDT','12.345678','0.5')
            issued=reserve('ETH','0.125','0.001')
            path=issued[-1]
            package=f.api(path+'/prepare',admin,{'action':'approve','revision':0})
            signed=lab.sign(package,http=False)
            before=node.received('ETH')
            # The user previously authorised this payment and an independent signer
            # already issued the signature. Finality arrives after the account stops.
            f.api(path+'/signed',admin,signed)
            case.wait_for(lambda:node.call('eth_getTransactionByHash',signed['txHash']),20)
            returned=disable(*pending)
            flight=disable(*issued)
            assert returned['returned']==[{'asset':'USDT','amount':'12.845678'}] and flight['withdrawalsInFlight']==1
            lab.mine_payout('ETH',signed['txHash'])
            case.wait_for(lambda:f.api(path,admin)['item']['state']=='done',20)
            assert node.received('ETH')-before==125000000000000000
            assert f.api(pending[-1],admin)['item']['state']=='cancelled'
            with closing(sqlite3.connect(f.db)) as db:
                for uid,asset,expected in ((pending[1],'USDT',80*10**8),(issued[1],'ETH',87400000)):
                    assert db.execute("SELECT free FROM wallets WHERE uid=? AND wallet='funding' AND asset=?",(uid,asset)).fetchone()==(expected,)
            f.cli('audit-account-protection');f.cli('audit-withdrawals');case.tearDown()
            print(json.dumps(dict(releasedPendingUSDT='12.845678',finalizedRecipientETH='0.125',doubleRefunds=0)))
        finally:
            f.stop();lab.close()

if __name__=='__main__':
    main()
    verify_chain_withdrawals()
