"""Submit and reconcile an uncredited deposit on a private Ethereum chain."""

import sqlite3
from contextlib import ExitStack, closing

from run_dual_reference import browser
from run_insurance_settlements import FundedExchange


def main():
    with ExitStack() as stack:
        lab = FundedExchange(stack)
        f = lab.f
        t = lab.case
        user, uid, account = t.user("check-client")
        addr = lab.address()
        assert f.cmd(user, "address", network="ERC20")["address"].lower() == addr
        txid = lab.transfer(addr, 25)
        assert t.wallet(user) == 0
        browser(f, account, flow="deposit-check", uid=uid, order=txid)
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute(
                "SELECT count(*),json_extract(snapshot,'$.state') FROM support_cases WHERE owner=? AND reference=? AND kind='deposit_check'",
                (uid, "ERC20:USDT:" + txid),
            ).fetchone() == (1, "unmatched")
            assert db.execute(
                "SELECT count(*),sum(amount) FROM deposits WHERE uid=? AND txid=?",
                (uid, txid),
            ).fetchone() == (1, 2500000000)
            assert db.execute(
                "SELECT free FROM wallets WHERE uid=? AND wallet='funding' AND asset='USDT'",
                (uid,),
            ).fetchone() == (2500000000,)
        f.cli("audit-support")
        f.cli("audit-wallets")
        print(
            "Private-chain transfer, single owner credit, original ticket and wallet audits passed."
        )


if __name__ == "__main__":
    main()
