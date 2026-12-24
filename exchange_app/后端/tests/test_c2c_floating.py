"""Float CNY/USDT ads through both books, isolated reference HTTP, real escrow and order receipts."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from decimal import Decimal
import json
import sqlite3
import subprocess
import time
import uuid

from test_c2c_ads import AdHelpers
from fixture import BIN
from test_c2c_offers import authorize, take
from test_c2c_express_receiving import quote, draft
from test_c2c_incoming import second_service


def feed(f, rate, age=0):
    stamp = int(time.time()) - age
    f.c2c_reference_status = 200
    f.c2c_reference = {"tether": {"cny": rate, "last_updated_at": stamp}}
    return stamp


def rule(bps, stamp):
    return dict(type="floating", basisPoints=bps, asOf=stamp)


def publish(f, token, bps, stamp, side="sell", vol="40", **extra):
    rails = ["bank", "wechat", "alipay"]
    return f.cmd(
        token,
        "ad",
        pricing=rule(bps, stamp),
        side=side,
        quantity=vol,
        minimum="1",
        maximum="20",
        methods=rails,
        payAccounts={k: "local receiving " + k for k in rails},
        **extra,
    )


class FloatMarket(AdHelpers):
    def test_inventory_audit_identifies_wrong_owner_duplicate_and_misplaced_stock_entries_in_copies(self):
        f = self.f
        merchant, _ = self.merchant("库存对账商家")
        _, other, _ = self.user("独立核对账户")
        stamp = feed(f, 7.2, 1)
        f.api("/c2c/reference")
        sell = publish(f, merchant, 10000, stamp)["id"]
        buy = self.ad(merchant, "7.2", side="buy")
        with closing(sqlite3.connect(f.db)) as source:
            sell_ref, buy_ref = [
                source.execute("SELECT ref FROM c2c_ad_changes WHERE ad=?", (ad,)).fetchone()[0]
                for ad in (sell, buy)
            ]
            cols = ",".join(
                row[1] for row in source.execute("PRAGMA table_info(movements)") if row[1] != "seq"
            )
            cases = [
                ("owner", "UPDATE movements SET uid=? WHERE ref=?", (other, sell_ref), {sell}),
                (
                    "duplicate",
                    f"INSERT INTO movements({cols}) SELECT {cols} FROM movements WHERE ref=?",
                    (sell_ref,),
                    {sell},
                ),
                ("misplaced", "UPDATE movements SET ref=? WHERE ref=?", (buy_ref, sell_ref), {sell, buy}),
            ]
            for name, query, args, affected in cases:
                with self.subTest(case=name):
                    path = f.path / (name + ".sqlite3")
                    with closing(sqlite3.connect(path)) as copy, copy:
                        source.backup(copy)
                        self.assertEqual(copy.execute(query, args).rowcount, 1)
                    result = subprocess.run(
                        [str(BIN), "audit-c2c"],
                        env={**f.env, "EXCHANGE_DB": str(path)},
                        capture_output=True,
                        text=True,
                        timeout=12,
                    )
                    self.assertNotEqual(result.returncode, 0)
                    rows = [json.loads(line) for line in result.stdout.splitlines()]
                    flags = [r["account"] for r in rows if r["type"] == "difference"]
                    self.assertEqual({r["ad"] for r in flags if "ad_change" in r["checks"]}, affected)
                    self.assertEqual(rows[-1]["summary"]["adDifferences"], len(affected))
        self.assertEqual(self.audit()["summary"]["mismatches"], 0)

    def test_frozen_shop_paid_float_order_keeps_original_price_in_support_chat_and_bond_settlement(self):
        f = self.f
        merchant, owner = self.merchant("托管复核商家")
        buyer, _, _ = self.user("托管复核客户")
        stamp = feed(f, 7.025, 78)
        f.api("/c2c/reference")
        ad = publish(f, merchant, 10150, stamp)["id"]
        quoted = authorize(f, buyer, ad, price="7.13", amount="2", channel="wechat")
        order = take(f, buyer, quoted)["id"]
        f.cmd(buyer, "p2p_step", id=order, step="paid", payerReference="LOCAL-" + order)
        self.read(self.support, order, want=404)
        f.cmd(self.admin, "user_control", target=owner, field="frozen", value=True, reason="核对到账")
        self.assertEqual(f.api("/c2c/market?channel=wechat")["items"], [])
        self.assertEqual(self.read(buyer, order)["state"], "disputed")
        review = f.api("/c2c/reviews?order=" + order, buyer)["items"][0]["seq"]
        room = f.cmd(self.support, "c2c_review_room", review=review, party="buyer")["ticket"]
        f.cmd(buyer, "message", id=room, body="请核对本单微信付款 14.26 元")
        f.cmd(self.support, "message", id=room, body="已按原订单核对参考价")
        dialog = f.api("/tickets/" + room + "/messages", buyer)["messages"]
        self.assertTrue(any(m["body"] == "已按原订单核对参考价" for m in dialog))
        detail = self.read(self.support, order)
        self.assertEqual(
            (detail["floatingPrice"], detail["price"], detail["fiat"]),
            (quoted["floatingPrice"], "7.13", "14.26"),
        )
        proposal = f.cmd(
            self.support,
            "bond_propose",
            order=order,
            review=review,
            quantity="0.25",
            disposition="resolve_release",
            reason="核对原单并从商家担保赔付",
        )["id"]
        f.cmd(self.support, "bond_review", id=proposal, decision="approved", reason="同人复核", want=403)
        nonce = uuid.uuid4().hex
        vote = dict(id=proposal, decision="approved", reason="独立复核已到账凭证")
        settled = f.cmd(self.admin, "bond_review", nonce=nonce, **vote)
        self.assertEqual(f.cmd(self.admin, "bond_review", nonce=nonce, **vote), settled)
        self.assertEqual(self.wallet(buyer), Decimal("2.25"))
        self.assertEqual(self.wallet(merchant, "merchant_bond", field="held"), Decimal("99.75"))
        self.assertEqual(self.read(buyer, order)["floatingPrice"], quoted["floatingPrice"])
        self.assertEqual(self.audit()["summary"]["mismatches"], 0)

    def test_market_sorting_repricing_both_quote_paths_and_paid_order_retains_reviewed_rate(self):
        f = self.f
        m, mid = self.merchant("float-shop")
        b, _, _ = self.user("float-buyer")
        fixed = self.ad(m, "7.25", rails=("bank", "wechat", "alipay"))
        old = feed(f, 7.005, 130)
        self.assertEqual(f.api("/c2c/reference")["reference"]["asOf"], old)
        made = publish(f, m, 10000, old)
        ad = made["id"]
        self.assertEqual(made["price"], "7.01")
        for rail in ("bank", "alipay", "wechat"):
            items = f.api("/c2c/market?channel=" + rail)["items"]
            self.assertEqual([i["id"] for i in items], [ad, fixed])
            self.assertEqual(items[0]["floatingPrice"], made["floatingPrice"])
        page = f.api("/c2c/market?limit=1")
        selected = authorize(f, b, ad, price="7.01", channel="wechat")
        first = take(f, b, selected)
        oid = first["id"]
        self.assertEqual(first["fiat"], "14.02")
        still_open = quote(f, b, "buy", "bank")
        self.assertEqual(still_open["ad"], ad)
        fresh = feed(f, 7.505, 5)
        f.stop()
        f.start()
        self.wait_for(lambda: f.api("/c2c/market?limit=2")["items"][-1]["price"] == "7.51", 20)
        self.assertNotEqual(old, fresh)
        self.assertEqual([i["id"] for i in f.api("/c2c/market?channel=bank")["items"]], [fixed, ad])
        f.api("/c2c/market?limit=1&cursor=" + page["next"], want=422)
        self.assertEqual(quote(f, b, "buy", "alipay")["ad"], fixed)
        before = (self.wallet(m, field="held"), self.terms(m, ad)["quantity"])
        f.api(
            "/command",
            b,
            {**draft(still_open), "floatingPrice": still_open["floatingPrice"]},
            uuid.uuid4().hex,
            want=409,
        )
        take(f, b, selected, want=409)
        self.assertEqual((self.wallet(m, field="held"), self.terms(m, ad)["quantity"]), before)
        detail = self.read(b, oid)
        self.assertEqual(
            (detail["price"], detail["floatingPrice"]), (selected["price"], selected["floatingPrice"])
        )
        f.cmd(b, "p2p_step", id=oid, step="paid", payerReference="LOCAL-" + oid)
        f.release(m, oid)
        self.manage(m, self.terms(m, fixed), "pause")
        q = quote(f, b, "buy", "bank", amount="3")
        self.assertEqual((q["price"], q["floatingPrice"]["asOf"]), ("7.51", fresh))
        nonce = uuid.uuid4().hex
        body = {**draft(q), "floatingPrice": q["floatingPrice"]}
        with second_service(f) as peer, ThreadPoolExecutor(8) as group:
            copies = [group.submit((f if i % 2 else peer).api, "/command", b, body, nonce) for i in range(8)]
            ack = copies[0].result()
            self.assertTrue(all(x.result() == ack for x in copies))
        self.assertEqual(ack["fiat"], "22.53")
        self.assertEqual(self.terms(m, ad)["quantity"], "35")
        self.assertEqual(self.read(b, ack["id"])["floatingPrice"], q["floatingPrice"])
        self.assertEqual(self.read(b, oid)["floatingPrice"]["asOf"], old)
        summary = self.audit()["summary"]
        self.assertEqual(
            [summary[k] for k in ("referenceSamples", "floatingAds", "floatingOrders", "mismatches")],
            [2, 1, 2, 0],
        )

    def test_bid_uses_sellers_funds_mode_switches_and_original_ad_history(self):
        f = self.f
        m, mid = self.merchant("floating-bid")
        b, _, _ = self.user("sell-to-float")
        self.credit(b, 12)
        stamp = feed(f, 7, 10)
        f.api("/c2c/reference")
        ad = publish(f, m, 10250, stamp, side="buy")["id"]
        self.assertEqual(self.terms(m, ad)["price"], "7.18")
        q = quote(f, b, "sell", "bank", amount="5", payment="seller bank")
        ack = f.api(
            "/command",
            b,
            {**draft(q, payment="seller bank"), "floatingPrice": q["floatingPrice"]},
            uuid.uuid4().hex,
        )
        self.assertEqual((ack["fiat"], self.wallet(b, field="held")), ("35.9", 5))
        f.cmd(m, "p2p_step", id=ack["id"], step="paid", payerReference="LOCAL-" + ack["id"])
        f.release(b, ack["id"])
        self.manage(m, self.terms(m, ad), "pause")
        self.manage(m, self.terms(m, ad), "resume", want=409)
        resumed = self.manage(m, self.terms(m, ad), "resume", pricing=rule(10250, stamp))
        self.assertEqual(resumed["price"], "7.18")
        current = self.terms(m, resumed["id"])
        terms = dict(price="7.12", quantity=current["quantity"], minimum="1", maximum="20")
        self.manage(m, current, "edit", want=409, **terms)
        fixed = self.manage(m, current, "edit", pricing={"type": "fixed"}, **terms)
        self.assertNotIn("floatingPrice", self.terms(m, fixed["id"]))
        history = self.detail(m, fixed["id"])["history"]
        self.assertEqual(
            [r.get("floatingPrice", {}).get("basisPoints") for r in history], [None, 10250, 10250, 10250]
        )
        self.assertEqual(self.read(b, ack["id"])["price"], "7.18")
        self.assertEqual(self.audit()["summary"]["mismatches"], 0)

    def test_expired_source_withdraws_only_floating_ads_and_preserves_escrow(self):
        f = self.f
        m, _ = self.merchant("expiry-source")
        b, _, _ = self.user("expiry-buyer")
        fixed = self.ad(m, "7.4")
        feed(f, 7, 220)
        self.assertFalse(f.api("/c2c/reference")["available"])
        f.stop()
        f.start()
        stamp = feed(f, 7, 169)
        self.assertTrue(f.api("/c2c/reference")["available"])
        ad = publish(f, m, 10000, stamp)["id"]
        q = quote(f, b, "buy", "bank")
        f.c2c_reference_status = 503
        self.assertEqual(q["ad"], ad)
        self.wait_for(lambda: [x["id"] for x in f.api("/c2c/market")["items"]] == [fixed], 20)
        self.assertFalse(f.api("/c2c/reference")["available"])
        self.assertEqual(quote(f, b, "buy", "bank")["ad"], fixed)
        f.api("/command", b, {**draft(q), "floatingPrice": q["floatingPrice"]}, uuid.uuid4().hex, want=409)
        f.cmd(b, "p2p_order", ad=ad, channel="bank", quantity="2", want=409)
        self.assertEqual(self.terms(m, ad)["quantity"], "40")
        self.assertEqual(self.audit()["summary"]["mismatches"], 0)

    def test_fixed_ad_can_be_converted_once_by_merchant_without_releasing_or_relocking_inventory(self):
        f = self.f
        m, _ = self.merchant("更改广告类型")
        b, _, _ = self.user("换价前客户")
        fixed = self.ad(m, "7", stock="40")
        old_quote = authorize(f, b, fixed)
        head = self.terms(m, fixed)
        stamp = feed(f, 7.015, 75)
        f.api("/c2c/reference")
        terms = dict(
            action="edit",
            kind="ad_manage",
            id=fixed,
            revision=head["revision"],
            expectedQuantity="40",
            quantity="40",
            minimum="1",
            maximum="20",
            pricing=rule(10000, stamp),
        )
        for invalid in (
            rule(0, stamp),
            rule(100001, stamp),
            {"type": "floating", "basisPoints": 1.25, "asOf": stamp},
        ):
            f.api("/command", m, {**terms, "pricing": invalid}, uuid.uuid4().hex, want=422)
        f.api("/command", m, {**terms, "pricing": rule(10000, stamp - 60)}, uuid.uuid4().hex, want=409)
        before = (self.wallet(m), self.wallet(m, field="held"))
        n = uuid.uuid4().hex
        with second_service(f) as peer, ThreadPoolExecutor(6) as pool:
            jobs = [pool.submit((peer if i % 2 else f).api, "/command", m, terms, n) for i in range(6)]
            ack = jobs[0].result()
            self.assertTrue(all(j.result() == ack for j in jobs))
        new = ack["id"]
        self.assertNotEqual(fixed, new)
        self.assertEqual(ack["price"], "7.02")
        take(f, b, old_quote, want=409)
        self.assertEqual((self.wallet(m), self.wallet(m, field="held")), before)
        self.assertEqual(self.detail(m, new)["history"][0]["holdDelta"], "0")
        newer = feed(f, 7.016, 1)
        f.stop()
        f.start()
        self.assertEqual(f.api("/c2c/reference")["reference"]["asOf"], newer)
        self.manage(
            m,
            self.terms(m, new),
            "edit",
            quantity="40",
            minimum="1",
            maximum="20",
            pricing=rule(10000, newer),
            want=422,
        )
        self.assertEqual(self.terms(m, new)["revision"], 2)
        self.assertEqual(self.audit()["summary"]["mismatches"], 0)

    def test_public_provider_future_missing_and_nonpositive_prices_do_not_become_bookable_samples(self):
        f = self.f
        m, _ = self.merchant("参考行情失联")
        existing = self.ad(m, "7.1")
        for provider in (
            {"tether": {"cny": 7, "last_updated_at": int(time.time()) + 3600}},
            {"tether": {"cny": 0, "last_updated_at": int(time.time())}},
            {"tether": {"cny": 7}},
            {"bitcoin": {"cny": 7, "last_updated_at": int(time.time())}},
        ):
            f.c2c_reference_status = 200
            f.c2c_reference = provider
            f.stop()
            f.start()
            response = f.api("/c2c/reference")
            self.assertFalse(response["available"])
            self.assertIsNone(response["reference"])
        f.c2c_reference_status = 302
        f.c2c_reference = {"tether": {"cny": 7.02, "last_updated_at": int(time.time())}}
        f.stop()
        f.start()
        self.assertIsNone(f.api("/c2c/reference")["reference"])
        self.assertEqual([a["id"] for a in f.api("/c2c/market")["items"]], [existing])
        self.assertEqual(self.audit()["summary"]["referenceSamples"], 0)

    def test_committed_partial_price_batch_resumes_after_restart_without_reordering_or_moving_funds(self):
        f = self.f
        merchant, _ = self.merchant("调价恢复商户")
        buyer, _, _ = self.user("调价恢复客户")
        first = feed(f, 7, 110)
        f.api("/c2c/reference")
        ads = [publish(f, merchant, 10000, first)["id"] for _ in range(3)]
        original = authorize(f, buyer, ads[2], price="7")
        held = self.wallet(merchant, field="held")
        f.stop()
        try:
            new = feed(f, 7.52, 1)
            # Seed the precise committed state between two worker transactions.
            with closing(sqlite3.connect(f.db)) as db, db:
                db.execute(
                    "INSERT INTO c2c_price_samples VALUES(?,752000000,'configured',unixepoch())", (new,)
                )
                seq = db.execute("SELECT seq FROM c2c_float_ads WHERE ad=?", (ads[0],)).fetchone()[0]
                db.execute("UPDATE c2c_float_ads SET applied=? WHERE seq=?", (new, seq))
                db.execute("UPDATE c2c_float_dispatch SET after_seq=? WHERE sample=?", (seq, new))
                self.assertEqual(
                    db.execute("SELECT id FROM c2c_executable_ads WHERE active=1").fetchall(), [(ads[0],)]
                )
        finally:
            f.start()
        self.wait_for(lambda: len(f.api("/c2c/market?channel=bank")["items"]) == 3, 15)
        items = f.api("/c2c/market?channel=bank")["items"]
        self.assertEqual(
            [(i["id"], i["price"], i["floatingPrice"]["asOf"]) for i in items],
            [(ad, "7.52", new) for ad in ads],
        )
        take(f, buyer, original, want=409)
        self.assertEqual(self.wallet(merchant, field="held"), held)
        with closing(sqlite3.connect(f.db)) as db:
            self.assertEqual(db.execute("SELECT count(*) FROM c2c_float_dispatch").fetchone(), (0,))
            self.assertEqual(db.execute("SELECT count(*) FROM c2c_ad_changes").fetchone(), (3,))
        self.assertEqual(self.audit()["summary"]["mismatches"], 0)
