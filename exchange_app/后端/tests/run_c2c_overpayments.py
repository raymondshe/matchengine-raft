"""Upgrade a funded C2C order across two live Rust writers and restore both compensation routes."""
from argparse import ArgumentParser
from contextlib import ExitStack, closing
from decimal import Decimal
from pathlib import Path
import sqlite3
from unittest.mock import patch
from uuid import uuid4

from run_insurance_settlements import FundedExchange
from test_c2c_fiat_refunds import FiatRefunds
from test_c2c_incoming import second_service
from test_ledger_recovery import command


def run(previous):
    with ExitStack() as stack:
        with patch("fixture.BIN", previous.resolve()), patch("test_ledger_recovery.BIN", previous.resolve()):
            exchange = FundedExchange(stack, capacity=5)
            f = exchange.f
            case = FiatRefunds()
            case.f, case.admin = f, exchange.admin
            case.support = f.api("/login", data=f.staff["客服坐席"])["token"]
            case.m, case.mid, _ = case.user("overpayment-shop")
            case.b, case.bid, _ = case.user("overpayment-buyer")
            exchange.deposit(case.m, 160)
            f.cmd(case.m,"merchant_apply")
            f.cmd(case.admin,"merchant_review",target=case.mid,decision="approved",required="100",reason="隔离链入资核对")
            f.cmd(case.m,"merchant_pledge",quantity="100")
            case.listing=case.ad(case.m,"7",stock="30",rails=("bank","alipay","wechat"))
            order = case.order_id("bank")
            case.pay(order)
            legacy = stack.enter_context(second_service(f))
            identity, before = f.path/"restore-key", f.path/"old-archive"
            recipient=command(f,"ledger-recovery-key",identity)["recipient"]
            authority=command(f,"ledger-backup-authority")["authority"]
            command(f,"backup-ledger",recipient,before)
        f.stop()
        f.start()

        def restored(bundle, label, overpayments, open_cases):
            destination=f.path/label
            assert command(f,"restore-ledger",bundle,authority,identity,destination)["state"]=="review"
            db=destination/"exchange.sqlite3"
            stats=command(f,"audit-c2c",db=db)["summary"]
            assert (stats["overpayments"],stats["openOverpaymentReviews"],stats["mismatches"])==(overpayments,open_cases,0)
            assert command(f,"audit-wallets",db=db)["mismatches"]==0
            return db

        restored(before,"history",0,0)
        body=case.excess_incoming(order)
        case.send(case.m,body)
        key=uuid4().hex
        old_proof=legacy.release_proof(case.m,order,key)
        legacy.cmd(case.m,"p2p_step",id=order,step="release",nonce=key,verification=old_proof,want=500)
        assert case.wallet(case.b)==0 and case.read(case.b,order)["state"]=="paid"
        # A previous service can adjudicate an existing dispute. The shared ledger
        # must still open exactly one case against the actual seller's statement.
        escrow,_=case.dispute(order)
        legacy.cmd(case.admin,"p2p_step",id=order,step="resolve_release",review=escrow,reason="核对原款实收")
        seq=case.read(case.b,order)["incoming"]["active"]["overpayment"]["review"]
        legacy.cmd(case.admin,"c2c_review_close",review=seq,reason="未提交退款凭证",want=500)
        assert case.wallet(case.b)==2
        middle=f.path/"open-archive"
        command(f,"backup-ledger",recipient,middle)
        restored(middle,"pending",1,1)
        f.cmd(case.support,"c2c_review_room",review=seq,party="buyer")
        claim_terms=dict(review=seq,order=order,disposition="bond_only",quantity="0.012858",reason="独立核验本单折算差额")
        legacy.cmd(case.support,"bond_propose",**claim_terms,want=500)
        claim=f.cmd(case.support,"bond_propose",**claim_terms)["id"]
        verdict=dict(id=claim,decision="approved",reason="复核买方同意的赔付数量")
        legacy.cmd(case.admin,"bond_review",**verdict,want=500)
        f.cmd(case.b,"c2c_excess_bond_accept",id=order,review=seq,claim=claim,quantity="0.012858",excess="0.09",price="7",acceptUsdt=True)
        f.stop()
        f.start()
        f.cmd(case.admin,"bond_review",**verdict)
        assert case.wallet(case.b)==Decimal("2.012858")
        assert case.wallet(case.m,"merchant_bond",field="held")==Decimal("99.987142")
        f.cmd(case.b,"p2p_order",ad=case.listing,quantity="2",channel="alipay",want=422)
        f.cmd(case.m,"merchant_bond_topup",quantity="0.012858",expectedPosted="99.987142",expectedRequired="100")
        second=case.order_id("alipay")
        case.pay(second)
        body=case.excess_incoming(second,"alipay")
        case.send(case.m,body)
        nonce=uuid4().hex
        proof={**f.release_proof(case.m,second,nonce),"overpayment":body["overpayment"]}
        f.cmd(case.m,"p2p_step",id=second,step="release",nonce=nonce,verification=proof)
        review=case.read(case.b,second)["incoming"]["active"]["overpayment"]["review"]
        case.send(case.m,case.report(second,review,"alipay",paidAmount="14.09",amount="0.09"))
        case.send(case.b,case.confirm(second,review))
        f.cmd(case.admin,"c2c_review_close",review=review,refundCheck=case.terms(case.b,second,review)["check"],reason="买方实收原路退回差额")
        final=f.path/"completed-archive"
        command(f,"backup-ledger",recipient,final)
        db=restored(final,"completed",2,0)
        with closing(sqlite3.connect(db.as_uri()+"?mode=ro",uri=True)) as conn:
            assert conn.execute("SELECT COUNT(*) FROM c2c_excess_bond_paid").fetchone()==(1,)
            assert conn.execute("SELECT COUNT(*) FROM c2c_fiat_refunds WHERE state='applied'").fetchone()==(1,)
            assert conn.execute("SELECT COUNT(*) FROM sqlite_schema WHERE name GLOB 'ledger_write_guard_*' AND tbl_name IN('c2c_excess_bond_claims','c2c_overpayments')").fetchone()==(6,)
            assert not conn.execute("PRAGMA foreign_key_check").fetchall()
        assert case.wallet(case.b)==Decimal("4.012858") and case.wallet(case.m,"merchant_bond",field="held")==100
        case.tearDown()
        print("Private EVM deposit, two live software versions, seller OTP, buyer-authorized dual-control bond, fiat return, three authenticated restores and zero reconciliation differences.")


if __name__=="__main__":
    args=ArgumentParser()
    args.add_argument("previous",type=Path)
    run(args.parse_args().previous)
