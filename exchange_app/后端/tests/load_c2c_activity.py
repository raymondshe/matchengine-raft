"""Two Rust processes, concurrent C2C customers, private inbox delivery and encrypted recovery."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
import json
import sqlite3
import time
import uuid

from load_market import stats
from run_insurance_settlements import FundedExchange
from test_account_stream import PrivateSocket
from test_c2c_activity import FEED
from test_c2c_ads import AdHelpers
from test_c2c_incoming import second_service
from test_ledger_recovery import command


def check_archive(f):
    key = f.path / "inbox.agekey"
    pin = command(f, "ledger-backup-authority")["authority"]
    recipient = command(f, "ledger-recovery-key", key)["recipient"]
    archive, restore = f.path / "inbox-archive", f.path / "inbox-restore"
    point = command(f, "backup-ledger", recipient, archive)["checkpoint"]["id"]
    proof = command(f, "restore-ledger", archive, pin, key, restore)
    assert (proof["checkpoint"], proof["state"], proof["mismatches"]) == (
        point,
        "review",
        0,
    )
    recovered = restore / "exchange.sqlite3"
    with (
        closing(sqlite3.connect(f.db)) as live,
        closing(sqlite3.connect(recovered)) as copy,
    ):
        for query in (
            "SELECT * FROM c2c_activity_heads ORDER BY uid",
            "SELECT * FROM c2c_party_activity ORDER BY uid,order_id",
            "SELECT * FROM c2c_messages ORDER BY seq",
            "SELECT * FROM wallets ORDER BY uid,wallet,asset",
        ):
            assert live.execute(query).fetchall() == copy.execute(query).fetchall()
        assert (
            copy.execute("SELECT SUM(unread) FROM c2c_activity_heads").fetchone()[0] > 0
        )
        try:
            copy.execute("UPDATE c2c_party_activity SET seen=incoming")
        except sqlite3.IntegrityError:
            pass
        else:
            raise AssertionError("restored order conversations were writable")
    assert command(f, "audit-c2c", db=recovered)["summary"]["activityDifferences"] == 0


def main():
    shops, buyers, rounds = 4, 16, 6
    rails = ("bank", "alipay", "wechat")
    with ExitStack() as stack:
        e = FundedExchange(stack)
        f = e.f
        case = AdHelpers()
        case.f, case.admin = f, e.admin
        sellers, customers = [], []
        for i in range(shops):
            seller, uid, _ = case.user("inbox-merchant-" + str(i))
            e.deposit(seller, 200)
            f.cmd(seller, "merchant_apply")
            f.cmd(
                e.admin,
                "merchant_review",
                target=uid,
                decision="approved",
                required="100",
                reason="本地链入金已确认",
            )
            f.cmd(seller, "merchant_pledge", quantity="100")
            sellers.append((seller, uid, case.ad(seller, "7", stock="24", rails=rails)))
        for i in range(buyers):
            token, uid, _ = case.user("inbox-client-" + str(i))
            customers.append((token, uid))
        peer = stack.enter_context(second_service(f))
        group = [(s, u) for s, u, _ in sellers] + customers
        sockets, latencies, persisted, allowed = (
            [],
            [],
            {},
            {uid: set() for _, uid in group},
        )
        for i, (token, uid) in enumerate(group):
            api, other = (f, peer) if i % 2 else (peer, f)
            baseline = api.api(FEED, token)["accountStream"]["cursor"]
            sock = stack.enter_context(closing(PrivateSocket(other)))
            sock.conn.settimeout(20)
            assert sock.subscribe(sock.proof(api, token), baseline)["event"] == "ready"
            sockets.append([sock, baseline])

        def trade(i, j):
            api, other = (peer, f) if (i + j) % 2 else (f, peer)
            buyer, bid = customers[i]
            seller, sid, ad = sellers[i % shops]
            rail = rails[(i + j) % len(rails)]
            started = time.monotonic_ns()
            oid = api.cmd(buyer, "p2p_order", ad=ad, channel=rail, quantity="1")["id"]
            key = uuid.uuid4().hex
            text = "请核对本单收款资料 " + str(j)
            receipt = other.cmd(seller, "p2p_message", order=oid, body=text, nonce=key)
            assert (
                api.cmd(seller, "p2p_message", order=oid, body=text, nonce=key)
                == receipt
            )
            notice = api.cmd(buyer, "p2p_message", order=oid, body="正在核对本单")[
                "seq"
            ]
            for token, seq, ack in [
                (buyer, receipt["seq"], j % 2 == 0),
                (seller, notice, j % 3 != 2),
            ]:
                if ack:
                    route = "/c2c/inbox/" + oid + "/read"
                    payload = {"through": seq}
                    assert other.api(route, token, payload) == api.api(
                        route, token, payload
                    )
            ref = "LOCAL-" + oid
            api.cmd(buyer, "p2p_step", id=oid, step="paid", payerReference=ref)
            rec = other.api("/c2c/orders/" + oid, seller)
            other.cmd(
                seller,
                "c2c_record_incoming",
                id=oid,
                revision=0,
                reference=ref,
                channel=rail,
                amount="7.00",
                received=rec["created"],
                checked=True,
                source="manual",
            )
            key = uuid.uuid4().hex
            proof = api.release_proof(seller, oid, key)
            args = dict(id=oid, step="release", verification=proof, nonce=key)
            assert api.cmd(seller, "p2p_step", **args) == other.cmd(
                seller, "p2p_step", **args
            )
            return oid, bid, sid, (time.monotonic_ns() - started) / 1e6

        def drain(i):
            token, uid = group[i]
            sock, cursor = sockets[i]
            expected = f.api(FEED, token)["accountStream"]
            frames = 0
            while cursor != expected["cursor"]:
                msg = sock.next()
                assert (
                    msg["owner"] == uid
                    and msg["event"] == "update"
                    and msg["from"] == cursor
                )
                if "c2cActivity" in msg:
                    changes = msg["c2cActivity"]["changed"]
                    assert (
                        isinstance(changes, list)
                        and {r["id"] for r in changes} <= allowed[uid]
                    )
                    assert "请核对本单收款资料" not in json.dumps(
                        msg, ensure_ascii=False
                    )
                cursor = msg["cursor"]
                frames += 1
            sockets[i][1] = cursor
            p = peer.api("/c2c/inbox?scope=unread&limit=50", token)
            assert p["owner"] == uid and p["summary"] == expected["c2cActivity"]
            assert p["summary"]["unreadChats"] == len(p["items"]) and p["next"] is None
            assert all(
                x["unread"] and x["state"] == "filled" and x["id"] in allowed[uid]
                for x in p["items"]
            )
            persisted[uid] = p
            return frames

        frames = 0
        started = time.perf_counter()
        with ThreadPoolExecutor(len(group)) as pool:
            for j in range(rounds):
                for oid, bid, sid, elapsed in pool.map(
                    lambda i: trade(i, j), range(buyers)
                ):
                    allowed[bid].add(oid)
                    allowed[sid].add(oid)
                    latencies.append(elapsed)
                frames += sum(pool.map(drain, range(len(group))))
        duration = time.perf_counter() - started
        assert sum(len(p["items"]) for p in persisted.values()) == 80
        for i, (token, uid) in enumerate(group):
            assert persisted[uid]["summary"]["unreadChats"] == (8 if i < shops else 3)
            if i < shops:
                assert case.wallet(token, "merchant_bond", field="held") == 100
            else:
                assert case.wallet(token) == rounds
        f.stop()
        f.start()
        for token, uid in group:
            assert f.api("/c2c/inbox?scope=unread&limit=50", token) == persisted[uid]
        assert case.audit()["summary"]["mismatches"] == 0
        assert command(f, "audit-wallets")["mismatches"] == 0
        check_archive(f)
        case.tearDown()
        print(
            json.dumps(
                dict(
                    rustProcesses=2,
                    privateSubscribers=len(sockets),
                    concurrentBuyers=buyers,
                    shops=shops,
                    orders=buyers * rounds,
                    ordersPerRail=buyers * rounds // 3,
                    settledUsdt=buyers * rounds,
                    bondUsdt=shops * 100,
                    uniqueMessages=buyers * rounds * 2,
                    unreadThreadsAcrossAccounts=80,
                    privateFrames=frames,
                    seconds=round(duration, 2),
                    fullOrderFlowMs=stats(latencies),
                    archiveAndLedgerDifferences=0,
                )
            )
        )


if __name__ == "__main__":
    main()
