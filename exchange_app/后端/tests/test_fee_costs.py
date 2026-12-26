"""Signed, owner-scoped, currency-preserving cost statements over real fee journal rows."""

from datetime import date, timedelta
from decimal import Decimal as D
from unittest import TestCase
from urllib.parse import urlencode

import test_bnb_fees as bnb
import test_invites as invites
import test_perp_bnb_fees as futures
import test_xlan as xlan
from test_email_security import new_device
from test_ledger_recovery import command

PATH = "/fees/costs"


def page(f, t, want=200, device=None, **filters):
    return f.api(
        PATH + "?" + urlencode(filters), t, want=want, device=device or f.device
    )


class Costs(TestCase):
    def case(self, cls):
        t = cls()
        self.addCleanup(t.doCleanups)
        t.setUp()
        return t

    def test_receipt_sequence_credits_only_the_member_and_asset(self):
        t = self.case(invites.Invites)
        t.book(5)
        f = t.f
        f.cmd(t.admin, "set_vip_program", expected="0", active=True, version=1)
        f.cmd(t.b, "set_xlan_mode", mode="earn", expected="0")
        t.buy()
        rev = f.api("/fees/xlan", t.b)["revision"]
        f.cmd(t.b, "set_xlan_mode", mode="auto", expected=rev)
        oid = t.buy(".1")
        r = page(f, t.b, days=7, market="spot", asset="ETH")
        self.assertEqual(
            page(
                f,
                t.admin,
                scope="platform",
                uid=t.uid,
                days=7,
                market="spot",
                asset="ETH",
            ),
            r,
        )
        latest, prior = r["items"]
        self.assertEqual(
            (
                latest["xlanRefund"],
                latest["vipRefund"],
                latest["friendRefund"],
                latest["net"],
            ),
            ("0.00002", "0.000004", "0.0000038", "0.0000722"),
        )
        self.assertNotIn(t.hid, str(r))
        self.assertNotIn("inviter", str(r))
        self.assertEqual((prior["xlanDelta"], latest["xlanDelta"]), ("0.05", "-0.04"))
        self.assertEqual(
            (r["summary"]["earned"], r["summary"]["spent"]), ("0.05", "0.04")
        )
        [a] = r["summary"]["currencies"]
        self.assertEqual(
            (
                a["asset"],
                a["count"],
                a["paid"],
                a["friendRefund"],
                a["net"],
                a["makerNet"],
                a["takerNet"],
            ),
            ("ETH", 2, "0.0006", "0.0000288", "0.0005472", "0", "0.0005472"),
        )
        one = page(f, t.b, order=oid)
        self.assertEqual(one["items"], [latest])
        self.assertIsNone(one["filters"]["period"])
        self.assertEqual(page(f, t.b, asset="USDT")["items"], [])
        self.assertEqual(page(f, t.s)["items"], [])  # Maker rate zero
        self.assertEqual(page(t.host, t.h)["items"], [])  # Inviter did not trade
        t.verify(2)

    def test_cursor_holds_prior_totals_and_cannot_cross_owners_filters_or_sessions(
        self,
    ):
        t = self.case(invites.Invites)
        t.book()
        f = t.f
        t.order(t.s, "sell", "0.4", 2000)
        for _ in range(22):
            t.order(t.b, "buy", "0.01", 2000)
        first = page(f, t.b, days=90)
        self.assertEqual(
            (len(first["items"]), first["summary"]["currencies"][0]["count"]), (20, 22)
        )
        cursor = first["next"]
        t.order(t.b, "buy", "0.01", 2000)
        tail = page(f, t.b, days=90, before=cursor)
        self.assertIsNone(tail["summary"])
        self.assertIsNone(tail["next"])
        rows = first["items"] + tail["items"]
        self.assertEqual(len({r["fill"] for r in rows}), 22)
        self.assertEqual(
            sum(D(r["net"]) for r in rows), D(first["summary"]["currencies"][0]["net"])
        )
        self.assertEqual(page(f, t.b, days=90)["summary"]["currencies"][0]["count"], 23)
        for token, filters in [
            (t.b, dict(days=30)),
            (t.b, dict(days=90, market="spot")),
            (t.b, dict(days=90, asset="ETH")),
            (t.s, dict(days=90)),
            (t.admin, dict(days=90, scope="platform", uid=t.uid)),
        ]:
            page(f, token, 422, before=cursor, **filters)
        page(
            f,
            t.b,
            422,
            days=90,
            before=cursor[:-1] + ("a" if cursor[-1] != "a" else "b"),
        )
        device = new_device()
        proof = f.email_proof("device", t.bc, device)
        changed = f.api("/login", data=t.bc | proof, device=device)["token"]
        page(f, t.b, 401, days=90, before=cursor)
        page(f, changed, 422, device, days=90, before=cursor)
        self.assertEqual(
            page(f, changed, 200, device, days=90)["summary"]["currencies"][0]["count"],
            23,
        )

    def test_period_market_asset_access_and_frozen_read_only(self):
        t = self.case(xlan.PlatformCredits)
        t.spot()
        f = t.f
        oid = t.match()
        r = page(f, t.b, days=1)
        day = date.fromisoformat(r["filters"]["period"]["start"])
        self.assertEqual(day.isoformat(), r["filters"]["period"]["end"])
        self.assertEqual(page(f, t.b, end=day - timedelta(days=1))["items"], [])
        self.assertEqual(page(f, t.b, market="margin")["items"], [])
        self.assertEqual(page(f, t.b, symbol="BTC")["items"], [])
        self.assertEqual(page(f, t.b, asset="ETH")["items"], r["items"])
        [a] = page(f, t.s)["summary"]["currencies"]
        self.assertEqual((a["makerNet"], a["asset"]), ("0.1", "USDT"))
        page(f, t.s, 422, order=oid)
        page(f, t.b, 403, uid=t.uid)
        page(f, t.b, 403, scope="platform", uid=t.sid)
        page(f, t.admin, 403)
        page(f, t.agent, 403, scope="platform", uid=t.uid)
        page(f, t.admin, 422, scope="platform", uid="missing")
        f.api(PATH, want=401)
        for invalid in (
            dict(days=0),
            dict(days=91),
            dict(market="all "),
            dict(symbol="SOLUSDT"),
            dict(asset="XLAN"),
            dict(end="2026-02-29"),
            dict(end="2099-01-01"),
            dict(order=oid, days=7),
            dict(before="0.1.2.buy.0"),
            dict(unsupported=1),
        ):
            page(f, t.b, 422, **invalid)
        f.cmd(
            t.admin,
            "user_control",
            target=t.uid,
            field="frozen",
            value=True,
            reason="核对冻结后只读历史",
        )
        self.assertEqual(page(f, t.b, days=1), r)
        t.audit_fees()

    def test_pending_is_separate_and_repricing_cannot_change_pinned_statement(self):
        t = self.case(bnb.BnbFees)
        t.bnb(t.b)
        t.setting(t.b)
        t.delay_rebate()
        oid, _ = t.match("margin:ETH")
        f = t.f
        first = page(f, t.b, market="margin")
        [row] = first["items"]
        self.assertEqual(
            (row["pending"], row["asset"], row["net"], row["paid"]),
            (True, "ETH", None, "0.0001"),
        )
        [a] = first["summary"]["currencies"]
        self.assertEqual(
            (a["pending"], a["provisional"], a["paid"], a["net"]),
            (1, "0.0001", "0", "0"),
        )
        key = {"type": "order", "id": oid}
        ticket = f.cmd(t.b, "ticket", receipt=key, body="请核对这笔逐仓待结算费用")[
            "id"
        ]
        self.assertEqual(
            f.api("/tickets/receipt", t.b, key)["initial"]["feeCosts"], first["summary"]
        )
        # Add settled fee rows while keeping the unresolved conversion in the same snapshot.
        t.order(t.s, "sell", "0.21", 2000)
        for _ in range(21):
            t.order(t.b, "buy", "0.01", 2000)
        all_fees = page(f, t.b)
        self.assertTrue(all_fees["next"])
        self.assertEqual(
            {i["asset"] for i in all_fees["summary"]["currencies"]}, {"ETH", "BNB"}
        )
        t.sql("DROP TRIGGER hold_rebate")
        t.wait_for(
            lambda: (
                t.detail(t.b, oid)["items"][0]["commission"]["bnbDiscount"]["state"]
                == "applied"
            ),
            35,
        )
        page(f, t.b, 422, before=all_fees["next"])
        [final] = page(f, t.b, order=oid)["items"]
        self.assertEqual(
            (final["pending"], final["asset"], final["paid"], final["net"]),
            (False, "BNB", "0.000375", "0.000375"),
        )
        self.assertEqual(page(f, t.b, market="margin", asset="ETH")["items"], [])
        case = f.api("/tickets/" + ticket + "/messages", t.b)["caseReceipt"]
        self.assertEqual(case["initial"]["feeCosts"], first["summary"])
        self.assertEqual(
            case["current"]["feeCosts"], page(f, t.b, order=oid)["summary"]
        )
        self.assertNotIn("feeProof", case["initial"])
        self.assertTrue(f.cmd(t.b, "ticket", receipt=key, body="已确认到账")["reused"])
        f.cli("audit-support")
        t.audit()

    def test_order_only_support_scope_and_sealed_snapshot(self):
        t = self.case(xlan.PlatformCredits)
        t.spot()
        t.choose(t.b, "earn")
        t.match()
        t.choose(t.b, "auto")
        oid = t.match()
        f = t.f
        charged = page(f, t.b, order=oid)["summary"]
        self.assertNotEqual(charged, page(f, t.b)["summary"])
        ref = {"type": "order", "id": oid}
        f.api("/tickets/receipt", t.s, ref, want=422)
        tid = f.cmd(t.b, "ticket", receipt=ref, body="请核对本笔费用")["id"]
        path = "/tickets/" + tid + "/messages"
        self.assertIsNone(f.api(path, t.agent)["caseReceipt"])
        f.cmd(t.agent, "claim_ticket", id=tid)
        f.stop()
        f.start()
        receipt = f.api(path, t.agent)["caseReceipt"]
        for k in ("initial", "current"):
            self.assertEqual(receipt[k]["feeCosts"], charged)
            self.assertNotIn("feeProof", receipt[k])
        page(f, t.agent, 403, scope="platform", uid=t.uid)
        f.cli("audit-support")
        t.sql(
            "UPDATE support_cases SET snapshot=json_set(snapshot,'$.feeCosts.currencies[0].net','9') WHERE ticket=?",
            (tid,),
        )
        self.assertIn("凭证快照待核对", command(f, "audit-support", ok=False))
        f.api("/tickets/receipt", t.b, ref, want=422)
        f.cmd(t.b, "ticket", receipt=ref, body="再次核对", want=422)

    def test_perp_waived_is_not_paid_and_spot_bnb_does_not_offset(self):
        t = self.case(futures.FuturesBnbFees)
        t.fund(t.long, "10.05")
        t.setting(t.long)
        t.post(t.long, "buy", 1)
        t.post(t.short, "sell", 1)
        cid = t.f.api("/positions/risk?symbol=SOLUSDT", t.long)["selected"]["id"]
        t.post(t.maker, "buy", 1, 90)
        oid = t.post(t.long, "sell", 1, 90, intent="close", contract=cid)
        [r] = page(t.f, t.long, order=oid)["items"]
        self.assertEqual(
            (r["market"], r["standardFee"], r["paid"], r["waived"], r["net"]),
            ("perp", "0.045", "0.03", "0.015", "0.03"),
        )
        t.audit()

    def test_multiple_assets_and_fill_time_bnb(self):
        t = self.case(bnb.BnbFees)
        t.bnb(t.b)
        f = t.f
        oid = t.order(t.b, "buy", "0.2", 2000)["id"]
        t.order(t.s, "sell", "0.1", 2000)
        t.setting(t.b)
        t.order(t.s, "sell", "0.1", 2000)
        r = page(f, t.b, order=oid)
        self.assertEqual([i["asset"] for i in r["items"]], ["BNB", "ETH"])
        self.assertEqual(
            {a["asset"]: a["net"] for a in r["summary"]["currencies"]},
            {"ETH": "0.00005", "BNB": "0.0001875"},
        )
        self.assertEqual(page(f, t.b, order=oid, asset="BNB")["items"], [r["items"][0]])
        t.audit()
