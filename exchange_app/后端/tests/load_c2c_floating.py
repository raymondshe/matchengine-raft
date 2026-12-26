"""Reprice a funded, indexed floating book while HTTP customers read quotes and trade in another market."""

from argparse import ArgumentParser
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from decimal import Decimal, ROUND_HALF_UP
from time import perf_counter, time
from threading import Barrier, Event, Lock
import json, sqlite3, uuid

from load_market import stats
from run_insurance_settlements import FundedExchange
from test_c2c_ads import AdHelpers
from test_c2c_floating import feed, rule
from test_c2c_express_receiving import draft, quote
from test_c2c_incoming import second_service


def calculated(rate, bps):
    return (Decimal(str(rate)) * bps / 10000).quantize(Decimal(".01"), rounding=ROUND_HALF_UP)


def run(count):
    rails = ("bank", "wechat", "alipay")
    with ExitStack() as stack:
        e = FundedExchange(stack, capacity=6)
        f = e.f
        peer = stack.enter_context(second_service(f))
        services = (f, peer)
        c = AdHelpers()
        c.f = f
        c.admin = e.admin
        merchant, mid, _ = c.user("批量浮动广告商家")
        buyer, _, _ = c.user("报价客户")
        e.deposit(merchant, count * 12 + 140)
        e.deposit(buyer, 25)
        f.cmd(merchant, "merchant_apply")
        f.cmd(
            c.admin,
            "merchant_review",
            target=mid,
            decision="approved",
            required="100",
            reason="逐笔核对实收担保",
        )
        f.cmd(merchant, "merchant_pledge", quantity="100")
        maker, _, _ = e.trader("合约对手", 1500)
        trader, _, _ = e.trader("合约撮合客户", 1500)
        # The normal publish path reviews a live reference. Keep the upstream
        # clock advancing even if loading this book spans several minutes.
        f.c2c_reference_status = 200
        f.c2c_reference = lambda: {"tether": {"cny": 7, "last_updated_at": int(time()) - 70}}
        publish_stamp = f.api("/c2c/reference")["reference"]["asOf"]
        stamp_lock = Lock()

        def create(i):
            nonlocal publish_stamp
            side = ("sell", "buy")[i % 2]
            rail = rails[(i // 2) % 3]
            bps = 9900 + (i % 113)
            for _ in range(3):
                with stamp_lock:
                    stamp = publish_stamp
                ack = services[i % 2].cmd(
                    merchant,
                    "ad",
                    want=(200, 409),
                    side=side,
                    pricing=rule(bps, stamp),
                    minimum="1",
                    maximum="6",
                    quantity="12",
                    methods=[rail],
                    payAccounts={rail: "local payment " + rail},
                )
                if "id" in ack:
                    break
                assert "参考价已变化" in ack["error"], ack
                with stamp_lock:
                    if publish_stamp == stamp:
                        current = f.api("/c2c/reference")
                        assert current["available"] and current["reference"]["asOf"] > stamp
                        publish_stamp = current["reference"]["asOf"]
            else:
                raise AssertionError("publisher could not confirm the latest market rate")
            assert Decimal(ack["price"]) == calculated("7", bps)
            return ack["id"], side, rail, bps

        with ThreadPoolExecutor(16) as pool:
            ads = list(pool.map(create, range(count)))
        print("Published", count, "funded live advertisements", flush=True)
        f.c2c_reference = {"tether": {"cny": 7, "last_updated_at": publish_stamp}}
        review = quote(f, buyer, "buy", "bank")
        first = review["floatingPrice"]["asOf"]
        initial_held = c.wallet(merchant, field="held")
        gate = Barrier(17)
        warm = Barrier(17, timeout=45)
        announced = Event()
        book_ready = Event()

        def browse(i):
            gate.wait()
            timings = []
            seen = set()
            for j in range(36):
                if j == 1:
                    warm.wait()
                    assert announced.wait(35)
                if j == 35:
                    assert book_ready.wait(55)
                side = ("buy", "sell")[j % 2]
                rail = rails[(i + j) % 3]
                started = perf_counter()
                result = services[(i + j) % 2].api(
                    "/c2c/market?channel=" + rail + "&side=" + side + "&limit=8"
                )
                timings.append((perf_counter() - started) * 1000)
                for item in result["items"]:
                    q = item["floatingPrice"]
                    seen.add(q["asOf"])
                    assert Decimal(item["price"]) == calculated(q["rate"], q["basisPoints"])
                prices = [Decimal(x["price"]) for x in result["items"]]
                assert prices == sorted(prices, reverse=side == "sell")
            return timings, seen

        def match(i):
            gate.wait()
            timings = []
            for j in range(16):
                if j == 1:
                    warm.wait()
                    assert announced.wait(35)
                if j == 15:
                    assert book_ready.wait(55)
                start = perf_counter()
                ack = services[(i + j) % 2].cmd(
                    trader,
                    "order",
                    venue="perp",
                    symbol="SOL",
                    side="buy",
                    type="limit",
                    quantity="0.1",
                    price="100",
                    leverage=5,
                )
                assert ack["filled"] == "0.1"
                timings.append((perf_counter() - start) * 1000)
            return timings

        e.order(maker, "sell", "12.8", 100)
        with ThreadPoolExecutor(16) as pool:
            readers = [pool.submit(browse, i) for i in range(8)]
            trades = [pool.submit(match, i) for i in range(8)]
            gate.wait()
            warm.wait()
            begin = perf_counter()
            second = feed(f, 7.91, 1)
            c.wait_for(lambda: peer.api("/c2c/reference")["reference"]["asOf"] == second, 18)
            observed = perf_counter()
            announced.set()
            with closing(sqlite3.connect(f.db)) as db:
                c.wait_for(
                    lambda: db.execute(
                        "SELECT NOT EXISTS(SELECT 1 FROM c2c_float_dispatch) AND (SELECT count(*) FROM c2c_float_ads WHERE applied=?)=?",
                        (second, count),
                    ).fetchone()[0],
                    45,
                )
            settled = perf_counter()
            book_ready.set()
            print(
                "Repriced",
                count,
                "in",
                round(settled - observed, 3),
                "seconds from observed reference",
                flush=True,
            )
            read_samples = []
            epochs = set()
            match_samples = []
            for task in readers:
                times, seen = task.result()
                epochs.update(seen)
                read_samples.extend(times)
            for task in trades:
                match_samples.extend(task.result())
        assert epochs == {first, second}, epochs
        f.api(
            "/command",
            buyer,
            {**draft(review), "floatingPrice": review["floatingPrice"]},
            uuid.uuid4().hex,
            want=409,
        )
        assert c.wallet(merchant, field="held") == initial_held
        for rail in rails:
            for side in ("buy", "sell"):
                pay = {"payment": "local seller " + rail} if side == "sell" else {}
                q = quote(f, buyer, side, rail, **pay)
                opposite = "sell" if side == "buy" else "buy"
                expected = (min if side == "buy" else max)(
                    calculated(7.91, bps) for _, s, ch, bps in ads if s == opposite and ch == rail
                )
                assert q["floatingPrice"]["asOf"] == second and Decimal(q["price"]) == expected
                ack = peer.api(
                    "/command",
                    buyer,
                    {**draft(q, **pay), "floatingPrice": q["floatingPrice"]},
                    uuid.uuid4().hex,
                )
                payer, payee = (buyer, merchant) if side == "buy" else (merchant, buyer)
                f.cmd(payer, "p2p_step", id=ack["id"], step="paid", payerReference="LOCAL-" + ack["id"])
                f.release(payee, ack["id"])
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT count(*) FROM c2c_ad_editions").fetchone() == (count,)
            assert db.execute("SELECT count(*) FROM c2c_ad_changes").fetchone() == (count,)
            assert db.execute("SELECT count(*) FROM fills WHERE venue='perp'").fetchone() == (128,)
        audit = c.audit()["summary"]
        assert audit["floatingAds"] == count and audit["floatingOrders"] == 6 and audit["mismatches"] == 0
        assert c.wallet(merchant, "merchant_bond", field="held") == 100 and c.wallet(buyer) == 25
        c.tearDown()
        print(
            json.dumps(
                dict(
                    liveAds=count,
                    merchantEdits=count,
                    services=2,
                    concurrentClients=16,
                    priceSamples=len(epochs),
                    updateSeconds=round(settled - begin, 3),
                    secondsAfterReference=round(settled - observed, 3),
                    marketPages=len(read_samples),
                    market=stats(read_samples),
                    perpFills=128,
                    perp=stats(match_samples),
                    escrowSettlements=6,
                    channels=3,
                    bondUSDT=100,
                    mismatches=0,
                )
            )
        )


if __name__ == "__main__":
    p = ArgumentParser(description=__doc__)
    p.add_argument("--ads", type=int, default=4096)
    arg = p.parse_args()
    if not 12 <= arg.ads <= 30000:
        p.error("select 12–30000 funded advertisements")
    run(arg.ads)
