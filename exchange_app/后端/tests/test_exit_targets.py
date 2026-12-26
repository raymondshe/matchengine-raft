"""Signed net/ROI trigger estimates, ordinary fixed exits, real private books and receipts."""

import sqlite3
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from copy import deepcopy
from decimal import Decimal as D
from uuid import uuid4

from test_c2c_express import ExpressCase
from test_email_security import new_device
from test_ledger_recovery import command
from test_perp_calculator import PATH, closing_spec
from test_position_exits import leg


class Targets(ExpressCase):
    sandbox = True

    def setUp(self):
        super().setUp()
        self.a, self.uid, self.creds = self.user("target-long")
        self.b, _, _ = self.user("target-short")
        self.c, _, _ = self.user("target-book")
        for t in (self.a, self.b, self.c):
            self.f.cmd(t, "sandbox_fund")
            self.move(t, "futures", 200)
        self.mark(100)
        self.fees = self.f.cmd(
            self.admin,
            "set_trade_fees",
            venue="perp",
            symbol="SOL",
            makerPpm=200,
            takerPpm=500,
            expected="0",
        )
        self.post(self.a, "buy", 1, 100)
        self.post(self.b, "sell", 1, 100)
        self.lot = self.f.api("/positions/risk?symbol=SOLUSDT", self.a)["selected"][
            "id"
        ]

    def post(self, t, side, q, p, **kw):
        return self.order(t, side, q, p, sym="SOL", venue="perp", leverage=10, **kw)

    def mark(self, p):
        self.f.prices["SOL"] = p
        self.wait_for(
            lambda: (
                (self.f.api("/market?venue=perp&symbol=SOL")["mark"] or {}).get("price")
                == str(p)
            ),
            38,
        )

    def quote(
        self, which="takeProfit", target="2", mode="net", t=None, want=200, **extra
    ):
        spec = (
            closing_spec(
                self.lot,
                triggerLeg=which,
                triggerSource="mark",
                targetMode=mode,
                target=target,
            )
            | extra
        )
        r = self.f.api(PATH, t or self.a, spec, want=want)
        if want == 200:
            e = r["triggerEstimate"]
            self.assertEqual(e["terms"]["trigger"], r["exit"])
            self.assertEqual(e["terms"]["net"], r["net"])
            self.assertEqual(e["terms"]["expiresMs"] - r["serverMs"], 120000)
            return e
        return r

    def body(self, *estimates, **extra):
        out = dict(
            kind="position_exit",
            strategy="targetFixed",
            workingType="mark",
            symbol="SOL",
            contract=self.lot,
            feeRevision=self.fees["revision"],
            sizeMode="all",
            takeProfit=None,
            stopLoss=None,
            triggerEstimates={},
        )
        for e in estimates:
            q = e["terms"]
            out["triggerEstimates"][q["leg"]] = e
            out[q["leg"]] = leg(q["trigger"])
        return out | extra

    def send(self, v, t=None, nonce=None, want=200):
        return self.f.api("/command", t or self.a, v, nonce or uuid4().hex, want=want)

    def plan(self, oid, who=None, scope=""):
        return self.f.api("/positions/exits?id=" + oid + scope, who or self.a)["items"][
            0
        ]

    def test_two_legs_same_nonce_fill_fee_and_history(self):
        tp = self.quote(sizeMode="quantity", size="0.4")
        sl = self.quote("stopLoss", "-10", "roi", sizeMode="quantity", size="0.4")
        self.assertEqual(sl["terms"]["targetNet"], "-0.4")
        self.assertEqual(tp["terms"]["trigger"], "105.06")
        v = self.body(tp, sl, sizeMode="fixed", quantity="0.4", followPosition=True)
        n = uuid4().hex
        with ThreadPoolExecutor(max_workers=3) as pool:
            results = list(pool.map(lambda _: self.send(v, nonce=n), range(3)))
        ack = results[0]
        self.assertEqual(results, [ack] * 3)
        self.assertEqual(ack["strategy"], "fixed")
        self.assertEqual(
            ack["triggerEstimates"],
            {"takeProfit": tp["terms"], "stopLoss": sl["terms"]},
        )
        self.assertEqual(
            self.f.api("/positions/exits/receipt", self.a, v, n)["item"], ack
        )
        self.assertEqual(self.plan(ack["id"])["state"], "armed")
        self.f.api("/positions/exits?scope=platform", self.support, want=403)
        self.assertFalse(
            self.f.api("/positions/exits?id=" + ack["id"], self.c)["items"]
        )
        self.post(self.c, "buy", "0.4", "105.06")
        before = self.wallet(self.a, "futures")
        self.mark(106)
        r = self.plan(ack["id"])
        self.assertEqual((r["leg"], r["order"]["filled"]), ("takeProfit", "0.4"))
        self.assertEqual(
            r["triggerEstimates"],
            self.plan(ack["id"], self.admin, "&scope=platform")["triggerEstimates"],
        )
        self.assertEqual(
            self.wallet(self.a, "futures"), before + D("4") + D(tp["terms"]["net"])
        )
        self.assertEqual(self.send(v, nonce=n), ack)
        for audit in (
            "audit-wallets",
            "audit-trade-fees",
            "audit-perp-closes",
            "audit-exit-coverage",
        ):
            self.f.cli(audit)

    def test_short_break_even_stop_and_manual_limit_keep_spread(self):
        self.mark(98)
        sl = self.quote("stopLoss", "0", t=self.b)
        self.assertEqual(sl["terms"]["trigger"], "99.95")
        v = self.body(sl, takeProfit=leg(94, 93), priceProtect=True, ruleRevision="0")
        ack = self.send(v, self.b)
        p = self.plan(ack["id"], self.b)
        self.assertEqual(p["takeProfit"]["price"], "93")
        self.assertEqual(p["exitProtection"]["revision"], "0")
        self.assertEqual(p["triggerEstimates"]["stopLoss"]["net"], "0.000025")
        self.post(self.c, "sell", 1, "99.95")
        self.mark(100)
        self.assertEqual(self.plan(ack["id"], self.b)["order"]["filled"], "1")

    def test_invalid_modes_risk_direction_and_privacy(self):
        self.quote("stopLoss", "0", want=422)
        self.quote("takeProfit", "-1", want=422)
        self.quote("stopLoss", "-9.9", want=422)
        self.quote("stopLoss", "-20", want=422)
        self.quote(t=self.c, want=422)
        self.quote(t=self.admin, want=422)
        self.quote(exitRole="maker", want=422)
        self.quote(mode="price", want=422)
        self.quote(triggerSource="bad", want=422)
        self.quote(which="trailing", want=422)
        self.mark(103)
        self.assertEqual(self.quote("stopLoss", "0")["terms"]["trigger"], "100.06")
        self.quote("stopLoss", "0", triggerSource="contract", want=422)

    def test_tampering_expiry_and_wrong_source_cannot_replace_previous_plan(self):
        old = self.send(self.body(self.quote()))
        v = self.body(
            self.quote("stopLoss", "-1"), replace=old["id"], expectedLatest=old["id"]
        )
        for k, value in (
            ("trigger", "96"),
            ("net", "0"),
            ("closeable", "3"),
            ("atMs", 1),
            ("atMs", 2**63 - 1),
            ("atMs", -(2**63)),
            ("target", "-1.001"),
            ("exitFee", "0"),
            ("roi", "0"),
        ):
            modified = deepcopy(v)
            modified["triggerEstimates"]["stopLoss"]["terms"][k] = value
            self.send(modified, want=422)
        for extra in [
            dict(strategy="fixed"),
            dict(strategy="trailing"),
            dict(triggerEstimates={}),
            dict(triggerEstimates=None),
            dict(workingType="contract"),
            dict(stopLoss=leg(95)),
            dict(stopLoss=leg(v["stopLoss"]["trigger"], 97)),
            dict(sizeMode="fixed", quantity="1"),
            dict(feeRevision="0"),
        ]:
            self.send(v | extra, want=422)
        bad = deepcopy(v)
        bad["triggerEstimates"]["stopLoss"]["stamp"] = "f" * 64
        self.send(bad, want=422)
        self.send(v, self.b, want=422)
        self.assertEqual(self.plan(old["id"])["state"], "armed")
        replacement = self.send(v)
        self.assertEqual(self.plan(old["id"])["state"], "replaced")
        self.send(v, want=422)
        self.assertEqual(self.plan(replacement["id"])["state"], "armed")

    def test_revalidate_partial_reservation_opposing_margin_and_fee_revision(self):
        v = self.body(
            self.quote(target="0.2", sizeMode="quantity", size="0.1"),
            sizeMode="fixed",
            quantity="0.1",
        )
        self.post(self.a, "sell", "0.25", 108, contract=self.lot, intent="close")
        self.send(v, want=422)
        current = self.body(self.quote())
        self.assertEqual(
            current["triggerEstimates"]["takeProfit"]["terms"]["quantity"], "0.75"
        )
        proposal = self.f.api(
            "/positions/margin?contract=" + self.lot + "&direction=add&amount=1", self.b
        )["proposal"]
        self.f.cmd(
            self.b,
            "position_margin",
            contract=self.lot,
            direction="add",
            amount="1",
            quote=proposal["quote"],
        )
        self.send(current, want=422)
        fresh = self.body(self.quote())
        policy = self.f.cmd(
            self.admin,
            "set_trade_fees",
            venue="perp",
            symbol="SOL",
            makerPpm=200,
            takerPpm=501,
            expected=fresh["feeRevision"],
        )
        self.send(fresh, want=422)
        self.send(fresh | dict(feeRevision=policy["revision"]), want=422)

    def test_canonical_amount_receipt_retention_and_independent_audit(self):
        self.mark(102)
        take = self.quote(target="004.00")
        stop = self.quote("stopLoss", "-0.0")
        self.assertEqual([e["terms"]["target"] for e in (take, stop)], ["4", "0"])
        ack = self.send(self.body(take, stop))
        r = self.f.api("/staff/positions/exit-coverage/audit", self.admin)
        self.assertEqual(
            (r["targetPlans"], r["targetDifferences"], r["mismatches"]), (1, 0, 0)
        )
        self.f.api("/staff/positions/exit-coverage/audit", self.support, want=403)
        clone = self.f.path / "check.sqlite3"
        with (
            closing(sqlite3.connect(self.f.db)) as source,
            closing(sqlite3.connect(clone)) as db,
        ):
            source.backup(db)
            with self.assertRaises(sqlite3.IntegrityError):
                db.execute(
                    "UPDATE commands SET result=json_set(result,'$.triggerEstimates.stopLoss.net','999') WHERE json_extract(result,'$.id')=?",
                    (ack["id"],),
                )
            with self.assertRaises(sqlite3.IntegrityError):
                db.execute(
                    "DELETE FROM commands WHERE json_extract(result,'$.id')=?",
                    (ack["id"],),
                )
            db.rollback()
            db.execute(
                "UPDATE exit_plans SET low_trigger=low_trigger-1000000 WHERE id=?",
                (ack["id"],),
            )
            db.commit()
        command(self.f, "audit-exit-coverage", db=clone, ok=False)
        # Restore the plan, alter just the recorded estimate then restore its
        # write guard to demonstrate that the archive seal itself detects it.
        with closing(sqlite3.connect(clone)) as db, db:
            db.execute(
                "UPDATE exit_plans SET low_trigger=low_trigger+1000000 WHERE id=?",
                (ack["id"],),
            )
            guard = db.execute(
                "SELECT sql FROM sqlite_schema WHERE name='exit_estimate_keep'"
            ).fetchone()[0]
            db.execute("DROP TRIGGER exit_estimate_keep")
            db.execute(
                "UPDATE commands SET result=json_set(result,'$.triggerEstimates.stopLoss.net','999') WHERE json_extract(result,'$.id')=?",
                (ack["id"],),
            )
            db.execute(guard)
        command(self.f, "audit-exit-coverage", db=clone, ok=False)
        self.assertEqual(command(self.f, "audit-exit-coverage"), r)

    def test_relogin_invalidates_estimate_and_freeze_blocks_new_one(self):
        v = self.body(self.quote(triggerSource="contract"), workingType="contract")
        device = new_device()
        proof = self.f.email_proof("device", self.creds, device)
        t = self.f.api("/login", data=self.creds | proof, device=device)["token"]
        self.send(v, want=401)
        self.f.api("/command", t, v, uuid4().hex, device=device, want=422)
        spec = closing_spec(
            self.lot,
            triggerLeg="takeProfit",
            triggerSource="contract",
            targetMode="net",
            target="2",
        )
        e = self.f.api(PATH, t, spec, device=device)["triggerEstimate"]
        self.f.cmd(
            self.admin,
            "user_control",
            target=self.uid,
            field="frozen",
            value=True,
            reason="测试保护冻结",
        )
        self.f.api(
            "/command",
            t,
            self.body(e, workingType="contract"),
            uuid4().hex,
            device=device,
            want=403,
        )
        self.f.api(PATH, t, spec, device=device, want=403)
