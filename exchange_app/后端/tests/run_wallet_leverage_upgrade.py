"""Keep real previous-version devices, open orders, fee settings and support snapshots during a ledger upgrade."""
import argparse
from pathlib import Path
from unittest.mock import patch
import os


def run(previous,current):
    os.environ["EXCHANGE_TEST_SERVER"]=str(current)
    import fixture
    from test_c2c_express import ExpressCase
    from test_wallet_pay import BASE, authorization, op
    from test_position_leverage import plan, action
    from test_ledger_recovery import command
    case=ExpressCase()
    try:
        with patch.object(fixture,"BIN",previous):
            case.setUp()
            f=case.f
            a,uid,_=case.user("upgrade-buyer")
            b,_,_=case.user("upgrade-seller")
            for t in (a,b):
                case.credit(t,200)
                case.move(t,"futures",100)
            f.cmd(a,"set_xlan_mode",mode="earn",expected="0")
            f.cmd(case.admin,"set_trade_fees",venue="perp",symbol="SOL",makerPpm=500,takerPpm=1000,expected="0")
            pair=dict(venue="perp",sym="SOL",leverage=10)
            case.order(a,"buy",1,100,**pair)
            case.order(b,"sell",1,100,**pair)
            lot=f.api("/positions/risk?symbol=SOLUSDT",a)["selected"]["id"]
            open_id=case.order(a,"sell",".2",105,intent="close",contract=lot,**pair)["id"]
            earnings=f.api("/fees/xlan",a)["items"]
            assert len(earnings)==1
            ref=dict(type="xlan",id=earnings[0]["id"])
            ticket=f.cmd(a,"ticket",receipt=ref,body="升级前成交手续费核对")["id"]
            chat="/tickets/"+ticket+"/messages"
            initial=f.api(chat,a)["caseReceipt"]["initial"]
            before=case.me(a)["wallets"]
            f.stop()
        assert command(f,"audit-wallets")["mismatches"]==0
        f.start()
        assert case.me(a)["wallets"]==before and case.me(a)["user"]["id"]==uid
        assert f.api("/fees/xlan",a)["items"]==earnings
        assert f.api(chat,a)["caseReceipt"]["initial"]==initial
        changed=f.cmd(a,"position_leverage",**action(plan(f,a,lot,5)))
        assert changed["previous"]==10 and changed["amount"]=="10"
        request=f.cmd(b,"pay_request",asset="USDT",amount="9.50000001")
        nonce=op()
        proof=authorization(f,a,request,nonce)
        receipt=f.api(BASE+"/confirm",a,proof,nonce)
        f.cmd(a,"ticket",receipt=dict(type="wallet_pay",id=request["id"]),body="核对付款")
        f.cmd(a,"ticket",receipt=dict(type="position_leverage",id=changed["id"]),body="核对合约杠杆")
        f.stop()
        f.start()
        assert f.api(chat,a)["caseReceipt"]["initial"]==initial
        assert f.api(BASE+"/confirm",a,proof,nonce)==receipt
        assert f.api("/positions/leverage/history",a)["items"]==[changed]
        assert f.api("/positions/risk?symbol=SOLUSDT",a)["selected"]["pendingClose"]=="0.2"
        assert next(r for r in case.me(a)["orders"] if r["id"]==open_id)["state"]=="open"
        for name in ["audit-wallets","audit-support","audit-trade-fees","audit-insurance","audit-perp-closes"]:
            f.cli(name)
        print("Prior wallet, live order, XLAN case and device bindings preserved. New transfer and leverage events survived restart.")
    finally:
        case.doCleanups()


if __name__=="__main__":
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("previous",type=Path)
    p.add_argument("current",type=Path)
    args=p.parse_args()
    run(args.previous.resolve(strict=True),args.current.resolve(strict=True))
