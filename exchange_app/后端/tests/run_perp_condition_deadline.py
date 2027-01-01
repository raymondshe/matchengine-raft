"""Exercise both sides of a real ten-minute conditional deadline on a disposable ledger."""

import json
import time
from fixture import Instance
from test_platform import PlatformCase


def main():
    c = PlatformCase()
    c.sandbox = True
    with Instance(sandbox=True) as f:
        c.f = f
        token, _, _ = c.user("条件到期")
        f.cmd(token, "sandbox_fund")
        c.move(token, "futures", 200)
        end = (int(time.time()) + 607) * 1000

        def place(trigger):
            return f.cmd(
                token,
                "perp_conditional",
                venue="perp",
                symbol="SOL",
                side="buy",
                direction="above",
                workingType="mark",
                triggerPrice=str(trigger),
                quantity="1",
                leverage=5,
                type="limit",
                price="98",
                timeInForce="GTD",
                goodTillDate=end,
            )["id"]

        def info(oid):
            return f.api("/perp/conditions?id=" + oid, token)["items"][0]

        resting, pending = place(101), place(110)
        print(json.dumps({"expires": end, "accepted": 2}), flush=True)
        time.sleep(10)
        f.prices["SOL"] = 101
        c.wait_for(lambda: info(resting)["state"] == "triggered", 45)
        child = info(resting)["child"]["id"]

        def order():
            return f.api("/orders/receipt?order=" + child, token)["detail"]

        assert order()["goodTillDate"] == end and order()["state"] == "open"
        f.stop()
        f.start()
        assert info(pending)["state"] == "armed" and c.wallet(token, "futures") < 200
        while time.time() < end / 1000:
            time.sleep(min(10, max(0.01, end / 1000 - time.time())))
        c.wait_for(
            lambda: info(pending)["state"] == "expired"
            and order()["state"] == "expired",
            15,
        )
        assert (
            info(pending)["child"] is None
            and info(resting)["child"]["state"] == "expired"
        )
        assert (
            c.wallet(token, "futures") == 200
            and c.wallet(token, "futures", field="held") == 0
        )
        f.cli("audit-perp-conditions")
        f.cli("audit-order-deadlines")
        c.tearDown()
        print(
            json.dumps(
                {
                    "expiredPending": 1,
                    "expiredChild": 1,
                    "releasedUSDT": order()["expiry"]["released"],
                    "delayMs": order()["expiry"]["atMs"] - end,
                }
            ),
            flush=True,
        )


if __name__ == "__main__":
    main()
