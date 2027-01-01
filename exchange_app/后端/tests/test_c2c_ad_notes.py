"""Versioned public terms and private opening messages through the exchange HTTP API."""
import json
import sqlite3
import uuid
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing

from test_c2c_ads import AdHelpers
from test_c2c_offers import authorize, booking, take


class MerchantNotes(AdHelpers):
    def publish(self, token, remarks, greeting, side="sell", **extra):
        fields = dict(side=side, price="7", quantity="50", minimum="1", maximum="10",
                      methods=["bank"], remarks=remarks, autoReply=greeting)
        if not self.sandbox and side == "sell":
            fields["payAccounts"] = {"bank": "收款资料单独保管"}
        return self.f.cmd(token, "c2c_publish_ad", **{**fields, **extra})

    def chat(self, token, order):
        return self.f.api("/c2c/messages?order=" + order, token)["items"]

    def test_selected_terms_replay_unread_edit_and_settlement(self):
        merchant, mid = self.merchant("notes-seller")
        buyer, _, _ = self.user("notes-buyer")
        stranger, _, _ = self.user("notes-stranger")
        terms, reply = "以本单显示的金额为准。\n请核对付款通道。", "已接单。\n如有疑问请在本单留言。"
        ad = self.publish(merchant, "  " + terms.replace("\n", "\r\n"), reply)["id"]
        for path in ("/c2c/market?side=buy", "/c2c/market?side=buy&owner=" + mid):
            page = self.f.api(path)
            self.assertEqual(page["items"][0]["remarks"], terms)
            self.assertNotIn(reply, json.dumps(page, ensure_ascii=False))
        self.assertEqual(self.terms(merchant, ad)["autoReply"], reply)
        self.assertNotIn("autoReply", self.detail(self.admin, ad)["current"])
        self.detail(stranger, ad, want=404)
        quote = authorize(self.f, buyer, ad)
        self.assertEqual(quote["remarks"], terms)
        self.assertNotIn("autoReply", quote)
        stale = authorize(self.f, stranger, ad)
        held = self.wallet(merchant, field="held")
        self.f.cmd(buyer, "p2p_order", ad=ad, channel="bank", quantity="2", remarks=terms, want=422)
        proposal = booking(quote)
        proposal["approved"].pop("remarks")
        self.f.api("/command", buyer, proposal, uuid.uuid4().hex, want=422)
        self.assertEqual(self.wallet(merchant, field="held"), held)
        nonce = uuid.uuid4().hex
        with ThreadPoolExecutor(2) as pool:
            receipts = list(pool.map(lambda _: take(self.f, buyer, quote, nonce=nonce), range(2)))
        self.assertEqual(receipts[0], receipts[1])
        order = receipts[0]["id"]
        self.assertEqual(receipts[0]["offerQuote"]["remarks"], terms)
        self.assertEqual(self.read(self.admin, order)["remarks"], terms)
        message, = self.chat(buyer, order)
        self.assertEqual((message["body"], message["automatic"], message["mine"]), (reply, True, False))
        self.assertTrue(self.chat(merchant, order)[0]["mine"])
        self.f.api("/c2c/messages?order=" + order, stranger, want=422)
        inbox = self.f.api("/c2c/inbox?scope=unread", buyer)
        self.assertEqual(inbox["summary"]["unreadChats"], 1)
        self.assertTrue(inbox["items"][0]["lastMessage"]["automatic"])
        self.assertEqual(self.f.api("/c2c/inbox?scope=unread", merchant)["items"], [])
        self.f.api("/c2c/inbox/" + order + "/read", buyer, {"through": message["seq"]})
        self.f.cmd(buyer, "p2p_message", order=order, body="已核对", automatic=True)
        self.assertNotIn("automatic", self.chat(merchant, order)[1])
        self.assertEqual(self.f.api("/c2c/inbox?scope=unread", merchant)["summary"]["unreadChats"], 1)
        updated = self.edit(merchant, self.terms(merchant, ad), remarks="新版交易说明", autoReply="新版开场")["id"]
        take(self.f, stranger, stale, want=409)
        later = self.detail(merchant, updated)
        self.assertEqual([(v["remarks"], v["autoReply"]) for v in later["history"]], [("新版交易说明", "新版开场"), (terms, reply)])
        self.assertEqual(self.read(buyer, order)["remarks"], terms)
        self.f.cmd(buyer, "p2p_step", id=order, step="paid", payerReference="bank-notes-test")
        release = uuid.uuid4().hex
        self.f.cmd(merchant, "p2p_step", id=order, step="release", nonce=release,
                   verification=self.f.release_proof(merchant, order, release))
        self.assertEqual(self.wallet(buyer), 2)
        self.assertEqual(self.read(buyer, order)["state"], "filled")
        self.assertEqual(self.chat(buyer, order)[0]["body"], reply)
        report = self.audit()["summary"]
        self.assertEqual((report["reviewedMerchantTerms"], report["merchantGreetings"], report["mismatches"]), (1, 1, 0))

    def test_express_buy_ad_long_terms_and_manual_response_deadline(self):
        merchant, _ = self.merchant("notes-maker-buy")
        seller, _, _ = self.user("notes-taking-seller")
        self.credit(seller, 6)
        remarks = "💬" * 1200
        reply = "本商家已收到卖单"
        self.publish(merchant, remarks + "字", reply, side="buy", want=422)
        self.publish(merchant, "含\x00控制字", reply, side="buy", want=422)
        self.publish(merchant, remarks, reply, side="buy")
        preview = dict(amount="2", unit="USDT", side="sell", channel="bank", payment="本单卖家收款资料")
        q = self.f.api("/c2c/express/quote", seller, preview)["quote"]
        self.assertEqual(q["remarks"], remarks)
        self.place(seller, q, payment=preview["payment"], want=422)
        self.place(seller, q, remarks="已了解", payment=preview["payment"], want=422)
        result = self.place(seller, q, remarks=remarks, payment=preview["payment"])
        order = result["id"]
        self.assertEqual(self.wallet(seller, field="held"), 2)
        self.assertEqual(result["remarks"], remarks)
        self.assertEqual(self.read(merchant, order)["remarks"], remarks)
        self.assertEqual(self.chat(seller, order)[0]["body"], reply)
        self.assertTrue(self.chat(merchant, order)[0]["mine"])
        with closing(sqlite3.connect(self.f.db)) as db:
            self.assertEqual(db.execute("SELECT count(*) FROM c2c_human_messages WHERE order_id=?", (order,)).fetchone()[0], 0)
        self.f.cmd(merchant, "p2p_step", id=order, step="paid", payerReference="bank-maker-paid")
        nonce = uuid.uuid4().hex
        self.f.cmd(seller, "p2p_step", id=order, step="release", nonce=nonce,
                   verification=self.f.release_proof(seller, order, nonce))
        self.assertEqual(self.wallet(seller), 4)
        self.assertEqual(self.audit()["summary"]["mismatches"], 0)

    def test_omitted_fields_keep_notes_and_explicit_clear_restores_direct_orders(self):
        merchant, _ = self.merchant("notes-clear")
        buyer, _, _ = self.user("notes-clear-buyer")
        ad = self.publish(merchant, "第一版", "你好")["id"]
        inherited = self.edit(merchant, self.terms(merchant, ad), price="8")["id"]
        self.assertEqual(self.terms(merchant, inherited)["remarks"], "第一版")
        self.manage(merchant, self.terms(merchant, inherited), "pause")
        resumed = self.manage(merchant, self.terms(merchant, inherited), "resume")["id"]
        self.assertEqual(self.terms(merchant, resumed)["autoReply"], "你好")
        greeting_only = self.edit(merchant, self.terms(merchant, resumed), remarks="")["id"]
        order = self.f.cmd(buyer, "p2p_order", ad=greeting_only, quantity="1", channel="bank")["id"]
        self.assertEqual(self.chat(buyer, order)[0]["body"], "你好")
        self.assertNotIn("remarks", self.read(buyer, order))
        cleared = self.edit(merchant, self.terms(merchant, greeting_only), autoReply="")["id"]
        empty = self.f.cmd(buyer, "p2p_order", ad=cleared, quantity="1", channel="bank")["id"]
        self.assertEqual(self.chat(buyer, empty), [])
        self.assertNotIn("remarks", self.market()["items"][0])
        self.assertEqual(self.audit()["summary"]["mismatches"], 0)

    def test_opening_message_and_escrow_roll_back_together(self):
        merchant, _ = self.merchant("notes-outbox")
        buyer, _, _ = self.user("notes-outbox-buyer")
        ad = self.publish(merchant, "版本一", "开场留言")["id"]
        q = authorize(self.f, buyer, ad)
        nonce = uuid.uuid4().hex
        with closing(sqlite3.connect(self.f.db)) as db:
            db.execute("CREATE TRIGGER unavailable_chat BEFORE INSERT ON c2c_messages BEGIN SELECT RAISE(ABORT,'chat temporarily unavailable'); END")
            self.f.api("/command", buyer, booking(q), nonce, want=(422, 500))
            for table in ("p2p_orders", "c2c_remarks_approvals", "c2c_messages", "c2c_opening_messages"):
                self.assertEqual(db.execute("SELECT count(*) FROM " + table).fetchone(), (0,))
            self.assertEqual(db.execute("SELECT remaining FROM ads WHERE id=?", (ad,)).fetchone(), (5_000_000_000,))
            db.execute("DROP TRIGGER unavailable_chat")
        order = take(self.f, buyer, q, nonce=nonce)["id"]
        self.assertEqual(self.chat(buyer, order)[0]["body"], "开场留言")
        self.assertEqual(self.audit()["summary"]["mismatches"], 0)
