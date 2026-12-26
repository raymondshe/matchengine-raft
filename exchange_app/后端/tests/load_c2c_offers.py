"""Two Rust processes compete for a funded merchant's finite stock at exact-cent settlement."""

import json
import sqlite3
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from decimal import Decimal

from load_market import stats
from run_insurance_settlements import FundedExchange
from test_c2c_incoming import second_service
from test_c2c_offers import authorize, take


def main():
    users, rounds, quantity = 32, 4, Decimal(".999999")
    supply = users * rounds // 2
    rails = ("bank", "wechat", "alipay")
    with ExitStack() as stack:
        e = FundedExchange(stack)
        f = e.f
        m, mid, _ = e.case.user("concurrent-merchant")
        e.deposit(m, 200)
        f.cmd(m, "merchant_apply")
        f.cmd(
            e.admin,
            "merchant_review",
            target=mid,
            decision="approved",
            required="100",
            reason="隔离担保测试",
        )
        f.cmd(m, "merchant_pledge", quantity="100")
        ad = f.cmd(
            m,
            "ad",
            side="sell",
            price="7",
            minimum=".99",
            maximum=str(quantity),
            quantity=str(quantity * supply),
            methods=list(rails),
            payAccounts={k: "isolated-" + k for k in rails},
        )["id"]
        # Register first so expensive password hashing does not use the quote's lifetime.
        customers = [e.case.user("offer-client-" + str(i))[0] for i in range(users)]
        peer = stack.enter_context(second_service(f))
        writers = (f, peer)

        def quote(i):
            token = customers[i % users]
            t = time.perf_counter()
            q = authorize(
                writers[i % 2], token, ad, unit="CNY", amount="7", channel=rails[i % 3]
            )
            assert (
                q["quantity"] == str(quantity)
                and q["fiat"] == "7"
                and q["bond"] == "100"
            )
            return i, token, q, uuid.uuid4().hex, (time.perf_counter() - t) * 1000

        def accept(item):
            i, tok, q, nonce, _ = item
            start = time.perf_counter()
            ack = take(writers[1 - i % 2], tok, q, nonce=nonce, want=(200, 409, 422))
            if "id" not in ack:
                assert any(reason in ack["error"] for reason in ("两笔","报价","广告")),ack
            return item, ack, (time.perf_counter() - start) * 1000

        with ThreadPoolExecutor(users) as pool:
            offers = list(pool.map(quote, range(users * rounds)))
            results = list(pool.map(accept, offers))
            reserved = [(item, ack) for item, ack, _ in results if "id" in ack]
            assert (
                len(reserved) == supply
                and len({a["id"] for _, a in reserved}) == supply
            )
            with closing(sqlite3.connect(f.db)) as db:
                assert db.execute(
                    "SELECT remaining FROM ads WHERE id=?", (ad,)
                ).fetchone() == (0,)

            def replay(row):
                (i, tok, q, nonce, _), ack = row
                assert take(writers[i % 2], tok, q, nonce=nonce) == ack
                take(writers[i % 2], tok, q, want=409)
                return ack

            list(pool.map(replay, reserved))
        settled = 0
        for offset, ((i, tok, q, _, _), ack) in enumerate(reserved):
            oid = ack["id"]
            if offset % 2:
                f.cmd(tok, "p2p_step", id=oid, step="cancel")
            else:
                reference = "OFFER-" + oid
                row = f.api("/c2c/orders/" + oid, m)
                f.cmd(tok, "p2p_step", id=oid, step="paid", payerReference=reference)
                f.cmd(
                    m,
                    "c2c_record_incoming",
                    id=oid,
                    revision=0,
                    reference=reference,
                    channel=q["channel"],
                    amount="7",
                    received=row["created"],
                    checked=True,
                    source="manual",
                )
                f.release(m, oid)
                settled += 1
        units = int(quantity * 10**8)
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute(
                "SELECT COUNT(*),COUNT(DISTINCT quote_id) FROM c2c_offer_receipts"
            ).fetchone() == (supply, supply)
            assert db.execute(
                "SELECT remaining FROM ads WHERE id=?", (ad,)
            ).fetchone() == ((supply - settled) * units,)
            assert dict(
                db.execute("SELECT state,COUNT(*) FROM p2p_orders GROUP BY state")
            ) == dict(filled=settled, cancelled=supply - settled)
            assert db.execute(
                "SELECT SUM(free) FROM wallets WHERE wallet='funding' AND asset='USDT' AND uid<>?",
                (mid,),
            ).fetchone() == (settled * units,)
        summary = f.api("/c2c/reconciliation", e.admin)["summary"]
        assert summary["selectedOfferOrders"] == supply and summary["mismatches"] == 0
        e.case.tearDown()
        print(
            json.dumps(
                dict(
                    processes=2,
                    clients=users,
                    quotes=len(offers),
                    accepted=supply,
                    outOfStock=len(offers) - supply,
                    sameNonceReplays=supply,
                    freshNonceDuplicatesRejected=supply,
                    filled=settled,
                    cancelled=supply - settled,
                    receivedUSDT=str(quantity * settled),
                    quote=stats([row[-1] for row in offers]),
                    submit=stats([row[-1] for row in results]),
                    ledgerDifferences=0,
                )
            )
        )


if __name__ == "__main__":
    main()
