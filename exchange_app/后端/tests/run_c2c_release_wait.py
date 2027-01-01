"""Wait through the real reminder window with funded escrow and both sellers' authorizations."""

import json
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack

from run_insurance_settlements import FundedExchange
from test_c2c_ads import AdHelpers
from test_c2c_incoming import second_service


def main():
    with ExitStack() as stack:
        exchange = FundedExchange(stack)
        f = exchange.f
        case = AdHelpers()
        case.f, case.admin = f, exchange.admin
        seller, merchant, _ = case.user("release-merchant")
        buyer, _, _ = case.user("release-customer")
        custody = exchange.deposit(seller, 150)
        f.cmd(seller, "merchant_apply")
        f.cmd(
            case.admin,
            "merchant_review",
            target=merchant,
            decision="approved",
            required="100",
            reason="本地链 USDT 已到账",
        )
        f.cmd(seller, "merchant_pledge", quantity="100")
        ad = case.ad(seller, "7", rails=("alipay", "wechat", "bank"), stock="24")
        orders = []
        second_buyer,_,_=case.user("release-second-customer")
        for rail in ("alipay", "wechat", "bank"):
            taker=second_buyer if rail=="bank" else buyer
            order = f.cmd(taker, "p2p_order", ad=ad, channel=rail, quantity="2")["id"]
            f.cmd(
                taker, "p2p_step", id=order, step="paid", payerReference="PAY-" + order
            )
            orders.append(order)
        peer = stack.enter_context(second_service(f))
        read = lambda oid: case.read(seller, oid)["releaseWait"]
        case.wait_for(
            lambda: all(
                read(oid)["items"][0]["delivery"]["state"] == "sent" for oid in orders
            )
        )
        first = read(orders[0])
        fields = dict(id=orders[0], period=first["period"], previousReminder="0")
        f.cmd(buyer, "c2c_release_remind", want=429, **fields)
        assert first["nextAtMs"] - first["startedMs"] == 300000
        assert [
            r["id"] for r in f.api("/c2c/orders?state=release_inbox", seller)["items"]
        ] == orders
        assert case.wallet(buyer) == 0
        for other in orders[1:]:
            f.release(seller, other)
        # Use the production clock throughout the window.
        while time.time() * 1000 < first["nextAtMs"]:
            time.sleep(
                min(15, max(0.005, (first["nextAtMs"] - time.time() * 1000) / 1000))
            )
        nonce = uuid.uuid4().hex

        def remind(service):
            return service.cmd(buyer, "c2c_release_remind", nonce=nonce, **fields)

        with ThreadPoolExecutor(2) as pool:
            a, b = pool.map(remind, [f, peer])
        assert a == b and a["atMs"] - first["startedMs"] >= 300000
        f.cmd(buyer, "c2c_release_remind", want=409, **fields)
        f.cmd(
            buyer,
            "c2c_release_remind",
            want=429,
            **{**fields, "previousReminder": a["reminder"]},
        )
        assert (
            case.wallet(buyer) == case.wallet(second_buyer) == 2
            and case.wallet(seller, "merchant_bond", field="held") == 100
        )
        case.wait_for(
            lambda: read(orders[0])["items"][0]["delivery"]["state"] == "sent"
        )
        f.release(seller, orders[0])
        assert (
            case.wallet(buyer) == 4 and case.wallet(second_buyer) == 2
            and exchange.node.token_balance(custody) == 150 * 10**6
        )
        assert f.api("/c2c/orders?state=release_inbox", seller)["items"] == []
        timings = f.api("/c2c/market?owner=" + merchant)["shop"]["timings30d"][
            "release"
        ]
        observed = []
        for oid in orders:
            events = {e["action"]: e["at"] for e in case.read(seller, oid)["events"]}
            observed.append(events["release"] - events["paid"])
        assert timings == {"samples": 3, "averageMs": (sum(observed) + 1) // 3}, (
            timings,
            observed,
        )
        report = case.audit()["summary"]
        assert (
            report["releaseReminders"] == 1
            and report["waitingForRelease"] == report["mismatches"] == 0
        ), report
        f.cli("audit-wallets")
        case.tearDown()
        print(
            json.dumps(
                dict(
                    rails=3,
                    fundedUSDT=150,
                    merchantBondUSDT=100,
                    buyerReceivedUSDT=6,
                    actualReminderDelayMs=a["atMs"] - first["startedMs"],
                    uniqueReminders=1,
                    localMailDeliveries=4,
                    averageRelease=timings,
                    mismatches=0,
                )
            )
        )


if __name__ == "__main__":
    main()
