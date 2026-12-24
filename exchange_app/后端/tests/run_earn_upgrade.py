"""Upgrade an actual previous server with an open support ticket, a payment and a live order."""
from pathlib import Path
import argparse
import os
from unittest.mock import patch

def run(previous,current):
    os.environ["EXCHANGE_TEST_SERVER"]=str(current)
    import fixture
    from test_c2c_express import ExpressCase
    from test_earn import terms, deposit
    from test_wallet_pay import authorization, BASE, op
    from test_position_leverage import plan, action
    from test_ledger_recovery import command
    case=ExpressCase()
    try:
        with patch.object(fixture,"BIN",previous):
            case.setUp()
            f=case.f
            buyer,_,_=case.user("earn-upgrade-buyer")
            seller,_,_=case.user("earn-upgrade-seller")
            for user in [buyer,seller,case.admin]:
                case.credit(user,200)
            for user in [buyer,seller]:
                case.move(user,"futures",100)
            config=dict(venue='perp',sym='SOL',leverage=10)
            case.order(buyer,'buy',1,100,**config)
            case.order(seller,'sell',1,100,**config)
            contract=f.api('/positions/risk?symbol=SOLUSDT',buyer)['selected']['id']
            order=case.order(buyer,'sell','.25',110,contract=contract,intent='close',**config)['id']
            leverage=f.cmd(buyer,"position_leverage",**action(plan(f,buyer,contract,5)))
            q=f.cmd(buyer,"pay_request",asset="USDT",amount="1.23")
            nonce=op()
            proof=authorization(f,seller,q,nonce)
            receipt=f.api(BASE+"/confirm",seller,proof,nonce)
            ticket=f.cmd(buyer,"ticket",receipt=dict(type="wallet_pay",id=receipt["id"]),body="升级前站内收款核对")["id"]
            path="/tickets/"+ticket+"/messages"
            snap=f.api(path,buyer)["caseReceipt"]
            wallets=case.me(buyer)["wallets"]
            f.stop()
        assert command(f,"audit-wallets")["mismatches"]==0
        f.start()
        assert f.api('/earn',buyer)['products']==[]
        assert f.api(path,buyer)["caseReceipt"]==snap
        assert case.me(buyer)["wallets"]==wallets
        assert f.api('/positions/leverage/history',buyer)['items']==[leverage]
        assert f.api(BASE+"/confirm",seller,proof,nonce)==receipt
        product=f.cmd(case.admin,"earn_publish",**terms())["product"]
        intent=deposit(product,"99.95")
        rid=op()
        entry=f.cmd(buyer,"earn_subscribe",**intent,nonce=rid)
        new=f.cmd(buyer,"ticket",receipt=dict(type="earn",id=entry["id"]),body="核对活期申购")["id"]
        f.stop()
        f.start()
        assert f.cmd(buyer,"earn_subscribe",**intent,nonce=rid)==entry
        assert f.api(path,buyer)["caseReceipt"]==snap
        assert f.api('/tickets/'+new+'/messages',buyer)['caseReceipt']['current']['amount']=='99.95'
        assert next(r for r in case.me(buyer)['orders'] if r['id']==order)['state']=='open'
        assert f.api('/positions/risk?symbol=SOLUSDT',buyer)['selected']['pendingClose']=='0.25'
        assert f.cmd(buyer,'earn_redeem',product=product,amount='99.95',account='funding')['principalAfter']=='0'
        assert case.me(buyer)['user']['id']==entry['owner']
        assert command(f,'audit-wallets')["earnEvents"]==3
        for check in ['audit-support','audit-wallets','audit-perp-closes','audit-trade-fees']:
            f.cli(check)
        print('Pre-upgrade payment, support case, adjusted leverage, order and customer device preserved. Replayed subscription once after restart and redeemed.')
    finally:
        case.doCleanups()

if __name__=='__main__':
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous",type=Path)
    parser.add_argument("current",type=Path)
    args=parser.parse_args()
    run(args.previous.resolve(strict=True),args.current.resolve(strict=True))
