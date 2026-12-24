"""Real public quotes, temporary signed primary ledger, local ERC20 and local matching only."""

import argparse
import json
import os
import sqlite3
import subprocess
from contextlib import ExitStack, closing
from decimal import ROUND_CEILING, ROUND_HALF_UP
from decimal import Decimal as D
from pathlib import Path
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
os.environ.setdefault(
    "EXCHANGE_TEST_SERVER", str(HERE.parent / "target/release/exchange-server")
)
from fixture import BIN
from run_insurance_settlements import FundedExchange
from run_ledger_recovery import handoff, keys
from test_position_leverage import action, plan

SOURCE = "bitget-mexc-usdt-v1"


def browser(f, account, flow="dual-reference", restricted=False, *, uid=None, order=None):
    key, cert = f.path / "tls.key", f.path / "tls.crt"
    subprocess.run(
        [
            "openssl",
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-sha256",
            "-days",
            "1",
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=DNS:localhost,IP:127.0.0.1",
            "-keyout",
            key,
            "-out",
            cert,
        ],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    payload = dict(
        flow=flow,
        restricted=restricted,
        uid=uid,
        order=order,
        admin=f.staff["平台管理员"],
        base=f.base,
        key=str(key),
        cert=str(cert),
        mailbox=str(f.path / "mailbox"),
        customer=account,
        **({"support": f.staff["客服坐席"]} if flow in ("leverage-batch","account-notices","exit-review","fee-costs","spot-basis","spot-gtd","deposit-check") else {}),
    )
    subprocess.run(
        ["node", HERE / "browser_device_flow.cjs"],
        input=json.dumps(payload).encode(),
        timeout=210,
        check=True,
    )


def latest(f, s):
    return f.api("/market?venue=perp&symbol=" + s)


def check(f, s):
    m = latest(f, s)
    mark, index = m["mark"], m["index"]
    assert mark["source"] == index["source"] == m["referenceFeed"]["source"] == SOURCE
    assert mark["atMs"] == index["atMs"]
    path = "/market/references?symbol=" + s
    r = f.api(path + "&at=" + str(mark["atMs"]))
    assert r["next"] is None and r["source"] == SOURCE
    [v] = r["items"]
    scale = D("0.00000001")
    for k, want in [("mark", mark), ("index", index)]:
        x, y = [
            D(v[venue][k]).quantize(scale, ROUND_HALF_UP)
            for venue in ("bitget", "mexc")
        ]
        assert (
            (abs(x - y) * 1000000 / min(x, y)).to_integral_value(ROUND_CEILING)
            == v[k + "Ppm"]
            <= 5000
        )
        assert (
            ((x + y) / 2).quantize(scale, ROUND_HALF_UP) == D(v[k]) == D(want["price"])
        )
    for kind in ["venue-mark", "venue-index"]:
        chart = f.api(
            "/klines?source=" + kind + "&symbol=" + s + "USDT&interval=1s&details=true"
        )
        assert chart["reference"]["source"] == SOURCE and chart["rows"]
    return v


def verify_activation_guards(f):
    shadow = f.path / "missing-activation-protection.sqlite3"
    with closing(sqlite3.connect(f.db)) as db, closing(sqlite3.connect(shadow)) as copy:
        db.backup(copy)
        try:
            copy.execute(
                "UPDATE reference_cutovers SET legacy_ms=legacy_ms+1 WHERE symbol='ETH'"
            )
        except sqlite3.IntegrityError as error:
            assert "fixed legacy price boundary" in str(error)
        else:
            raise AssertionError("unprotected legacy boundary")
        copy.rollback()
        copy.execute("DROP TRIGGER reference_activation_mark_delete")
        copy.commit()
    audit = subprocess.run(
        [BIN, "audit-funding"],
        env=dict(f.env, EXCHANGE_DB=str(shadow)),
        capture_output=True,
        timeout=20,
    )
    assert audit.returncode and "保护规则" in audit.stderr.decode(), audit.stderr
    print("Rejected a changed boundary and a missing archive guard.", flush=True)


def run(web):
    with ExitStack() as stack:
        with patch.dict(os.environ, EXCHANGE_PERP_REFERENCE="dual-v1"):
            lab = FundedExchange(stack)
        f, case = lab.f, lab.case
        assert f.signature_required and f.api("/health")["perpetualSource"] == SOURCE
        policy = f.api("/staff/perp-reference", lab.admin)
        assert policy["state"] == "bound" and policy["source"] == SOURCE
        assert policy["activation"]["boundMs"] == policy["boundMs"]
        assert (
            len(policy["activation"]["quotes"])
            == len(policy["activation"]["legacy"])
            == 4
        )
        assert all(len(v["sha256"]) == 64 for v in policy["activation"]["legacy"])
        a, _, account = lab.trader("dual-long", 300)
        b, _, _ = lab.trader("dual-short", 300)
        old = []
        for sym in ("BTC", "ETH", "BNB", "SOL"):
            case.wait_for(lambda: (latest(f, sym)["mark"] or {}).get("fresh"), 45)
            v = check(f, sym)
            old.append(v)
            fields = dict(venue="perp", sym=sym, leverage=5)
            price = D(v["mark"]).quantize(D(".01"), ROUND_HALF_UP)
            qty = (D(30) / price).quantize(D(".0001"), ROUND_CEILING)
            case.order(a, "buy", qty, price, **fields)
            matched = case.order(b, "sell", qty, price, **fields)
            assert D(matched["filled"]) == qty
            lot = next(row for row in case.me(a)["contracts"] if row["state"] == "open")
            assert lot["symbol"] == sym and lot["unrealized"] is not None
            for target, release in [(3, False), (5, True)]:
                for _ in range(5):
                    q = plan(f, a, lot["id"], target, release)
                    result = f.cmd(a, "position_leverage", **action(q), want=(200, 422))
                    if result.get("target") == target:
                        break
                    assert "已变化" in result.get("error", ""), result
                else:
                    raise AssertionError("quote changed repeatedly")
            fields.update(intent="close", contract=lot["id"])
            case.order(a, "sell", qty, price, **fields)
            assert D(case.order(b, "buy", qty, price, **fields)["filled"]) == qty
            assert (
                case.wallet(a, "futures", field="held")
                == case.wallet(b, "futures", field="held")
                == 0
            )
            print(
                sym,
                "verified both raw quotes and both chart series, opened 5x, changed 3x / 5x, closed.",
                flush=True,
            )
        path = "/market/references?symbol=SOL"
        for extra in ["&before=0", "&limit=51", "&at=10&before=12"]:
            f.api(path + extra, want=422)
        case.wait_for(lambda: len(f.api(path)["items"]) > 1, 45)
        first = f.api(path + "&limit=1")
        second = f.api(path + "&limit=1&before=" + str(first["next"]))
        assert first["items"][0]["atMs"] == first["next"] > second["items"][0]["atMs"]
        with closing(sqlite3.connect(f.db)) as db:
            assert db.execute("select count(*) from deposits").fetchone() == (2,)
        report = f.api("/staff/ledger/audit", lab.admin)
        assert report["mismatches"] == 0
        for cmd in [
            "audit-wallets",
            "audit-funding",
            "audit-insurance",
            "audit-perp-closes",
            "audit-trade-fees",
        ]:
            f.cli(cmd)
        f.env.pop("EXCHANGE_PERP_REFERENCE")
        secure = keys(f)
        f.stop()
        for k in ("default", "unknown"):
            attempt = subprocess.run(
                [BIN, "serve"],
                env=dict(f.env, EXCHANGE_PERP_REFERENCE=k),
                timeout=15,
                capture_output=True,
            )
            assert attempt.returncode and "行情" in attempt.stderr.decode(), (
                attempt.stderr
            )
        handoff(f, *secure)
        assert (
            f.api("/staff/perp-reference", lab.admin)["activation"]
            == policy["activation"]
        )
        assert f.api("/health")["perpetualSource"] == SOURCE
        for row in old:
            assert f.api(
                "/market/references?symbol=" + row["symbol"] + "&at=" + str(row["atMs"])
            )["items"] == [row]
        f.cli("audit-funding")
        print(
            "Signed handoff retains policy and exact historical evidence. Other origins refused.",
            flush=True,
        )
        # Cross-check the funding engine against the exact observed index.
        # Only two resting, non-crossing orders on this disposable book.
        px = D(check(f, "SOL")["mark"])
        size = (D(2100) / px).to_integral_value(ROUND_CEILING)
        resting = []
        for token, side, factor in [(a, "buy", "0.997"), (b, "sell", "1.003")]:
            limit = (px * D(factor)).quantize(D(".01"), ROUND_HALF_UP)
            order = case.order(
                token, side, size, limit, venue="perp", sym="SOL", leverage=10
            )
            resting.append((token, order["id"]))
        funding = "/funding?symbol=SOL"
        case.wait_for(lambda: f.api(funding)["samples"] > 0, 40)
        end = f.api(funding)["endsMs"]
        sample = f.api("/funding/observations?symbol=SOL&end=" + str(end))["items"][0]
        receipt = f.api(path + "&at=" + str(sample["markedMs"]))["items"][0]
        assert receipt["index"] == sample["index"]
        for token, ref in resting:
            f.cmd(token, "cancel_order", id=ref)
        assert (
            case.wallet(a, "futures", field="held")
            == case.wallet(b, "futures", field="held")
            == 0
        )
        f.cli("audit-wallets")
        f.cli("audit-funding")
        print(
            "Resting orders sampled for funding. Exact original paired index matched, both reserves released.",
            flush=True,
        )
        if web:
            browser(f, account)
        # Try a modified copy of one raw observation, with the immutability trigger restored.
        f.stop()
        verify_activation_guards(f)
        with closing(sqlite3.connect(f.db)) as db, db:
            sql = db.execute(
                "SELECT sql FROM sqlite_schema WHERE name='dual_lock_quote'"
            ).fetchone()[0]
            try:
                db.execute("UPDATE dual_quotes SET mx_mark='0.01'")
            except sqlite3.IntegrityError:
                pass
            else:
                raise AssertionError("unprotected quotes")
            db.execute("DROP TRIGGER dual_lock_quote")
            db.execute("UPDATE dual_quotes SET mx_mark='0.01' WHERE symbol='BTC'")
            db.execute(sql)
        broken = subprocess.run(
            [BIN, "audit-funding"], env=f.env, capture_output=True, timeout=20
        )
        assert (
            broken.returncode
            and json.loads(broken.stdout.splitlines()[-1])["referenceDifferences"] > 0
        )
        print("Original quote tampering detected during offline audit.", flush=True)


if __name__ == "__main__":
    args = argparse.ArgumentParser()
    args.add_argument("--web", action="store_true")
    run(args.parse_args().web)
