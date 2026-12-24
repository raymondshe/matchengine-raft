"""Race device-confirmed changes and funded withdrawals across two Rust processes on one ledger."""

import json
import re
import sqlite3
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from decimal import Decimal
from threading import Barrier

from fixture import Instance
from load_market import stats
from run_evm_withdrawals import PayoutLab
from test_c2c_incoming import second_service
from test_platform import PlatformCase
from withdrawal_book_fixture import BASE, change, entry, operation, proof, settings


def main():
    accounts, copies = 24, 3
    with ExitStack() as stack:
        f = stack.enter_context(Instance())
        lab = PayoutLab(f)
        stack.callback(lab.close)
        peer = stack.enter_context(second_service(f))
        case = PlatformCase()
        case.f = f
        admin = f.api("/login", data=f.staff["平台管理员"])["token"]
        tokens, approvals = [], []
        for i in range(accounts):
            t, _, _ = case.user("withdrawal-volume-" + str(i))
            address = "0x" + operation() + "1b" * 4
            f.cli("add-address", "ERC20", address)
            assert f.cmd(t, "address", network="ERC20")["address"] == address
            h = lab.eth.send_asset("USDT", address, 25)
            lab.eth.finalize()
            f.verify(t, "ERC20", h)
            assert case.wallet(t) == 25
            terms = dict(
                revision=0, action="add", entry=entry(lab.eth.dest, label="已确认收款")
            )
            n = operation()
            tokens.append(t)
            approvals.append((terms, n, proof(f, t, terms, n)))
        consent = []

        def burst(call):
            total = accounts * (copies + 1)
            gate = Barrier(total + 1)

            def task(i, copy):
                gate.wait(15)
                start = time.perf_counter()
                node = f if copy % 2 == 0 else peer
                if copy == copies:
                    for _ in range(3):
                        result = node.api(
                            BASE + "?network=ERC20&asset=USDT&pick=true", tokens[i]
                        )
                        assert all(
                            r["address"] == lab.eth.dest for r in result["items"]
                        )
                    return None
                return call(node, i), (time.perf_counter() - start) * 1000

            with ThreadPoolExecutor(total) as pool:
                pending = [
                    [pool.submit(task, i, j) for j in range(copies + 1)]
                    for i in range(accounts)
                ]
                gate.wait(15)
                out = []
                samples = []
                for group in pending:
                    answers = [job.result() for job in group]
                    assert answers[-1] is None
                    receipts = [rec for rec, _ in answers[:-1]]
                    assert all(r == receipts[0] for r in receipts)
                    out.append(receipts[0])
                    samples.extend(ms for _, ms in answers[:-1])
                return out, stats(samples)

        def approve(node, i):
            terms, n, code = approvals[i]
            return node.api(BASE + "/confirm", tokens[i], dict(terms=terms, **code), n)

        changes, change_latency = burst(approve)

        def challenge(i):
            t = tokens[i]
            change(f, t, settings(1, True))
            q = f.api(
                "/withdrawals/challenge",
                t,
                dict(
                    network="ERC20",
                    asset="USDT",
                    amount="1.25",
                    fee="0.5",
                    address=lab.eth.dest,
                ),
                operation(),
            )
            mail = (f.path / "mailbox" / (q["challenge"] + ".eml")).read_text()
            return "/withdrawals/" + q["item"]["id"], dict(
                challenge=q["challenge"], code=re.search(r"验证码 (\d{8})", mail)[1]
            )

        with ThreadPoolExecutor(accounts) as pool:
            consent = list(pool.map(challenge, range(accounts)))

        def confirm(node, i):
            route, mail = consent[i]
            return node.api(route + "/confirm", tokens[i], mail)

        payouts, payout_latency = burst(confirm)
        for i, r in enumerate(payouts):
            assert r["addressAuthorization"]["entry"] == changes[i]["entry"]["id"]
            assert case.wallet(tokens[i], "withdrawal", field="held") == Decimal("1.75")

        def remove_and_refund(i):
            t = tokens[i]
            route, _ = consent[i]
            change(
                peer, t, dict(action="remove", revision=2, id=changes[i]["entry"]["id"])
            )
            refused = f.api(
                route + "/prepare", admin, dict(action="approve", revision=0), want=422
            )
            assert "白名单" in refused["error"]
            returned = f.api(route + "/decision", t, dict(action="cancel"))
            assert returned == peer.api(route + "/decision", t, dict(action="cancel"))
            assert (
                case.wallet(t) == 25 and case.wallet(t, "withdrawal", field="held") == 0
            )

        with ThreadPoolExecutor(accounts) as pool:
            list(pool.map(remove_and_refund, range(accounts)))
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute(
                "SELECT COUNT(*),COUNT(DISTINCT challenge) FROM withdrawal_book_changes"
            ).fetchone() == (accounts * 3, accounts * 3)
            assert db.execute("SELECT COUNT(*) FROM withdrawal_intents").fetchone() == (
                0,
            )
            assert not db.execute("PRAGMA foreign_key_check").fetchall()
        audit = f.api("/withdrawals/reconciliation", admin)["summary"]
        assert (
            audit["addressReceipts"] == accounts
            and audit["addressDifferences"] == audit["mismatches"] == 0
        )
        case.tearDown()
        f.cli("audit-wallets")
        print(
            json.dumps(
                dict(
                    processes=2,
                    concurrentClients=accounts * (copies + 1),
                    fundedCustomers=accounts,
                    changeAcknowledgements=accounts * copies,
                    withdrawalAcknowledgements=accounts * copies,
                    independentBookReads=accounts * 6,
                    stoppedApprovals=accounts,
                    heldThenRefundedUsdt=str(Decimal("1.75") * accounts),
                    changeLatency=change_latency,
                    withdrawalLatency=payout_latency,
                    ledgerDifferences=0,
                )
            )
        )


if __name__ == "__main__":
    main()
