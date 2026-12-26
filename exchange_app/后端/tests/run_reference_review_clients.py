"""Read-only activation rehearsal plus an actual network disconnect past the mark lifetime."""

import sqlite3
from contextlib import closing

from fixture import Instance
from run_dual_reference import browser
from test_dual_reference import EmptyReferences
from test_platform import PlatformCase


def run(restricted):
    with EmptyReferences() if restricted else Instance() as f:
        case = PlatformCase()
        case.f = f
        _, _, account = case.user("quote-reader")
        browser(f, account, flow="source-review", restricted=restricted)
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute(
                "SELECT count(*) FROM sqlite_schema WHERE name='dual_policy'"
            ).fetchone() == (0,)
            assert db.execute("SELECT count(*) FROM contracts").fetchone() == (0,)
            if restricted:
                assert db.execute(
                    "SELECT count(*) FROM perp_reference_quotes"
                ).fetchone() == (0,)
        f.cli("audit-funding")
        f.cli("audit-wallets")


if __name__ == "__main__":
    run(True)
    run(False)
