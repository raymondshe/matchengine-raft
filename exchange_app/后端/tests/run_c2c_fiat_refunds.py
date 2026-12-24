"""Exercise all three off-platform receipt workflows with USDT deposited on a private EVM chain."""

import json
import sqlite3
import subprocess
from contextlib import ExitStack, closing

from fixture import BIN
from run_insurance_settlements import FundedExchange
from test_c2c_fiat_refunds import FiatRefunds
from test_ledger_recovery import command


def main():
    with ExitStack() as stack:
        exchange = FundedExchange(stack)
        f = exchange.f
        case = FiatRefunds()
        case.f = f
        case.admin = exchange.admin
        case.support = f.api("/login", data=f.staff["客服坐席"])["token"]
        case.m, case.mid, _ = case.user("private-chain-merchant")
        case.b, case.bid, _ = case.user("private-chain-buyer")
        custody = exchange.deposit(case.m, 150)
        f.cmd(case.m, "merchant_apply")
        f.cmd(
            case.admin,
            "merchant_review",
            target=case.mid,
            decision="approved",
            required="100",
            reason="确认本地链入金",
        )
        f.cmd(case.m, "merchant_pledge", quantity="100")
        case.listing = case.ad(
            case.m, "7", stock="30", rails=("bank", "alipay", "wechat")
        )
        for index, rail in enumerate(("bank", "alipay", "wechat")):
            order = case.order_id(rail)
            case.pay(order, "ORIG-" + order, rail)
            review, ticket = case.dispute(order)
            case.send(case.m, case.report(order, review, rail))
            if index == 0:
                # Check that an open dispute and its immutable obligations survive an ordinary restart.
                key = f.path / "backup.agekey"
                recipient = command(f, "ledger-recovery-key", key)["recipient"]
                authority = command(f, "ledger-backup-authority")["authority"]
                archive = f.path / "archive"
                command(f, "backup-ledger", recipient, archive)
                recovered = f.path / "review-ledger"
                copy = command(f, "restore-ledger", archive, authority, key, recovered)
                assert copy["state"] == "review" and copy["mismatches"] == 0
                with closing(sqlite3.connect(recovered / "exchange.sqlite3")) as db:
                    assert db.execute(
                        "SELECT state FROM c2c_fiat_refunds"
                    ).fetchone() == ("reported",)
                    assert db.execute(
                        "SELECT state FROM p2p_orders WHERE id=?", (order,)
                    ).fetchone() == ("disputed",)
                f.stop()
                f.start()
            if index == 2:
                f.cmd(
                    case.admin,
                    "user_control",
                    target=case.mid,
                    field="frozen",
                    value=True,
                    reason="独立赔付复核",
                )
            case.send(case.b, case.confirm(order, review))
            check = case.terms(case.b, order, review)["check"]
            if index == 2:
                f.cmd(case.support, "claim_ticket", id=ticket)
                proposal = f.cmd(
                    case.support,
                    "bond_propose",
                    order=order,
                    review=review,
                    quantity="0.25",
                    disposition="resolve_refund",
                    refundCheck=check,
                    reason="核实到账及担保赔付",
                )
                f.cmd(
                    case.admin,
                    "bond_review",
                    id=proposal["id"],
                    decision="approved",
                    refundCheck=check,
                    reason="独立核验凭证",
                )
            else:
                case.decide(order, review, check)
            receipt = case.read(case.b, order)
            assert (
                receipt["state"] == "refunded"
                and receipt["fiatRefund"]["state"] == "applied"
            )
        assert exchange.node.token_balance(custody) == 150 * 10**6
        assert str(case.wallet(case.b)) == "0.25"
        assert str(case.wallet(case.m, "merchant_bond", field="held")) == "99.75"
        report = case.audit()["summary"]
        assert (
            report["fiatRefunds"] == report["confirmedFiatRefunds"] == 3
            and report["mismatches"] == 0
        )
        wallets = json.loads(
            subprocess.check_output([BIN, "audit-wallets"], text=True, env=f.env)
        )
        assert wallets["mismatches"] == 0
        case.tearDown()
        print(
            json.dumps(
                dict(
                    privateChainUSDT="150",
                    refunds=3,
                    merchantCompensationUSDT="0.25",
                    readOnlyRestore=True,
                    mismatches=0,
                )
            )
        )


if __name__ == "__main__":
    main()
