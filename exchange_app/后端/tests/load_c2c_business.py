"""Concurrent hall queries, bookings and shop-wide stock releases on two funded Rust writers."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from threading import Barrier
import json
import sqlite3
import time

from run_insurance_settlements import FundedExchange
from test_c2c_business import ShopHours, RAILS
from test_c2c_incoming import second_service
from test_ledger_recovery import command
from load_market import stats


def run():
    nshops, per_shop, ntakers, nreaders = 6, 48, 24, 8
    with ExitStack() as stack:
        ex = FundedExchange(stack, capacity=nshops + 2)
        case = ShopHours()
        f = ex.f
        case.f, case.admin = f, ex.admin
        shops = []
        for i in range(nshops):
            m, uid, _ = case.user("hours-shop-" + str(i))
            ex.deposit(m, 600)
            f.cmd(m, "merchant_apply")
            f.cmd(
                ex.admin,
                "merchant_review",
                target=uid,
                decision="approved",
                required="100",
                reason="隔离链并发下架",
            )
            f.cmd(m, "merchant_pledge", quantity="100")
            rev = case.change(m, "break", "0")["id"]
            rev = case.change(m, "resume", rev)["id"]
            shops.append((m, uid, rev))
        takers = [case.user("hours-buyer-" + str(i))[0] for i in range(ntakers)]
        peer = stack.enter_context(second_service(f))
        services = [f, peer]

        def publish(i):
            return case.ad(
                shops[i // per_shop][0], "7", stock="5", high="5", rails=RAILS
            )

        with ThreadPoolExecutor(12) as pool:
            ads = list(pool.map(publish, range(nshops * per_shop)))
        pending = []
        for i, (merchant, _, _) in enumerate(shops):
            oid = f.cmd(
                takers[i],
                "p2p_order",
                ad=ads[i * per_shop],
                quantity="1",
                channel=RAILS[i % 3],
            )["id"]
            f.cmd(
                takers[i],
                "p2p_step",
                id=oid,
                step="paid",
                payerReference="LOAD-TEST-" + str(i),
            )
            pending.append((merchant, oid))
        total = nshops + ntakers + nreaders
        gate = Barrier(total)

        def client(i):
            service = services[i % 2]
            orders = []
            times = []
            rejections = 0
            last = None
            gate.wait(timeout=30)
            if i < nshops:
                # Vary actual close times so both pre-close bookings and concurrent refusals occur.
                time.sleep(0.08 + (i % 3) * 0.09)
                m, _, rev = shops[i]
                start = time.monotonic()
                result = service.cmd(m, "c2c_business", action="close", expected=rev)[
                    "id"
                ]
                deadline = start + 40
                while time.monotonic() < deadline:
                    last = service.api("/c2c/merchant/business", m)
                    if not last["processing"]:
                        break
                    time.sleep(0.025)
                assert last["revision"] == result and not last["processing"]
                times.append((time.monotonic() - start) * 1000)
            elif i < nshops + ntakers:
                u = i - nshops
                for turn in range(8):
                    shop = (u + turn) % nshops
                    ad = ads[shop * per_shop + (1 + u + turn) % (per_shop - 1)]
                    start = time.monotonic()
                    ack = service.cmd(
                        takers[u],
                        "p2p_order",
                        quantity="1",
                        ad=ad,
                        channel=RAILS[(turn + u) % 3],
                        want=(200, 409, 422),
                    )
                    times.append((time.monotonic() - start) * 1000)
                    if "id" in ack:
                        orders.append((takers[u], ack["id"]))
                    else:
                        assert ack.get("error")
                        rejections += 1
            else:
                for turn in range(20):
                    start = time.monotonic()
                    hall = service.api(
                        "/c2c/market?limit=10&side=buy&channel=" + RAILS[turn % 3]
                    )
                    assert all(row["bond_posted"] == "100" for row in hall["items"])
                    times.append((time.monotonic() - start) * 1000)
            return orders, rejections, times, last

        start = time.monotonic()
        with ThreadPoolExecutor(total) as pool:
            out = list(pool.map(client, range(total)))
        elapsed = time.monotonic() - start
        booked = [v for orders, _, _, _ in out for v in orders]
        denied = sum(n for _, n, _, _ in out)
        assert len(booked) + denied == ntakers * 8 and booked and denied
        reports = [v[3] for v in out[:nshops]]
        assert sum(r["items"][0]["pausedAds"] for r in reports) == nshops * per_shop
        returned = sum(int(r["items"][0]["releasedUSDT"]) for r in reports)
        assert returned + len(booked) + len(pending) == nshops * per_shop * 5
        assert all(r["inventoryUSDT"] == "0" and r["onlineAds"] == 0 for r in reports)
        for merchant, oid in pending:
            f.release(merchant, oid)
        with ThreadPoolExecutor(12) as pool:
            list(
                pool.map(
                    lambda t: f.cmd(t[0], "p2p_step", id=t[1], step="cancel"), booked
                )
            )
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("SELECT count(*) FROM c2c_shop_bookings").fetchone() == (
                len(booked) + len(pending),
            )
            assert db.execute("SELECT count(*) FROM c2c_shop_pauses").fetchone() == (
                nshops * per_shop,
            )
            assert db.execute("SELECT count(*) FROM c2c_shop_jobs").fetchone() == (0,)
            for merchant, uid, _ in shops:
                assert (
                    case.wallet(merchant),
                    case.wallet(merchant, field="held"),
                    case.wallet(merchant, "merchant_bond", field="held"),
                ) == (499, 0, 100)
            for table, column, index in [
                ("c2c_shop_jobs", "turn_ms", "c2c_shop_job_turn"),
                ("c2c_shop_status", "due_ms", "c2c_shop_due"),
            ]:
                plan = db.execute(
                    "EXPLAIN QUERY PLAN SELECT owner,event FROM "
                    + table
                    + " WHERE "
                    + column
                    + "<=? ORDER BY "
                    + column
                    + ",owner LIMIT 1",
                    (int(time.time() * 1000),),
                ).fetchall()
                assert index in str(plan)
        case.audit_shop(nshops * 3)
        assert command(f, "audit-wallets")["mismatches"] == 0
        print(
            json.dumps(
                dict(
                    clients=total,
                    rustProcesses=2,
                    merchants=nshops,
                    ads=nshops * per_shop,
                    initialPaid=len(pending),
                    booked=len(booked),
                    rejected=denied,
                    concurrentAdmissions=ntakers * 8,
                    hallReads=nreaders * 20,
                    releasedInventoryUSDT=returned,
                    bondUSDT=nshops * 100,
                    close=stats([t for v in out[:nshops] for t in v[2]]),
                    admission=stats(
                        [t for v in out[nshops : nshops + ntakers] for t in v[2]]
                    ),
                    elapsedSeconds=round(elapsed, 3),
                    walletDifferences=0,
                    shopDifferences=0,
                ),
                ensure_ascii=False,
            )
        )


if __name__ == "__main__":
    run()
