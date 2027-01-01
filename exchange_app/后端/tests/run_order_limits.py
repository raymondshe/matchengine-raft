"""Verify a funded mixed-version rollout, protected child orders and encrypted recovery."""
from contextlib import ExitStack, closing
from decimal import Decimal
from pathlib import Path
import argparse
import json
import sqlite3

import fixture
from run_insurance_settlements import FundedExchange
from run_trade_commissions import spot_traders
from test_c2c_incoming import second_service
from test_ledger_recovery import command
from test_order_limits import counts,rules,snapshot
from test_spot_order_lists import pending


def main():
    parser=argparse.ArgumentParser()
    parser.add_argument("--upgrade-from",type=Path)
    opt=parser.parse_args()
    current=fixture.BIN
    with ExitStack() as stack:
        stack.callback(setattr,fixture,"BIN",current)
        if opt.upgrade_from:fixture.BIN=opt.upgrade_from.resolve(strict=True)
        e=FundedExchange(stack);f=e.f
        buyer,uid,_,seller,_=spot_traders(e)
        originals=[e.case.order(buyer,"buy",".01",price) for price in (1800,1810)]
        f.stop();fixture.BIN=current;f.start()
        assert snapshot(f,buyer)["used"]==counts(2)
        rules(f,e.admin,counts(1,1,1))
        assert snapshot(f,buyer)["available"]==counts(0,1,1)
        def release(r):f.cmd(buyer,"cancel_order",id=r["id"])
        release(originals[0])
        f.cmd(buyer,"order",venue="spot",symbol="ETH",side="buy",type="limit",price="1790",quantity=".01",want=422)
        if opt.upgrade_from:
            # Retain both writers on the same isolated database during the upgrade.
            fixture.BIN=opt.upgrade_from
            try:
                with second_service(f) as legacy:
                    res=legacy.cmd(buyer,"order",venue="spot",symbol="ETH",side="buy",type="limit",price="1790",quantity=".01",want=(422,500))
                    assert "error" in res
                    assert snapshot(f,buyer)["used"]==counts(1)
                    assert e.case.wallet(buyer,"spot",field="held")==Decimal("18.1")
                    legacy.cmd(buyer,"cancel_order",id=originals[1]["id"])
                    legacy.cmd(buyer,"order",venue="spot",symbol="ETH",side="buy",type="limit",price="1790",quantity=".01")
                    assert snapshot(f,buyer)["used"]==counts(1)
            finally:fixture.BIN=current
            active=next(o for o in e.case.me(buyer)["orders"] if o["state"]=="open")
            release(active)
        else:release(originals[1])
        rule=rules(f,e.admin,counts(3,1,1))["orderLimitRule"]
        parent=f.cmd(buyer,"spot_order_list",venue="spot",wallet="spot",symbol="ETH",side="buy",type="limit",
            quantity=".1",price="2000",orderLimitRevision=rule["revision"],followUp=pending())
        assert snapshot(f,buyer)["used"]==counts(3,1,1)
        e.case.order(seller,"sell",".04",2000)
        assert snapshot(f,buyer)["used"]==counts(3,1,1)
        e.case.order(seller,"sell",".06",2000)
        assert snapshot(f,buyer)["used"]==counts(2,1,1)
        plan=f.api("/spot/order-lists?id="+parent["id"],buyer)["items"][0]
        f.cmd(buyer,"cancel_spot_list",id=parent["id"],expected=plan["state"],expectedPlan=plan["plan"])
        assert snapshot(f,buyer)["used"]==counts(0)
        for t in (buyer,seller):e.case.move(t,"futures",180,source="spot")
        e.mark(100)
        rules(f,e.admin,counts(3,2),scope="futures",symbol="SOL")
        entry=f.cmd(buyer,"perp_entry_order",venue="perp",symbol="SOL",side="buy",quantity="1",price="100",type="limit",
            leverage=3,entryExit=dict(workingType="mark",takeProfit="105",stopLoss="95"))
        e.order(seller,"sell",1,100)
        assert snapshot(f,buyer,"futures","SOL")["used"]==counts(2,2)
        lot=f.api("/positions/risk?symbol=SOLUSDT",buyer)["selected"]["id"]
        rules(f,e.admin,counts(1,0),scope="futures",symbol="SOL")
        dealer,_,_=e.trader("closing-counterparty",100)
        e.order(dealer,"buy",".2",100)
        immediate=e.case.order(buyer,"sell",".2",100,sym="SOL",venue="perp",timeInForce="FOK",intent="close",contract=lot)
        assert immediate["orderCapacity"]["immediateClose"] and immediate["filled"]=="0.2"
        f.cmd(buyer,"cancel_entry_exit",id=entry["id"])
        assert snapshot(f,buyer,"futures","SOL")["used"]==counts(0)
        assert snapshot(f,buyer,id=parent["id"])["receipt"]==parent["orderCapacity"]
        report=command(f,"audit-order-limits")
        assert report["admissions"]>=6 and report["versions"]==4 and report["mismatches"]==0,report
        key=f.path/"authority.key";archive=f.path/"book.age";target=f.path/"restored"
        recipient=command(f,"ledger-recovery-key",key)["recipient"]
        authority=command(f,"ledger-backup-authority")["authority"]
        command(f,"backup-ledger",recipient,archive)
        restored=command(f,"restore-ledger",archive,authority,key,target)
        assert restored["state"]=="review" and restored["mismatches"]==0
        copy=target/"exchange.sqlite3"
        for name in ("audit-order-limits","audit-wallets","audit-spot-lists","audit-entry-exits","audit-perp-closes"):
            assert command(f,name,db=copy)["mismatches"]==0
        with closing(sqlite3.connect(f.db)) as source,closing(sqlite3.connect(copy)) as review:
            for table in ("order_limit_versions","commands","wallets","orders","fills","spot_order_lists","exit_plans","contracts","perp_entry_exits"):
                sql="SELECT * FROM "+table+" ORDER BY rowid"
                assert source.execute(sql).fetchall()==review.execute(sql).fetchall(),table
        print(json.dumps(dict(mixedVersion=bool(opt.upgrade_from),settled="0.2",activatedLists=1,
            versions=report["versions"],admissions=report["admissions"],mismatches=report["mismatches"],restored=restored["state"])))


if __name__=="__main__":main()
