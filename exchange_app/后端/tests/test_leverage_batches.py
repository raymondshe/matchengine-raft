"""Authenticated multi-lot USDT elections, rollback, support boundaries and ledger replay."""

import sqlite3
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from copy import deepcopy
from urllib.parse import urlencode

import test_position_margin as margin
from test_c2c_express import ExpressCase
from test_c2c_incoming import second_service
from test_ledger_recovery import command

BASE = "/positions/leverage/batches"


def intent(q):
    t = q["terms"]
    return dict(
        kind="leverage_batch",
        request=t["request"],
        symbol=t["request"]["symbol"],
        id=t["id"],
        quotedMs=t["quotedMs"],
        stamp=q["stamp"],
    )


def key(q):
    return "lv-" + q["terms"]["id"]


class BatchCase(ExpressCase):
    sandbox = True
    user_with_funds = margin.PositionMargin.user_with_funds
    put_mark = margin.PositionMargin.put_mark

    def setUp(self):
        super().setUp()
        self.a, self.uid, self.credentials = self.user("batch-a")
        self.f.cmd(self.a, "sandbox_fund")
        self.move(self.a, "futures", 900)
        self.b, self.other = self.user_with_funds("batch-b")
        self.wait_for(
            lambda: (self.f.api("/market?venue=perp&symbol=SOL")["mark"] or {}).get(
                "fresh"
            )
        )
        self.open_pair("buy", 10)
        self.open_pair("sell", 2)
        self.buy, self.sell = [
            self.lots(i)["items"][0]["contract"] for i in ("long", "short")
        ]

    def open_pair(self, side, lev, size="1"):
        self.order(self.a, side, size, 100, sym="SOL", venue="perp", leverage=lev)
        self.assertEqual(
            self.order(
                self.b,
                "sell" if side == "buy" else "buy",
                size,
                100,
                sym="SOL",
                venue="perp",
                leverage=5,
            )["state"],
            "filled",
        )

    def lots(self, side="all", **kw):
        return self.f.api(
            BASE + "/lots?" + urlencode(dict(side=side, symbol="SOL", **kw)), self.a
        )

    def plan(
        self,
        target=5,
        release=False,
        side="all",
        contracts=None,
        want=200,
        who=None,
        **kw,
    ):
        return self.f.api(
            BASE + "/preview",
            who or self.a,
            dict(
                symbol="SOL",
                target=target,
                release=release,
                side=side,
                contracts=contracts or [],
                **kw,
            ),
            want=want,
        )

    def send(self, q, want=200, server=None, who=None):
        return (server or self.f).api(
            "/command", who or self.a, intent(q), key(q), want=want
        )

    def resolve(self, q, server=None):
        return (server or self.f).api(
            BASE + "/resolve",
            self.a,
            {"id": q["terms"]["id"], "owner": self.uid},
            key(q),
        )

    def history(self, who=None, want=200, **kw):
        return self.f.api(BASE + "?" + urlencode(kw), who or self.a, want=want)

    def audit(self):
        r = self.f.api("/staff/ledger/audit", self.admin)
        self.assertEqual(r["mismatches"], 0, r["issues"])
        return r["leverageBatches"]

    def test_release_first_funds_additions_as_one_operation(self):
        n = self.audit()
        b = self.wallet(self.b, "futures")
        self.move(self.a, "funding", "840", source="futures")
        q = self.plan()
        self.assertEqual(
            (q["terms"]["missing"], q["terms"]["freeAfter"], q["stamp"]),
            ("10", None, None),
        )
        q = self.plan(release=True)
        terms = q["terms"]
        self.assertEqual(
            (terms["freeBefore"], terms["remove"], terms["add"], terms["freeAfter"]),
            ("0", "30", "10", "20"),
        )
        self.assertEqual(self.wallet(self.a, "futures"), 0)
        r = self.send(q)
        self.assertEqual([p["contract"] for p in r["lines"]], [self.sell, self.buy])
        self.assertEqual([p["freeAfter"] for p in r["lines"]], ["30", "20"])
        self.assertEqual(self.wallet(self.a, "futures"), 20)
        self.assertEqual(self.wallet(self.a, "futures", field="held"), 40)
        self.assertEqual(self.wallet(self.b, "futures"), b)
        self.assertEqual(self.audit(), n + 1)
        self.assertEqual(self.resolve(q)["item"], r)
        self.assertEqual(self.send(q), r)
        self.plan(want=422)
        for p in r["lines"]:
            self.assertEqual(
                self.f.api("/positions/margin?contract=" + p["contract"], self.b)[
                    "leverage"
                ],
                5,
            )
        self.f.cli("audit-funding")

    def test_custom_selection_skip_unchanged_and_preserve_pending_close(self):
        close = self.order(
            self.a,
            "sell",
            "0.2",
            104,
            sym="SOL",
            venue="perp",
            intent="close",
            contract=self.buy,
        )["id"]
        r = self.send(self.plan(5, contracts=[self.sell]))
        self.assertEqual(r["lines"][0]["direction"], "keep")
        self.assertIsNone(r["lines"][0]["movement"])
        self.assertEqual(r["freeBefore"], r["freeAfter"])
        q = self.plan()
        self.assertEqual(q["terms"]["skipped"][0]["contract"], self.sell)
        self.assertEqual([x["contract"] for x in self.send(q)["lines"]], [self.buy])
        self.assertEqual(
            next(x for x in self.me(self.a)["orders"] if x["id"] == close)["state"],
            "open",
        )
        self.f.cmd(self.a, "cancel_order", id=close)
        self.audit()

    def test_reject_wrong_selection_user_mark_and_wallet_aba(self):
        for bad in [[self.sell, self.sell], [self.sell] * 33, ["missing"]]:
            self.plan(contracts=bad, want=422)
        self.plan(side="short", contracts=[self.buy], want=422)
        self.plan(4, want=422)
        self.plan(extra=True, want=422)
        outsider, _ = self.user_with_funds("batch-other")
        self.plan(contracts=[self.buy], who=outsider, want=422)
        q = self.plan()
        self.send(q, who=self.b, want=422)
        for field, value in [
            ("release", True),
            ("side", "short"),
            ("target", 3),
            ("contracts", [self.buy]),
        ]:
            changed = deepcopy(q)
            changed["terms"]["request"][field] = value
            self.send(changed, want=422)
        self.move(self.a, "funding", "1", source="futures")
        self.move(self.a, "futures", "1")
        self.send(q, want=422)
        q = self.plan()
        try:
            self.put_mark("SOL", "101")
            self.send(q, want=422)
        finally:
            self.put_mark("SOL", "100")
        self.assertFalse(self.history()["items"])

    def test_changed_scope_fails_and_specific_scope_is_stable(self):
        allq = self.plan()
        self.open_pair("buy", 3)
        self.send(allq, want=422)
        q = self.plan(contracts=[self.buy])
        self.open_pair("buy", 3)
        self.send(q, want=422)
        r = self.send(self.plan(contracts=[self.buy]))
        self.assertEqual(len(r["lines"]), 1)
        self.assertEqual([x["previous"] for x in self.lots("long")["items"]], [3, 3, 5])
        self.audit()

    def test_expiration_rejects_an_unchanged_market_after_one_minute(self):
        q = self.plan()
        self.assertEqual(q["terms"]["expiresMs"] - q["terms"]["quotedMs"], 60000)
        time.sleep(max(0, q["terms"]["expiresMs"] / 1000 - time.time() + 0.05))
        self.assertIn("过期", self.send(q, want=422)["error"])
        self.assertFalse(self.history()["items"])
        fresh = self.plan()
        self.assertEqual(q["terms"]["lines"], fresh["terms"]["lines"])
        self.send(fresh)
        self.audit()

    def test_new_device_requires_new_consent_even_with_the_original_signed_terms(self):
        from test_email_security import new_device

        original = self.send(self.plan())
        q = self.plan(10, True)
        device = new_device()
        token = self.f.api(
            "/login",
            data={
                **self.credentials,
                **self.f.email_proof("device", self.credentials, device),
            },
            device=device,
        )["token"]
        self.send(q, want=401)
        self.f.api("/command", token, intent(q), key(q), device=device, want=422)
        after = self.f.api(BASE, token, device=device)
        self.assertEqual(after["items"], [original])
        self.f.api(BASE, self.a, want=401)
        self.audit()

    def test_freeze_and_cooling_protect_open_positions(self):
        q = self.plan()
        for frozen in [True, False]:
            self.f.cmd(
                self.admin,
                "user_control",
                target=self.uid,
                field="frozen",
                value=frozen,
                reason="联调冻结",
            )
            if frozen:
                self.plan(want=403)
                self.send(q, want=403)
                self.assertEqual(self.resolve(q)["status"], "abandoned")
        raise_q = self.plan()
        c = self.f.api(
            "/trading/cooling/preview", self.a, {"market": "futures", "days": 1}
        )
        self.f.cmd(self.a, "trade_cooling", terms=c["terms"], stamp=c["stamp"])
        self.send(raise_q, want=403)
        self.plan(want=403)
        self.send(self.plan(1))
        self.assertTrue(all(x["previous"] == 1 for x in self.lots()["items"]))
        self.audit()

    def test_final_item_error_rolls_back_first_item_risk_and_wallet(self):
        q = self.plan(release=True)
        original = self.lots()
        with closing(sqlite3.connect(self.f.db)) as db:
            db.execute(
                "CREATE TRIGGER reject_second_item BEFORE INSERT ON leverage_batch_items WHEN NEW.ordinal=1 BEGIN SELECT RAISE(ABORT,'fixture second item');END"
            )
            try:
                self.send(q, want=(422, 500))
            finally:
                db.execute("DROP TRIGGER reject_second_item")
        self.assertEqual(original, self.lots())
        self.assertEqual(self.wallet(self.a, "futures"), 840)
        self.assertFalse(self.history()["items"])
        self.audit()
        self.send(q)
        self.audit()

    def test_parallel_workers_resolve_before_late_command_and_restart(self):
        q = self.plan()
        n = self.audit()
        with second_service(self.f) as peer, ThreadPoolExecutor(max_workers=6) as pool:
            results = list(
                pool.map(
                    lambda i: self.send(q, server=peer if i % 2 else self.f), range(6)
                )
            )
            self.assertTrue(all(r == results[0] for r in results))
            q2 = self.plan(10, True)
            self.assertEqual(self.resolve(q2, peer)["status"], "abandoned")
            self.send(q2, want=422)
            q3 = self.plan(10, True)

            def race(i):
                return (
                    self.resolve(q3, peer) if i % 2 else self.send(q3, want=(200, 422))
                )

            responses = list(pool.map(race, range(6)))
            outcome = self.resolve(q3)
            for i, r in enumerate(responses):
                if i % 2:
                    self.assertEqual(r, outcome)
                elif outcome["item"]:
                    self.assertEqual(r, outcome["item"])
                else:
                    self.assertNotIn("lines", r)
        self.f.stop()
        self.f.start()
        self.assertEqual(self.send(q), results[0])
        self.assertEqual(outcome, self.resolve(q3))
        self.assertEqual(self.audit(), n + 1 + int(bool(outcome["item"])))

    def test_privacy_page_and_support_one_leg_only(self):
        r = self.send(self.plan(release=True))
        r2 = self.send(self.plan(10))
        first = self.history(limit=1)
        self.assertEqual(first["items"], [r2])
        self.assertEqual(self.history(limit=1, before=first["next"])["items"], [r])
        line = r["lines"][0]
        self.assertEqual(
            self.history(
                reference=line["id"], who=self.admin, scope="platform", uid=self.uid
            )["items"],
            [r],
        )
        self.assertEqual(self.history(reference=self.buy)["items"], [r2, r])
        self.assertFalse(self.history(reference=r["id"], who=self.b)["items"])
        self.history(uid=self.uid, want=422)
        self.history(scope="platform", who=self.support, want=403)
        self.history(scope="platform", want=403)
        ticket = self.f.cmd(
            self.a,
            "ticket",
            receipt={"type": "position_leverage", "id": line["id"]},
            body="请核对这一笔杠杆",
        )["id"]
        self.f.cmd(self.support, "claim_ticket", id=ticket)
        card = self.f.api("/tickets/" + ticket + "/messages", self.support)[
            "caseReceipt"
        ]["current"]
        self.assertEqual(card["id"], line["id"])
        self.assertNotIn("freeBefore", card)
        self.assertNotIn("freeAfter", card)
        self.assertNotIn(r["lines"][1]["contract"], str(card))
        self.audit()

    def test_paged_lots_and_selection_across_pages(self):
        for _ in range(11):
            self.open_pair("buy", 3, "0.1")
        first = self.lots()
        self.assertEqual(len(first["items"]), 12)
        last = self.lots(before=first["next"])
        ids = [first["items"][0]["contract"], last["items"][0]["contract"]]
        r = self.send(self.plan(contracts=ids))
        self.assertEqual(set(ids), {x["contract"] for x in r["lines"]})
        self.audit()

    def test_thirty_two_changes_maximum_never_silently_truncates(self):
        for _ in range(30):
            self.open_pair("buy", 10, "0.1")
        q = self.plan(3)
        self.assertEqual(len(q["terms"]["lines"]), 32)
        self.open_pair("sell", 2, "0.1")
        self.send(q, want=422)
        self.plan(3, want=422)
        selected = [r["contract"] for r in q["terms"]["lines"]]
        result = self.send(self.plan(3, contracts=selected))
        self.assertEqual(len(result["lines"]), 32)
        self.assertEqual(self.lots("short")["items"][0]["previous"], 2)
        self.assertEqual(self.history()["items"], [result])
        self.audit()

    def test_losing_lot_needs_addition_even_if_release_is_requested(self):
        initial = self.send(self.plan(5))
        kept = next(item for item in initial["lines"] if item["contract"] == self.sell)
        self.assertEqual(
            (kept["marginBefore"], kept["marginAfter"], kept["movement"]),
            ("50", "50", None),
        )
        self.put_mark("SOL", "88")
        self.wait_for(
            lambda: (
                self.f.api("/positions/margin?contract=" + self.buy, self.a)["mark"][
                    "price"
                ]
                == "88"
            )
        )
        q = self.plan(10, True)
        t = q["terms"]
        self.assertEqual(t["add"], "0.8")
        # The original 50 was retained on the 2x -> 5x raise. At 88 the
        # profitable short must retain 88/200, while the long needs 12 + 8.8.
        self.assertEqual(t["remove"], "49.56")
        self.assertEqual((t["freeBefore"], t["freeAfter"]), ("830", "878.76"))
        self.assertEqual([x["release"] for x in t["lines"]], [True, False])
        r = self.send(q)
        self.assertEqual(
            [(x["side"], x["marginAfter"]) for x in r["lines"]],
            [("short", "0.44"), ("long", "20.8")],
        )
        self.audit()

    def test_closed_lot_invalidates_confirmation_and_preserves_other_lot(self):
        q = self.plan(3)
        pair = dict(sym="SOL", venue="perp", intent="close", contract=self.buy)
        self.order(self.a, "sell", "1", 100, **pair)
        self.order(self.b, "buy", "1", 100, **pair)
        self.send(q, want=422)
        self.assertEqual(self.resolve(q)["status"], "abandoned")
        self.assertEqual([x["previous"] for x in self.lots()["items"]], [2])
        self.assertEqual(self.history()["items"], [])
        self.audit()

    def test_offline_audit_rejects_corrupted_receipts(self):
        r = self.send(self.plan())
        self.audit()
        for i, edit in enumerate(
            [
                "DROP TRIGGER leverage_items_delete;DELETE FROM leverage_batch_items",
                "UPDATE commands SET result='{}' WHERE nonce='lv-" + r["id"] + "'",
                "UPDATE commands SET fingerprint='x' WHERE nonce='lv-" + r["id"] + "'",
            ]
        ):
            path = self.f.path / ("bad-" + r["id"] + str(i) + ".db")
            with (
                closing(sqlite3.connect(self.f.db)) as original,
                closing(sqlite3.connect(path)) as copy,
                copy,
            ):
                original.backup(copy)
                with self.assertRaises(sqlite3.IntegrityError):
                    copy.execute("DELETE FROM leverage_batches")
                copy.executescript(edit)
            command(self.f, "audit-wallets", db=path, ok=False)
