"""Competing C2C entry points, two Rust writers, private reads and real custody settlement."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import json
from threading import Barrier
from time import monotonic
from uuid import uuid4

from load_market import stats
from run_insurance_settlements import FundedExchange
from test_c2c_ads import AdHelpers
from test_c2c_incoming import second_service
from test_c2c_offers import authorize, booking
from test_c2c_taker_slots import slots
from test_ledger_recovery import command


def run():
    buyers, readers = 32, 16
    with ExitStack() as stack:
        e = FundedExchange(stack, capacity=4)
        f = e.f
        peer = stack.enter_context(second_service(f))
        nodes = (f, peer)
        case = AdHelpers()
        case.f, case.admin = f, e.admin
        m, mid, _ = case.user("slot-capacity-merchant")
        e.deposit(m, 400)
        f.cmd(m, "merchant_apply")
        f.cmd(
            e.admin,
            "merchant_review",
            target=mid,
            decision="approved",
            required="100",
            reason="隔离链并发接单",
        )
        f.cmd(m, "merchant_pledge", quantity="100")
        rails = ("bank", "alipay", "wechat")
        ad = case.ad(m, "7", stock="200", rails=rails)
        users = [case.user("slot-buyer-" + str(i))[0] for i in range(buyers)]

        def quotes(i):
            rail = rails[i % 3]
            q = case.preview(users[i], "1", rail=rail)
            direct = dict(kind="p2p_order", ad=ad, quantity="1", channel=rail)
            return (
                direct,
                {**direct, "expectedPrice": "7", "expressQuote": q["proof"]},
                booking(authorize(f, users[i], ad, amount="1", channel=rail)),
            )

        with ThreadPoolExecutor(12) as pool:
            bodies = list(pool.map(quotes, range(buyers)))
        writes = buyers * 3
        gate = Barrier(writes + readers)

        def client(i):
            gate.wait(timeout=30)
            service = nodes[i % 2]
            if i >= writes:
                for j in range(12):
                    usage = slots(service, users[(i + j) % buyers])
                    assert (
                        0 <= usage["used"] <= 2
                        and usage["used"] + usage["remaining"] == 2
                    )
                return None
            u = i % buyers
            body = bodies[u][i // buyers]
            nonce = uuid4().hex
            start = monotonic()
            ack = service.api("/command", users[u], body, nonce, want=(200, 422))
            ms = (monotonic() - start) * 1000
            if "id" in ack:
                assert nodes[1 - i % 2].api("/command", users[u], body, nonce) == ack
            else:
                assert "两笔" in ack["error"], ack
            return u, ack.get("id"), ms

        with ThreadPoolExecutor(writes + readers) as pool:
            out = list(pool.map(client, range(writes + readers)))[:writes]

        def lifecycle(i):
            owned = [oid for u, oid, _ in out if u == i and oid]
            assert len(owned) == 2
            taker = users[i]
            a, b = owned
            rail = rails[i % 3]
            assert slots(peer, taker)["used"] == 2
            page = f.api("/c2c/orders?state=taker_open", taker)
            assert {r["id"] for r in page["items"]} == set(owned)
            f.cmd(
                taker,
                "p2p_step",
                id=a,
                step="paid",
                payerReference="CAPACITY-TEST-" + str(i),
            )
            assert slots(peer, taker)["remaining"] == 0
            peer.cmd(taker, "p2p_step", id=b, step="cancel")
            assert slots(f, taker)["remaining"] == 1
            replacement = f.cmd(taker, "p2p_order", ad=ad, quantity="1", channel=rail)[
                "id"
            ]
            assert case.read(taker, replacement)["takerAdmission"]["usedBefore"] == 1
            peer.release(m, a)
            f.cmd(taker, "p2p_step", id=replacement, step="cancel")
            assert (case.wallet(taker), slots(peer, taker)["remaining"]) == (1, 2)

        assert slots(f, m)["used"] == 0
        with ThreadPoolExecutor(16) as pool:
            list(pool.map(lifecycle, range(buyers)))
        f.cmd(m, "unlist", id=ad)
        assert (
            case.wallet(m),
            case.wallet(m, field="held"),
            case.wallet(m, "merchant_bond", field="held"),
        ) == (268, 0, 100)
        s = case.audit()["summary"]
        assert (
            s["takerAdmissions"] == buyers * 3
            and s["mismatches"] == s["takerSlotDifferences"] == 0
        )
        assert command(f, "audit-wallets")["mismatches"] == 0
        print(
            json.dumps(
                dict(
                    services=2,
                    clients=writes + readers,
                    buyers=buyers,
                    initialRace=writes,
                    admitted=2 * buyers,
                    rejected=buyers,
                    crossProcessReplays=2 * buyers,
                    replacements=buyers,
                    releases=buyers,
                    readSamples=readers * 12,
                    initialAdmissionLatency=stats([ms for _, _, ms in out]),
                    merchantBondUSDT=100,
                    mismatches=0,
                )
            )
        )


if __name__ == "__main__":
    run()
