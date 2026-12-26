"""Check the real previous server, its signed sessions, backups, and writer fencing."""

import argparse
import json
import socket
import sqlite3
import subprocess
import uuid
from contextlib import closing
from copy import copy
from pathlib import Path

import fixture
from signed_device import SignedClient


def run(previous, current):
    original = fixture.BIN
    try:
        fixture.BIN = previous
        with fixture.Instance(legacy_lan=True) as f:
            account = dict(
                email=uuid.uuid4().hex + "@migration.test", password=uuid.uuid4().hex
            )
            legacy_token = f.signup(account)["token"]
            legacy = copy(f)
            signer = SignedClient(f)
            signed_account = dict(
                email=uuid.uuid4().hex + "@migration.test", password=uuid.uuid4().hex
            )
            token = signer.api(
                "/register",
                data={**signed_account, **signer.email("register", signed_account)},
            )["token"]
            owner = signer.api("/auth/session", token)["owner"]
            with socket.socket() as s:
                s.bind(("127.0.0.1", 0))
                addr = "127.0.0.1:" + str(s.getsockname()[1])
            other_env = {**f.env, "EXCHANGE_BIND": addr}
            live = subprocess.run(
                [current, "serve"],
                env=other_env,
                capture_output=True,
                text=True,
                timeout=12,
            )
            assert live.returncode and "独占账本" in live.stderr, (
                "previous writer must finish before promotion"
            )
            fixture.BIN = current
            f.stop()
            f.legacy_lan = False
            f.start()
            assert signer.api("/auth/session", token)["owner"] == owner
            assert (
                legacy.api("/auth/session", legacy_token, want=403)["code"]
                == "DEVICE_SIGNATURE_REQUIRED"
            )
            backup = f.path / "promoted.sqlite3"
            with (
                closing(
                    sqlite3.connect(f.db.as_uri() + "?mode=ro", uri=True)
                ) as source,
                closing(sqlite3.connect(backup)) as snapshot,
            ):
                source.backup(snapshot)
            for path in (f.db, backup):
                env = {**other_env, "EXCHANGE_DB": str(path)}
                for mode in ("serve", "serve-lan"):
                    result = subprocess.run(
                        [previous, mode],
                        env=env,
                        capture_output=True,
                        text=True,
                        timeout=8,
                    )
                    assert result.returncode and "账本" in result.stderr, (
                        path.name,
                        mode,
                    )
                check = json.loads(
                    subprocess.check_output([current, "audit-wallets"], env=env)
                )
                assert check["environment"] == "platform" and check["mismatches"] == 0
            # Reopen the independent backup even under the explicit development command.
            restored = copy(f)
            restored.db = backup
            restored.base = "http://" + addr
            restored.env = {**other_env, "EXCHANGE_DB": str(backup)}
            restored.legacy_lan = True
            restored.start()
            try:
                assert restored.api("/health")["deviceSignatureRequired"]
                backed = copy(signer)
                backed.f = restored
                assert backed.api("/auth/session", token)["owner"] == owner
            finally:
                restored.stop()
            print(
                "Previous live writer fenced, prior signed session retained, legacy session retired, two old modes refused both ledgers, restored backup serves signed requests."
            )
    finally:
        fixture.BIN = original


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("previous", type=Path)
    parser.add_argument("current", type=Path)
    args = parser.parse_args()
    run(args.previous.resolve(), args.current.resolve())
