"""Private-chain collateral and signed customer, help desk and admin clients."""

import json
import sqlite3
from contextlib import ExitStack, closing

from run_dual_reference import browser
from run_insurance_settlements import FundedExchange
from test_ledger_recovery import command


def run():
    with ExitStack() as stack:
        lab = FundedExchange(stack)
        f, case = lab.f, lab.case
        a, uid, person = lab.trader("batch-trader", 200)
        b, _, _ = lab.trader("other-party", 200)
        for side, lev in [("buy", 10), ("sell", 2), ("buy", 5)]:
            case.order(a, side, "1", "100", venue="perp", sym="SOL", leverage=lev)
            lab.order(b, "sell" if side == "buy" else "buy", 1, 100)
        assert case.wallet(a, "futures") == 120
        browser(f, person, flow="leverage-batch")
        assert case.wallet(b, "futures") == 170
        # Browser sign-in replaced both fixture sessions. Check the original
        # receipt on the stopped, disposable ledger and audit independently.
        f.api("/staff/ledger/audit", lab.admin, want=401)
        f.api("/positions/leverage/batches", a, want=401)
        f.stop()
        audit = command(f, "audit-wallets")
        assert audit["mismatches"] == 0 and audit["leverageBatches"] == 2
        with closing(sqlite3.connect(f.db)) as db:
            receipts = [
                json.loads(row[0])
                for row in db.execute(
                    "SELECT c.result FROM leverage_batches b JOIN commands c ON c.uid=b.uid AND c.nonce=b.nonce WHERE b.uid=? ORDER BY b.seq DESC",
                    (uid,),
                )
            ]
        assert (
            len(receipts) == 2
            and receipts[1]["freeAfter"] == "140"
            and receipts[0]["freeAfter"] == "140"
        )
        assert len(receipts[1]["skipped"]) == 1 and len(receipts[0]["lines"]) == 1
        for cmd in (
            "audit-wallets",
            "audit-funding",
            "audit-support",
            "audit-perp-closes",
        ):
            f.cli(cmd)
        print(
            "Two batches verified against private ERC20 funding, original receipts, other party and support ledger."
        )


if __name__ == "__main__":
    run()
