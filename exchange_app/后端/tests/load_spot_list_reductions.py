"""Concurrent fixed/OPO list amendments on two writers, with fills and private receipt reconciliation."""

from concurrent.futures import ThreadPoolExecutor
from decimal import Decimal
import json
import time
import uuid
from load_market import stats
from test_c2c_incoming import second_service
from test_spot_order_lists import ListFixture, pending


def main():
    owners, waves = 12, 8
    case = ListFixture()
    try:
        case.setUp()
        f = case.f
        users = []
        timings = []
        adjustments = duplicates = takes = 0
        for i in range(owners):
            account, uid, _ = case.user("list-sizing-" + str(i))
            case.credit(account, 350)
            case.move(account, "spot", 350)
            users.append((account, uid))
        case.credit(case.c, 3500)
        case.move(case.c, "spot", 3500)
        with second_service(f) as peer, ThreadPoolExecutor(max_workers=owners) as pool:
            for wave in range(waves):

                def submit(i):
                    stages = []
                    account, uid = users[i]
                    fixed = (wave + i) % 2 == 0
                    writer, reader = (f, peer) if i % 2 else (peer, f)
                    original = case.body(
                        pending("fixed", quantity=".01")
                        if fixed
                        else pending("proceeds"),
                        quantity=".02",
                    )
                    order = writer.api("/command", account, original, uuid.uuid4().hex)[
                        "id"
                    ]
                    path = "/spot/order-lists?id=" + order
                    edits = []
                    retries = 0
                    for leg, size in (
                        [("pending", "0.008"), ("working", "0.015")]
                        if fixed
                        else [("working", "0.015")]
                    ):
                        row = reader.api(path, account)["items"][0]
                        assert row["owner"] == uid
                        body = dict(
                            kind="reduce_spot_list",
                            id=order,
                            leg=leg,
                            remaining=size,
                            expected=row["reductionTerms"],
                        )
                        nonce = uuid.uuid4().hex
                        start = time.perf_counter()
                        receipt = writer.api("/command", account, body, nonce)
                        stages.append((time.perf_counter() - start) * 1000)
                        if (i + wave) % 3 == 0:
                            assert (
                                reader.api("/command", account, body, nonce) == receipt
                            )
                            retries += 1
                        assert receipt["released"] == (
                            "10" if leg == "working" else "0"
                        )
                        edits.append(receipt)
                    assert (
                        reader.api(
                            "/spot/order-lists/" + order + "/reductions", account
                        )["items"]
                        == edits[::-1]
                    )
                    return account, order, uid, fixed, stages, retries

                placed = list(pool.map(submit, range(owners)))
                sold = case.order(
                    case.b, "sell", str(Decimal(owners) * Decimal(".015")), 2000
                )
                assert Decimal(sold["filled"]) == Decimal(".015") * owners
                size = sum(
                    Decimal(".008" if fixed else ".015")
                    for _, _, _, fixed, _, _ in placed
                )
                bought = case.order(case.c, "buy", str(size), 2200)
                assert Decimal(bought["filled"]) == size
                for account, order, uid, fixed, stages, retries in placed:
                    item = peer.api("/spot/order-lists?id=" + order, account)["items"][
                        0
                    ]
                    actual = "0.008" if fixed else "0.015"
                    assert (
                        item["owner"],
                        item["actual"],
                        item["working"]["quantity"],
                        item["state"],
                        item["child"]["filled"],
                    ) == (uid, actual, "0.015", "filled", actual)
                    timings.extend(stages)
                    adjustments += len(stages)
                    duplicates += retries
                    takes += 1
        case.audit_lists(owners * waves)
        for domain in (
            "audit-wallets",
            "audit-spot-settlements",
            "audit-trade-fees",
            "audit-cancel-orders",
        ):
            f.cli(domain)
        print(
            json.dumps(
                dict(
                    owners=owners,
                    writers=2,
                    lists=owners * waves,
                    confirmedAdjustments=adjustments,
                    duplicateReceipts=duplicates,
                    filledTakeProfits=takes,
                    amendment=stats(timings),
                    mismatches=0,
                )
            )
        )
    finally:
        case.doCleanups()


if __name__ == "__main__":
    main()
