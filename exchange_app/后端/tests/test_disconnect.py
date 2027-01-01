"""Signed HTTP orders, explicit disconnect scopes and real cancellation workers."""

import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from decimal import Decimal

import test_order_cancellations as bulk
from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
from test_spot_conditions import leg

BASE = "/orders/disconnect"


class Disconnect(ExpressCase):
    def setUp(self):
        super().setUp()
        self.a, self.uid, self.creds = self.user("bulk-owner")
        self.b, self.other, _ = self.user("bulk-counter")
        for token in (self.a, self.b):
            self.credit(token, 6000)
            self.move(token, "spot", 4000)
            self.move(token, "futures", 1000)
            self.credit(token, 2, native=True)
            self.move(token, "spot", 2, "ETH")

    sql = bulk.BulkOrders.sql
    spot_plans = bulk.BulkOrders.spot_plans
    order_state = bulk.BulkOrders.order_state
    amend = bulk.BulkOrders.amend

    def get(self, query="", token=None, want=200):
        return self.f.api(BASE + query, token or self.a, want=want)

    def show(self, gid):
        return self.get("?reference=" + gid)["item"]

    def preview(self, ids, seconds=15, want=200):
        return self.f.api(
            BASE + "/preview", self.a, dict(ids=ids, seconds=seconds), want=want
        )

    def send(self, terms, nonce=None, want=200, who=None):
        return self.f.cmd(
            who or self.a,
            "disconnect_arm",
            **terms,
            nonce=nonce or uuid.uuid4().hex,
            want=want,
        )

    def arm(self, ids, seconds=15):
        return self.send(self.preview(ids, seconds))

    def beat(self, gid, n, want=200, who=None):
        return self.f.api(
            BASE + "/beat", who or self.a, dict(id=gid, beat=n), want=want
        )

    def stop(self, gid, **kw):
        return self.f.cmd(self.a, "disconnect_stop", id=gid, **kw)

    def check(self, guards=1, cancelled=0):
        r = self.get("/audit", self.admin)
        self.assertEqual(
            (r["mismatches"], r["guards"], r["cancelled"]), (0, guards, cancelled), r
        )
        for cmd in ["audit-cancel-orders", "audit-wallets", "audit-support"]:
            self.f.cli(cmd)

    def test_exact_set_amendment_replay_bad_signature_and_stop(self):
        selected = self.order(self.a, "buy", ".1", 1900)["id"]
        unrelated = self.order(self.b, "buy", ".02", 1850)["id"]
        self.f.api(BASE, want=401)
        self.get("?owner=" + self.other, want=422)
        self.get("?scope=platform", want=403)
        self.get("?scope=platform", self.support, 403)
        self.get("/audit", self.a, 403)
        for ids in [
            [],
            [unrelated],
            [selected] * 2,
            [uuid.uuid4().hex for i in range(33)],
        ]:
            self.preview(ids, want=422)
        for n in [0, 1, 14, 301, 99999]:
            self.preview([selected], n, want=422)
        items = self.get("?view=candidates&wallet=spot&symbol=ETH&side=buy")["items"]
        self.assertEqual([r["id"] for r in items], [selected])
        q = self.preview([selected])
        self.send(q, want=422, who=self.b)
        self.send({**q, "terms": dict(q["terms"], seconds=300)}, want=422)
        self.order(self.b, "sell", ".03", 1900)
        self.send(q, want=422)
        q = self.preview([selected], 30)
        nonce = uuid.uuid4().hex
        with ThreadPoolExecutor(4) as p:
            results = list(p.map(lambda _: self.send(q, nonce), range(4)))
        self.assertTrue(all(x == results[0] for x in results))
        gid = results[0]["id"]
        self.preview([selected], want=422)
        self.get("?reference=" + gid, self.b, 422)
        self.assertEqual(
            self.get("?scope=platform&reference=" + gid, self.admin)["item"]["owner"],
            self.uid,
        )
        self.assertTrue(self.get("?view=current")["active"]["renewable"])
        r = self.order_state(selected)
        self.f.cmd(
            self.a,
            "amend_order",
            id=selected,
            venue="spot",
            wallet="spot",
            symbol="ETH",
            price="1800",
            remaining=".05",
            expected={k: r[k] for k in ["revision", "price", "quantity", "remaining"]},
            want=422,
        )
        self.beat(gid, 1, who=self.b, want=422)
        self.beat(gid, 2, want=422)
        time.sleep(1.1)
        reply = self.beat(gid, 1)
        self.assertGreater(reply["deadlineMs"], results[0]["deadlineMs"])
        time.sleep(1.05)
        self.assertEqual(self.beat(gid, 1)["deadlineMs"], reply["deadlineMs"])
        key = uuid.uuid4().hex
        self.assertEqual(self.stop(gid, nonce=key), self.stop(gid, nonce=key))
        self.assertEqual(self.show(gid)["state"], "stopped")
        self.beat(gid, 2, want=422)
        self.assertEqual(self.order_state(selected)["remaining"], "0.07")
        self.amend(selected, ".05", "1800")
        self.assertIsNone(self.get()["active"])
        self.send(q, want=422)
        self.check()

    def test_partial_mixed_market_automatic_repay_and_support_two_processes(self):
        self.credit(self.admin, 2, native=True)
        self.f.cmd(self.admin, "fund_pool", asset="ETH", quantity="2")
        self.move(self.a, "margin:ETH", 1000)
        margin = dict(wallet="margin", sideEffectType="MARGIN_BUY", maxBorrow=".05")
        auto = self.order(self.a, "sell", ".05", 2100, **margin)["id"]
        keep = self.order(
            self.a, "sell", ".05", 2110, autoRepayAtCancel=False, **margin
        )["id"]
        spot = self.order(self.a, "buy", ".1", 1900)["id"]
        fut = self.order(self.a, "sell", ".01", 2090, venue="perp", leverage=5)["id"]
        manual = self.order(self.a, "sell", ".1", 2200)["id"]
        gid = self.arm([spot, fut, auto, keep, manual])["id"]
        self.f.cmd(self.a, "cancel_order", id=manual)
        later = self.order(self.a, "buy", ".01", 1800)["id"]
        self.order(self.b, "sell", ".04", 1900)
        proof = dict(type="disconnect", id=gid)
        self.f.api("/tickets/receipt", self.b, proof, want=422)
        tid = self.f.cmd(self.a, "ticket", receipt=proof, body="帮我核对断线撤单")["id"]
        path = "/tickets/" + tid + "/messages"
        self.assertIsNone(self.f.api(path, self.support)["caseReceipt"])
        self.f.cmd(self.support, "claim_ticket", id=tid)
        with second_service(self.f):
            self.wait_for(lambda: self.get()["active"] is None, 24)
        r = self.show(gid)
        self.assertEqual((r["state"], r["cancelled"]), ("fired", 4))
        rows = {row["id"]: row["result"] for row in r["orders"]}
        self.assertEqual(
            (rows[spot]["released"], rows[spot]["filled"], rows[spot]["remaining"]),
            ("114", "0.04", "0.06"),
        )
        self.assertEqual(rows[auto]["repaid"], "0.05")
        self.assertEqual(rows[keep]["repaid"], "0")
        self.assertFalse(rows[manual]["applied"])
        self.assertEqual(self.order_state(later)["state"], "open")
        self.assertEqual(self.wallet(self.a, "margin:ETH", "ETH"), Decimal(".05"))
        card = self.f.api(path, self.support)["caseReceipt"]
        self.assertEqual(
            (card["initial"]["state"], card["current"]["state"]), ("armed", "fired")
        )
        self.assertEqual(card["current"]["cancelled"], 4)
        self.assertNotIn("binding", str(card))
        self.beat(gid, 1, want=422)
        self.stop(gid, want=422)
        self.check(cancelled=4)

    def test_restart_after_deadline_and_failed_release_cannot_match(self):
        oid = self.order(self.a, "sell", ".1", 2000)["id"]
        live = self.order(self.a, "sell", ".1", 2010)["id"]
        arm = self.arm([oid])
        gid = arm["id"]
        self.sql("""CREATE TRIGGER test_block_release BEFORE INSERT ON movements
           WHEN NEW.reason='断线保护撤单解冻' BEGIN SELECT RAISE(ABORT,'forced rollback'); END""")
        self.f.stop()
        time.sleep(max(0, arm["deadlineMs"] / 1000 - time.time() + 0.12))
        self.f.start()
        self.beat(gid, 1, want=422)
        self.stop(gid, want=422)
        self.assertEqual(self.order_state(oid)["state"], "open")
        self.order(self.b, "buy", ".1", 2010)
        self.assertEqual(self.order_state(live)["state"], "filled")
        self.assertEqual(self.order_state(oid)["filled"], "0")
        self.assertEqual(self.show(gid)["state"], "armed")
        self.sql("DROP TRIGGER test_block_release")
        self.wait_for(lambda: self.show(gid)["state"] == "fired")
        self.assertEqual(self.wallet(self.a, "spot", "ETH", "held"), 0)
        self.check(cancelled=1)
        self.sql("DROP TRIGGER dg_result_lock")
        self.sql("UPDATE disconnect_results SET released=released-1")
        self.assertGreater(self.get("/audit", self.admin)["mismatches"], 0)

    def test_resolution_abandon_and_protective_exclusions(self):
        plan = self.spot_plans()(leg("maker", 1950), leg("market", 2100, 2050))
        self.preview([plan["makerId"]], want=422)
        self.order(self.a, "buy", 1, 100, sym="SOL", venue="perp", leverage=5)
        self.order(self.b, "sell", 1, 100, sym="SOL", venue="perp", leverage=5)
        lot = self.f.api("/positions/risk?symbol=SOLUSDT", self.a)["selected"]["id"]
        close = self.order(
            self.a,
            "sell",
            ".1",
            105,
            sym="SOL",
            venue="perp",
            leverage=5,
            intent="close",
            contract=lot,
        )["id"]
        self.preview([close], want=422)
        oid = self.order(self.a, "buy", ".05", 1800)["id"]
        q = self.preview([oid])
        key = uuid.uuid4().hex

        def resolve(n):
            return self.f.api(
                BASE + "/resolve", self.a, dict(kind="disconnect_arm", **q), n
            )

        self.assertEqual(resolve(key)["status"], "abandoned")
        self.send(q, key, want=409)
        second = uuid.uuid4().hex
        stamp = self.send(q, second)
        self.assertEqual(resolve(second)["item"], stamp)
        self.f.cmd(self.a, "cancel_order", id=oid)
        self.wait_for(lambda: self.show(stamp["id"])["state"] == "finished")
        for other in [close, plan["makerId"]]:
            self.assertEqual(self.order_state(other)["state"], "open")
        self.check()

    def test_authenticated_device_rotation_never_adopts_the_previous_heartbeat(self):
        oid = self.order(self.a, "buy", ".1", 1900)["id"]
        old = self.arm([oid], 60)
        device = uuid.uuid4().hex * 2
        creds = {**self.creds, **self.f.email_proof("device", self.creds, device)}
        fresh = self.f.api("/login", data=creds, device=device)["token"]
        self.f.api(BASE + "/beat", self.a, dict(id=old["id"], beat=1), want=401)
        active = self.f.api(BASE + "?view=current", fresh, device=device)["active"]
        self.assertFalse(active["renewable"])
        self.f.api(
            BASE + "/beat", fresh, dict(id=old["id"], beat=1), want=422, device=device
        )
        stop = self.f.api(
            "/command",
            fresh,
            dict(kind="disconnect_stop", id=old["id"]),
            uuid.uuid4().hex,
            device=device,
        )
        self.assertEqual(stop["state"], "stopped")
        self.assertEqual(
            self.sql("SELECT state FROM orders WHERE id=?", (oid,)), [("open",)]
        )
        self.check()

    def test_bad_ledger_isolated_from_other_expired_owner_and_frozen_owner(self):
        a = self.order(self.a, "buy", ".1", 1900)["id"]
        b = self.order(self.b, "buy", ".1", 1890)["id"]
        first = self.arm([a])
        second = self.send(
            self.f.api(BASE + "/preview", self.b, dict(ids=[b], seconds=15)), who=self.b
        )
        self.sql("""CREATE TRIGGER bad_owner BEFORE INSERT ON movements WHEN NEW.reason='断线保护撤单解冻'
         AND NEW.uid=(SELECT uid FROM disconnect_guards ORDER BY seq LIMIT 1)
         BEGIN SELECT RAISE(ABORT,'isolated fault'); END""")
        time.sleep(max(0, second["deadlineMs"] / 1000 - time.time() + 0.2))
        self.wait_for(
            lambda: (
                self.get("?reference=" + second["id"], self.b)["item"]["state"]
                == "fired"
            ),
            6,
        )
        self.assertEqual(self.show(first["id"])["state"], "armed")
        self.sql("DROP TRIGGER bad_owner")
        self.wait_for(lambda: self.get()["active"] is None)
        c = self.order(self.a, "buy", ".1", 1850)["id"]
        self.arm([c])
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.uid,
            field="frozen",
            value=True,
            reason="保护测试冻结",
        )
        self.wait_for(lambda: self.get()["active"] is None)
        self.assertEqual(self.get()["items"][0]["state"], "finished")
        self.assertEqual(self.order_state(c)["state"], "cancelled")
        self.check(guards=3, cancelled=2)

    def test_scope_paging_and_thirty_two_independent_orders(self):
        ids = [self.order(self.a, "buy", ".01", 1800 + i)["id"] for i in range(33)]
        key = "?view=candidates&wallet=spot&side=buy&symbol=ETH"
        page = self.get(key)
        self.assertEqual([r["id"] for r in page["items"]], list(reversed(ids[1:])))
        self.assertEqual(
            [r["id"] for r in self.get(key + "&before=" + page["next"])["items"]],
            [ids[0]],
        )
        self.preview(ids, want=422)
        for _ in range(20):
            self.stop(self.arm([ids[0]], 60)["id"])
        last = self.arm(ids[1:], 60)
        records = self.get()
        self.assertEqual(len(records["items"]), 20)
        self.assertEqual(len(records["active"]["orders"]), 32)
        self.stop(last["id"])
        self.assertEqual(len(self.get("?before=" + records["next"])["items"]), 1)
        self.assertEqual(self.get(token=self.b)["items"], [])
        self.check(guards=21)
