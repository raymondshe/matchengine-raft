"""Simultaneous duplicate orders from two private writers with creator and guest pagination."""

from concurrent.futures import ThreadPoolExecutor
from decimal import Decimal as D
from threading import Barrier
from time import monotonic

from load_market import stats
from test_c2c_incoming import second_service
from test_invites import Invites, creds, key


def main():
    c = Invites()
    buyers, rounds = 6, 32
    try:
        c.setUp()
        c.book()
        f = c.f
        tokens = [c.b]
        for i in range(1, buyers):
            t = f.signup({**creds("invite-load" + str(i)), "inviteCode": c.code})[
                "token"
            ]
            c.credit(t, 800)
            c.move(t, "spot", 700)
            tokens.append(t)
        trades = buyers * rounds
        c.order(c.s, "sell", D(trades) / 100, 2000)
        nonces = [[key() for _ in range(rounds)] for _ in tokens]
        barrier = Barrier(2 * buyers)
        with second_service(f) as peer, ThreadPoolExecutor(2 * buyers) as pool:

            def submit(i):
                writer = (f, peer)[i % 2]
                durations = []
                ids = []
                barrier.wait(25)
                for nonce in nonces[i // 2]:
                    start = monotonic()
                    result = writer.cmd(
                        tokens[i // 2],
                        "order",
                        side="buy",
                        type="limit",
                        symbol="ETH",
                        quantity=".01",
                        price="2000",
                        venue="spot",
                        nonce=nonce,
                    )
                    durations.append((monotonic() - start) * 1000)
                    assert result["state"] == "filled"
                    ids.append(result["id"])
                return ids, durations

            results = list(pool.map(submit, range(2 * buyers)))
        for i in range(buyers):
            assert results[i * 2][0] == results[2 * i + 1][0]
        assert len({n for batch, _ in results for n in batch}) == trades
        c.verify(trades)

        def pages(read):
            ids = set()
            args = {"limit": 13}
            while True:
                v = read(**args)
                for item in v["items"]:
                    assert item["id"] not in ids
                    ids.add(item["id"])
                if not v["next"]:
                    return ids
                args["before"] = v["next"]

        invited = pages(c.mine)
        assert len(invited) == trades and invited == pages(c.desk)
        all_guests = set()
        for token in tokens:
            ids = pages(lambda t=token, **q: c.view(t, **q))
            assert len(ids) == rounds and not ids.intersection(all_guests)
            all_guests.update(ids)
            assert c.wallet(token, asset="ETH") == rounds * D(".0000004")
        assert invited == all_guests
        assert D(c.mine()["summary"]["totals"][0]["inviter"]) == trades * D(".0000006")
        print(
            "Two services, duplicate submissions",
            trades * 2,
            "unique fills",
            trades,
            "both sides complete",
            stats([x for _, values in results for x in values]),
        )
    finally:
        c.doCleanups()


if __name__ == "__main__":
    main()
