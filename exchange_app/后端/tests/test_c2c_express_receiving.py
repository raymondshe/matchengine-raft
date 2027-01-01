"""Real express checkouts pin the destination, while legacy sellers choose it at confirmation."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import base64
import json
import sqlite3
import subprocess
import uuid

from test_c2c_ads import AdHelpers
from test_c2c_incoming import second_service
from test_c2c_payees import change, ref, save
from test_email_security import new_device
from test_ledger_recovery import command
from fixture import BIN


def fields(channel, n):
    if channel == "bank":
        return dict(label="测试收款", bank="联调银行", account="622200000000000" + str(n))
    qr = ("https://qr.alipay.com/ExpressFixture" if channel == "alipay" else "wxp://ExpressFixture") + str(n)
    return dict(label="测试收款", account="test-recipient", qr=qr)


def quote(f, token, side, rail, *, device=None, amount="2", want=200, **receiving):
    return f.api(
        "/c2c/express/quote",
        token,
        dict(side=side, unit="USDT", amount=amount, channel=rail, **receiving),
        device=device,
        want=want,
    ).get("quote")


def draft(q, **receiving):
    return dict(
        kind="p2p_order",
        ad=q["ad"],
        channel=q["channel"],
        quantity=q["quantity"],
        expectedPrice=q["price"],
        expressQuote=q["proof"],
        expressReceiving={**q["receiving"], "quoteId": q["id"]},
        **receiving,
    )


def held_state(f, owner, ad):
    with closing(sqlite3.connect(f.db)) as db:
        return (
            db.execute("SELECT remaining FROM ads WHERE id=?", (ad,)).fetchone(),
            list(
                db.execute("SELECT wallet,free,held FROM wallets WHERE uid=? ORDER BY wallet,asset", (owner,))
            ),
            db.execute("SELECT count(*) FROM p2p_orders").fetchone(),
            db.execute("SELECT count(*) FROM c2c_express_approvals").fetchone(),
            db.execute("SELECT count(*) FROM c2c_operations").fetchone(),
        )


class ExpressReceiving(AdHelpers):
    def test_three_rails_change_after_preview_rejects_original_without_reserving_and_preserves_booked_version(
        self,
    ):
        f = self.f
        merchant, mid = self.merchant("有担保的卖方")
        rails = ("alipay", "wechat", "bank")
        methods = {rail: save(f, merchant, change(rail, fields=fields(rail, 1))) for rail in rails}
        ad = f.cmd(
            merchant,
            "ad",
            side="sell",
            price="7",
            quantity="30",
            minimum="1",
            maximum="10",
            methods=list(rails),
            payMethods={k: ref(m) for k, m in methods.items()},
        )["id"]
        for rail in rails:
            with self.subTest(rail=rail):
                buyer, _, _ = self.user("买方-" + rail)
                q = quote(f, buyer, "buy", rail)
                self.assertEqual(
                    q["receiving"], dict(stage="quote", kind="saved", revision=1, listing=ad, edition="1")
                )
                encoded = q["proof"].split(".")[0]
                payload = base64.urlsafe_b64decode(encoded + "=" * (-len(encoded) % 4)).decode()
                for private in (
                    methods[rail]["id"],
                    fields(rail, 1)["account"],
                    fields(rail, 1).get("qr", "bank-account-not-here"),
                ):
                    self.assertNotIn(private, payload + str(q["receiving"]))
                changed = save(
                    f, merchant, change(rail, action="edit", current=methods[rail], fields=fields(rail, 2))
                )
                before = held_state(f, mid, ad)
                number = uuid.uuid4().hex
                f.api("/command", buyer, draft(q), number, want=409)
                self.assertEqual(held_state(f, mid, ad), before)
                missing = f.api("/c2c/operations/receipt", buyer, dict(action="create", target=ad), number)
                self.assertEqual(missing["status"], "missing")
                q = quote(f, buyer, "buy", rail)
                self.assertEqual(q["receiving"]["revision"], 2)
                wrong = draft(q)
                wrong["expressReceiving"]["revision"] = 1
                f.api("/command", buyer, wrong, number, want=422)
                body = draft(q)
                ack = f.api("/command", buyer, body, number)
                self.assertEqual(ack["expressReceiving"], body["expressReceiving"])
                save(f, merchant, change(rail, action="edit", current=changed, fields=fields(rail, 3)))
                detail = self.read(buyer, ack["id"])
                self.assertEqual(detail["express"]["receiving"], ack["expressReceiving"])
                self.assertEqual(detail["receivingMethod"]["revision"], 2)
                self.assertEqual(f.api("/command", buyer, body, number), ack)
                f.cmd(buyer, "p2p_step", id=ack["id"], step="paid", payerReference="LOCAL-" + ack["id"])
                f.release(merchant, ack["id"])
                self.assertEqual(self.wallet(buyer), 2)
        audit = self.audit()["summary"]
        self.assertEqual(
            (
                audit["expressReceivingAtQuote"],
                audit["expressReceivingAtConfirmation"],
                audit["expressReceivingDifferences"],
                audit["mismatches"],
            ),
            (3, 0, 0, 0),
        )

    def test_seller_own_saved_or_typed_destination_is_fixed_and_legacy_price_only_stays_explicit(self):
        f = self.f
        merchant, _ = self.merchant("收购买家")
        ad = self.ad(merchant, "7.13", side="buy", rails=("bank", "wechat"))
        seller, uid, _ = self.user("卖方")
        self.credit(seller, 20)
        saved = save(f, seller, change("bank", fields=fields("bank", 1)))
        bank = quote(f, seller, "sell", "bank", payee=ref(saved))
        self.assertEqual(bank["receiving"]["revision"], 1)
        modified = save(f, seller, change("bank", action="edit", current=saved, fields=fields("bank", 2)))
        before = held_state(f, uid, ad)
        for choice in ({"payment": "another-bank"}, {"payee": ref(saved)}, {"payee": ref(modified)}):
            f.api("/command", seller, draft(bank, **choice), uuid.uuid4().hex, want=409)
            self.assertEqual(held_state(f, uid, ad), before)
        manual = quote(f, seller, "sell", "wechat", payment="本单转入个人测试账户")
        self.assertEqual((manual["receiving"]["stage"], manual["receiving"]["kind"]), ("quote", "manual"))
        f.api("/command", seller, draft(manual, payment="另外的收款账户"), uuid.uuid4().hex, want=409)
        self.assertEqual(held_state(f, uid, ad), before)
        ack = f.api("/command", seller, draft(manual, payment="本单转入个人测试账户"), uuid.uuid4().hex)
        self.assertEqual(self.read(merchant, ack["id"])["payinfo"], "本单转入个人测试账户")
        legacy = self.preview(seller, qty="2", side="sell", rail="bank")
        self.assertEqual(legacy["receiving"]["stage"], "confirmation")
        late = self.place(seller, legacy, payee=ref(modified))
        receipt = self.read(seller, late["id"])["express"]["receiving"]
        self.assertEqual(
            (receipt["stage"], receipt["kind"], receipt["revision"]), ("confirmation", "saved", 2)
        )
        self.assertEqual((self.wallet(seller), self.wallet(seller, field="held")), (16, 4))
        for oid in (ack["id"], late["id"]):
            f.cmd(merchant, "p2p_step", id=oid, step="paid", payerReference="LOCAL-" + oid)
            f.release(seller, oid)
        report = self.audit()["summary"]
        self.assertEqual(
            (
                report["expressReceivingAtQuote"],
                report["expressReceivingAtConfirmation"],
                report["mismatches"],
            ),
            (1, 1, 0),
        )

    def test_private_request_inputs_and_handoff_before_checking_original_receipt(self):
        f = self.f
        merchant, _ = self.merchant("设备切换卖家")
        ad = self.ad(merchant, "7", rails=("bank",))
        buyer, _, credentials = self.user("换机买方")
        quote(f, buyer, "buy", "bank", payment="unneeded", want=422)
        q = quote(f, buyer, "buy", "bank")
        body = draft(q)
        n = uuid.uuid4().hex
        f.api("/command", buyer, {k: v for k, v in body.items() if k != "expressQuote"}, n, want=422)
        new = new_device()
        self.assertEqual(f.api("/login", data=credentials, device=new), {"step": "verify_device"})
        code = f.email_proof("device", credentials, new)
        current = f.api("/login", data={**credentials, **code}, device=new)["token"]
        f.api("/command", buyer, body, n, want=401)
        f.api("/command", current, body, n, want=422, device=new)
        fresh = quote(f, current, "buy", "bank", device=new)
        body = draft(fresh)
        with second_service(f) as peer, ThreadPoolExecutor(8) as pool:
            copies = [
                pool.submit((peer if i % 2 else f).api, "/command", current, body, n, device=new)
                for i in range(8)
            ]
            ack = copies[0].result()
            self.assertTrue(all(job.result() == ack for job in copies))
            other_nonce = uuid.uuid4().hex
            peer.api("/command", current, body, other_nonce, device=new, want=409)
            peer.api("/c2c/operations/receipt", buyer, dict(action="create", target=ad), n, want=401)
            original = peer.api(
                "/c2c/operations/receipt", current, dict(action="create", target=ad), n, device=new
            )
            self.assertEqual(original["item"], ack)
        outsider, _, _ = self.user("无关顾客")
        self.read(outsider, ack["id"], 404)
        self.read(self.support, ack["id"], 404)
        staff = self.read(self.admin, ack["id"])
        self.assertEqual(staff["express"]["receiving"], ack["expressReceiving"])
        self.assertEqual(staff["payinfo"], "")
        self.assertNotIn("private-payout", json.dumps(staff["express"]))
        self.assertEqual(self.audit()["summary"]["mismatches"], 0)

    def test_receiving_proof_audits_historical_order_data_and_fences_an_incomplete_upgrade(self):
        f = self.f
        merchant, _ = self.merchant("对账卖方")
        self.ad(merchant, "7", rails=("bank",))
        buyer, _, _ = self.user("对账买方")
        order = self.place(buyer, self.preview(buyer))["id"]
        self.assertEqual(self.read(buyer, order)["express"]["receiving"]["kind"], "manual")
        with closing(sqlite3.connect(f.db)) as source:
            for field in ("payinfo", "accepted_ms"):
                name = f.path / ("independent-" + field + ".sqlite3")
                with closing(sqlite3.connect(name)) as copied:
                    source.backup(copied)
                    if field == "payinfo":
                        copied.execute(
                            "UPDATE p2p_orders SET payinfo=? WHERE id=?", ("历史收款说明对照样本", order)
                        )
                    else:
                        copied.execute(
                            "UPDATE c2c_express_orders SET accepted_ms=issued_ms+1 WHERE order_id=? AND accepted_ms<>issued_ms+1",
                            (order,),
                        )
                        if not copied.execute("SELECT changes()").fetchone()[0]:
                            copied.execute(
                                "UPDATE c2c_express_orders SET accepted_ms=issued_ms+2 WHERE order_id=?",
                                (order,),
                            )
                    copied.commit()
                audit = subprocess.run(
                    [BIN, "audit-c2c"],
                    env={**f.env, "EXCHANGE_DB": str(name)},
                    capture_output=True,
                    text=True,
                    timeout=20,
                )
                self.assertNotEqual(audit.returncode, 0)
                self.assertEqual(
                    json.loads(audit.stdout.splitlines()[-1])["summary"]["expressReceivingDifferences"], 1
                )
            incomplete = f.path / "incomplete-restore.sqlite3"
            with closing(sqlite3.connect(incomplete)) as copied:
                source.backup(copied)
                copied.execute("DROP TABLE c2c_express_approvals")
                copied.commit()
            self.assertIn("快捷收款核对凭证缺失", command(f, "init-staff", db=incomplete, ok=False))
        self.assertEqual(self.audit()["summary"]["expressReceivingDifferences"], 0)
