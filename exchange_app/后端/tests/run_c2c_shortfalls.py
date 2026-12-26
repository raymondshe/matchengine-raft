"""Three ordinary fiat rails, genuine private-chain USDT funding and signed restore."""

from contextlib import ExitStack, closing
from argparse import ArgumentParser
from pathlib import Path
from unittest.mock import patch
import fixture
from test_c2c_incoming import second_service
import json
import sqlite3
import time

from run_insurance_settlements import FundedExchange
from test_c2c_shortfalls import Shortfalls
from test_ledger_recovery import command


def main(previous=None):
    with ExitStack() as stack:
        exchange = FundedExchange(stack)
        f = exchange.f
        c = Shortfalls()
        c.f, c.admin = f, exchange.admin
        c.support = f.api("/login", data=f.staff["客服坐席"])["token"]
        c.m, c.mid, _ = c.user("funded-merchant")
        c.b, c.bid, _ = c.user("funded-buyer")
        custody = exchange.deposit(c.m, 150)
        f.cmd(c.m, "merchant_apply")
        f.cmd(
            c.admin,
            "merchant_review",
            target=c.mid,
            decision="approved",
            required="100",
            reason="隔离入金担保",
        )
        f.cmd(c.m, "merchant_pledge", quantity="100")
        c.listing = c.ad(c.m, "7", stock="30", rails=("bank", "wechat", "alipay"))

        old = None
        if previous:
            with patch.object(fixture, "BIN", Path(previous)):
                old = stack.enter_context(second_service(f))
        for index, rail in enumerate(("bank", "wechat", "alipay")):
            o, r = c.start(rail, after=index == 1)
            short = c.settle(o, r, rail)
            if index == 0:
                if old:
                    old.cmd(
                        c.admin,
                        "p2p_step",
                        id=o,
                        review=r,
                        step="resolve_refund",
                        reason="上一版本的未核验操作",
                        want=(409, 422, 500),
                    )
                    assert (
                        f.api("/c2c/orders/" + o, c.b)["state"] == "disputed"
                        and c.wallet(c.b) == 0
                    )
                f.cmd(
                    c.m,
                    "c2c_appeal_withdraw",
                    id=o,
                    review=r,
                    restore="paid",
                    shortfallCheck=short,
                )
                if old:
                    import uuid

                    key = uuid.uuid4().hex
                    window = old.api("/c2c/releases/challenge", c.m, {"order": o}, key)
                    proof = old.release_proof(c.m, o, key)
                    old.cmd(
                        c.m,
                        "p2p_step",
                        id=o,
                        step="release",
                        verification=proof,
                        nonce=key,
                        want=(409, 422, 500),
                    )
                    assert (
                        f.api("/c2c/orders/" + o, c.b)["state"] == "paid"
                        and c.wallet(c.b) == 0
                    )
                    # The shared rate limit remains in force across service versions.
                    while time.time() < window["resendAt"]:
                        time.sleep(min(2, window["resendAt"] - time.time()))
                f.release(c.m, o)
            elif index == 1:
                f.cmd(c.b, "c2c_agreement", review=r, terms="已核对两笔人民币账单")
                agreement = f.api("/c2c/reviews/" + r, c.m)["review"]["agreement"]["id"]
                f.cmd(
                    c.m,
                    "c2c_accept_agreement",
                    review=r,
                    agreement=agreement,
                    shortfallCheck=short,
                )
            else:
                source = c.terms(c.m, o, r)["paired"]
                report = c.report(
                    o,
                    r,
                    rail,
                    paidReference=source["firstReference"],
                    sentAt=source["received"],
                    basis="combined",
                    shortfallSource={
                        k: source[k]
                        for k in ("review", "revision", "original", "supplement")
                    },
                )
                c.send(c.m, report)
                c.send(c.b, c.confirm(o, r))
                refund = c.terms(c.b, o, r)["check"]
                f.cmd(
                    c.admin,
                    "p2p_step",
                    id=o,
                    review=r,
                    step="resolve_refund",
                    shortfallCheck=short,
                    refundCheck=refund,
                    reason="整笔原路退回",
                )
        assert (
            c.wallet(c.b) == 4 and c.wallet(c.m, "merchant_bond", field="held") == 100
        )
        assert exchange.node.token_balance(custody) == 150 * 10**6
        key = f.path / "restore.agekey"
        recipient = command(f, "ledger-recovery-key", key)["recipient"]
        authority = command(f, "ledger-backup-authority")["authority"]
        archive = f.path / "shortfall-archive"
        command(f, "backup-ledger", recipient, archive)
        restored = f.path / "restored-shorts"
        item = command(f, "restore-ledger", archive, authority, key, restored)
        assert item["state"] == "review" and item["mismatches"] == 0
        for db in (f.db, restored / "exchange.sqlite3"):
            report = command(f, "audit-c2c", db=db)["summary"]
            assert (
                report["shortfallEvents"],
                report["shortfallsConfirmed"],
                report["mismatches"],
            ) == (12, 3, 0)
            assert command(f, "audit-wallets", db=db)["mismatches"] == 0
            with closing(sqlite3.connect(db)) as con:
                assert con.execute(
                    "select count(*) from c2c_shortfall_refund_sources"
                ).fetchone() == (1,)
                assert not con.execute("pragma foreign_key_check").fetchall()
        print(
            json.dumps(
                dict(
                    privateChainUSDT=150,
                    bondUSDT=100,
                    buyerUSDT=4,
                    confirmedCases=3,
                    rails=3,
                    restored=True,
                    mismatches=0,
                )
            )
        )


if __name__ == "__main__":
    parser = ArgumentParser()
    parser.add_argument("--upgrade-from")
    main(parser.parse_args().upgrade_from)
