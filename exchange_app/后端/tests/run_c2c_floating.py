"""Upgrade a funded C2C ledger, book floating quotes on two workers and restore the original prices."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from pathlib import Path
from unittest.mock import patch
import argparse, json, sqlite3, uuid

from run_insurance_settlements import FundedExchange
from run_express_receiving import trade_after_checkout
from test_c2c_ads import AdHelpers
from test_c2c_floating import feed, publish
from test_c2c_offers import authorize, take
from test_c2c_express_receiving import quote, draft, fields
from test_c2c_incoming import second_service
from test_c2c_payees import change, ref, save
from test_ledger_recovery import command


def run(previous):
    with ExitStack() as stack:
        with patch("fixture.BIN", previous.resolve()), patch("test_ledger_recovery.BIN", previous.resolve()):
            e = FundedExchange(stack, capacity=5)
            f = e.f
            c = AdHelpers()
            c.f = f
            c.admin = e.admin
            merchant, mid, _ = c.user("浮动商行")
            buyer, owner, credentials = c.user("浮动交易客户")
            address = e.deposit(merchant, 220)
            f.cmd(merchant, "merchant_apply")
            f.cmd(
                e.admin,
                "merchant_review",
                target=mid,
                decision="approved",
                required="100",
                reason="隔离链实收担保",
            )
            f.cmd(merchant, "merchant_pledge", quantity="100")
            fixed = c.ad(merchant, "7.2", stock="20", rails=("wechat",))
            original = authorize(f, buyer, fixed, price="7.2", channel="wechat", amount="3")
            historical = take(f, buyer, original)["id"]
            f.cmd(buyer, "p2p_step", id=historical, step="paid", payerReference="LOCAL-" + historical)
            authority = command(f, "ledger-backup-authority")["authority"]
            key = f.path / "key"
            recipient = command(f, "ledger-recovery-key", key)["recipient"]
            oldbackup = f.path / "before"
            command(f, "backup-ledger", recipient, oldbackup)
            rolling = stack.enter_context(second_service(f))
        f.stop()
        f.start()
        oldreview = f.path / "old-review"
        assert command(f, "restore-ledger", oldbackup, authority, key, oldreview)["mismatches"] == 0
        assert command(f, "audit-c2c", db=oldreview / "exchange.sqlite3")["summary"]["floatingOrders"] == 0
        assert "floatingPrice" not in c.read(buyer, historical)
        f.release(merchant, historical)

        first = feed(f, 7.005, 138)
        assert f.api("/c2c/reference")["reference"]["asOf"] == first
        sell = publish(f, merchant, 10000, first, vol="50")["id"]
        oldquote = authorize(f, buyer, sell, amount="10", price="7.01")
        # The older worker shares this same ledger. A direct legacy checkout must roll back.
        before = (c.terms(merchant, sell)["quantity"], c.wallet(merchant, field="held"))
        rolling.cmd(buyer, "p2p_order", ad=sell, quantity="2", channel="bank", want=500)
        assert (c.terms(merchant, sell)["quantity"], c.wallet(merchant, field="held")) == before
        with second_service(f) as peer:
            same = feed(f, 7.006, 66)
            c.wait_for(lambda: peer.api("/c2c/reference")["reference"]["asOf"] == same, 24)
            # The updated reference still gives 7.01. The transaction retains the exact sample reviewed.
            replay = uuid.uuid4().hex
            ack = take(peer, buyer, oldquote, nonce=replay)
            assert ack["floatingPrice"] == oldquote["floatingPrice"] and ack["fiat"] == "70.1"
            first_order = ack["id"]
            assert take(f, buyer, oldquote, nonce=replay) == ack
            with closing(sqlite3.connect(f.db)) as db:
                assert db.execute(
                    "SELECT quoted,accepted FROM c2c_float_orders WHERE order_id=?", (first_order,)
                ).fetchone() == (first, same)
            f.cmd(buyer, "p2p_step", id=first_order, step="paid", payerReference="LOCAL-" + first_order)
            second_quote = quote(peer, buyer, "buy", "alipay", amount="5")
            new = feed(f, 7.65, 1)
            c.wait_for(lambda: f.api("/c2c/reference")["reference"]["asOf"] == new, 24)
            c.wait_for(lambda: c.terms(merchant, sell)["price"] == "7.65", 20)
            blocked = dict(**draft(second_quote), floatingPrice=second_quote["floatingPrice"])
            peer.api("/command", buyer, blocked, uuid.uuid4().hex, want=409)
            assert c.terms(merchant, sell)["quantity"] == "40"
            f.release(merchant, first_order)
            q = quote(f, buyer, "buy", "alipay", amount="5")
            body = dict(**draft(q), floatingPrice=q["floatingPrice"])
            number = uuid.uuid4().hex
            with ThreadPoolExecutor(8) as workers:
                receipts = [
                    workers.submit((f if i % 2 else peer).api, "/command", buyer, body, number)
                    for i in range(8)
                ]
                ack = receipts[0].result()
                assert all(job.result() == ack for job in receipts)
            assert ack["fiat"] == "38.25" and ack["floatingPrice"]["asOf"] == new
            second = ack["id"]
            f.cmd(buyer, "p2p_step", id=second, step="paid", payerReference="LOCAL-" + second)
            f.release(merchant, second)
            bid = publish(f, merchant, 9900, new, side="buy", vol="20")["id"]
            account = save(f, buyer, change("bank", fields=fields("bank", 7)))
            pay = {"payee": ref(account)}
            q = quote(f, buyer, "sell", "bank", amount="4", **pay)
            assert q["ad"] == bid and q["price"] == "7.57"
            ack = peer.api(
                "/command", buyer, {**draft(q, **pay), "floatingPrice": q["floatingPrice"]}, uuid.uuid4().hex
            )
            assert ack["fiat"] == "30.28"
            last = ack["id"]
            f.cmd(merchant, "p2p_step", id=last, step="paid", payerReference="LOCAL-" + last)
            f.release(buyer, last)
        assert c.wallet(buyer) == 14 and c.wallet(buyer, field="held") == 0
        c.move(buyer, "spot", 14)
        assert c.wallet(buyer, "spot") == 14 and c.wallet(merchant, "merchant_bond", field="held") == 100
        assert e.node.token_balance(address) == 220 * 10**6
        assert c.read(buyer, first_order)["floatingPrice"] == oldquote["floatingPrice"]
        c.move(buyer, "futures", 14, source="spot")
        assert c.wallet(buyer, "spot") == 0 and c.wallet(buyer, "futures") == 14
        final_balance = trade_after_checkout(e, buyer, owner, credentials, last)
        summary = c.audit()["summary"]
        assert (
            summary["referenceSamples"],
            summary["floatingAds"],
            summary["floatingOrders"],
            summary["mismatches"],
        ) == (3, 2, 3, 0)
        newbackup = f.path / "after"
        review = f.path / "new-review"
        command(f, "backup-ledger", recipient, newbackup)
        assert command(f, "restore-ledger", newbackup, authority, key, review)["mismatches"] == 0
        copied = review / "exchange.sqlite3"
        assert command(f, "audit-c2c", db=copied)["summary"]["floatingOrders"] == 3
        assert command(f, "audit-wallets", db=copied)["mismatches"] == 0
        for check in ("audit-entry-exits", "audit-perp-closes", "audit-trade-fees"):
            assert command(f, check, db=copied)["mismatches"] == 0
        with closing(sqlite3.connect(f.db)) as live, closing(sqlite3.connect(copied)) as saved:
            for table in (
                "c2c_price_samples",
                "c2c_float_ads",
                "c2c_float_orders",
                "c2c_float_change_rates",
                "ads",
                "p2p_orders",
                "orders",
                "fills",
                "perp_entry_exits",
                "perp_entry_attempts",
                "perp_close_receipts",
                "commands",
                "wallets",
                "movements",
            ):
                assert list(live.execute("SELECT * FROM " + table + " ORDER BY 1,2")) == list(
                    saved.execute("SELECT * FROM " + table + " ORDER BY 1,2")
                )
            assert saved.execute(
                "SELECT count(*) FROM sqlite_schema WHERE tbl_name='c2c_float_orders' AND name GLOB 'ledger_write_guard_*'"
            ).fetchone() == (3,)
            assert not saved.execute("PRAGMA foreign_key_check").fetchall()
        c.tearDown()
        print(
            json.dumps(
                dict(
                    privateDepositUSDT=220,
                    bondUSDT=100,
                    legacyOrders=1,
                    floatingOrders=3,
                    rateSamples=3,
                    unchangedCentQuotePreserved=True,
                    changedCentQuoteRejected=True,
                    concurrentCopies=8,
                    transferredSpotUSDT=14,
                    emailDeviceSwitch=True,
                    limitEntries=2,
                    takeProfitSOL="0.3",
                    manualCloseSOL="0.1",
                    stopLossSOL="0.1",
                    finalFuturesUSDT=final_balance,
                    restores=2,
                    mismatches=0,
                )
            )
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    run(parser.parse_args().previous)
