"""Exercise live public reference data and local matching. Only ephemeral private-chain balances move."""

import json
import os
import subprocess
from contextlib import ExitStack
from decimal import ROUND_CEILING, ROUND_HALF_UP
from decimal import Decimal as D
from pathlib import Path
from unittest.mock import patch

from run_dual_reference import check, latest
from run_insurance_settlements import FundedExchange
from run_ledger_recovery import handoff, keys
from test_leverage_batches import BASE, intent, key


def client_check(samples):
    script = """
    import fs from 'node:fs'
    import assert from 'node:assert/strict'
    import Decimal from 'decimal.js'
    import {batchVerifier} from '../shared/security/leverage-batch.js'
    const data=JSON.parse(fs.readFileSync(0,'utf8'))
    for(const checker of [batchVerifier(),batchVerifier(Decimal)]){
      for(const [q,result] of data){
        assert.ok(checker.preview(q,result.owner,result.request))
        assert.ok(checker.receipt(result,result.owner,q.terms))
      }
    }
    """
    subprocess.run(
        ["node", "--input-type=module", "-e", script],
        input=json.dumps(samples).encode(),
        cwd=Path(__file__).resolve().parents[2] / "前端",
        check=True,
    )


def run():
    with ExitStack() as stack:
        with patch.dict(os.environ, EXCHANGE_PERP_REFERENCE="dual-v1"):
            lab = FundedExchange(stack)
        f, case = lab.f, lab.case
        a, uid, _ = lab.trader("margin-account", 500)
        b, _, _ = lab.trader("matching-trader", 500)
        samples = []
        positions = []
        for sym in ("BTC", "ETH", "BNB", "SOL"):
            case.wait_for(lambda: (latest(f, sym)["mark"] or {}).get("fresh"), 45)
            price = D(check(f, sym)["mark"]).quantize(D(".01"), ROUND_HALF_UP)
            qty = (D(30) / price).quantize(D(".0001"), ROUND_CEILING)
            for side, leverage in [("buy", 10), ("sell", 2)]:
                case.order(
                    a, side, qty, price, venue="perp", sym=sym, leverage=leverage
                )
                assert (
                    D(
                        case.order(
                            b,
                            "buy" if side == "sell" else "sell",
                            qty,
                            price,
                            venue="perp",
                            sym=sym,
                            leverage=5,
                        )["filled"]
                    )
                    == qty
                )
            spec = dict(symbol=sym, side="all", target=5, release=True, contracts=[])
            for _ in range(5):
                q = f.api(BASE + "/preview", a, spec)
                r = f.api("/command", a, intent(q), key(q), want=(200, 422))
                if r.get("kind") == "leverage_batch":
                    break
                assert "已变化" in r["error"], r
            else:
                raise AssertionError("No stable mark")
            assert len(r["lines"]) == 2 and r["owner"] == uid
            assert [x["direction"] for x in r["lines"]] == ["remove", "add"]
            for x in r["lines"]:
                positions.append((sym, x["contract"], x["side"], qty, price))
            samples.append((q, r))
            print(
                sym,
                "opened both sides, adjusted to 5x, released",
                r["remove"],
                "added",
                r["add"],
                flush=True,
            )
        client_check(samples)
        f.env.pop("EXCHANGE_PERP_REFERENCE")
        credentials = keys(f)
        f.stop()
        handoff(f, *credentials)
        assert f.api(BASE, a)["items"] == [r for _, r in reversed(samples)]
        for q, result in samples:
            assert f.api("/command", a, intent(q), key(q)) == result
            assert (
                f.api(BASE + "/resolve", a, dict(id=result["id"], owner=uid), key(q))[
                    "item"
                ]
                == result
            )
        for sym, contract, side, qty, price in positions:
            args = dict(
                sym=sym, venue="perp", contract=contract, intent="close", leverage=5
            )
            case.order(a, "sell" if side == "long" else "buy", qty, price, **args)
            assert (
                D(
                    case.order(
                        b, "buy" if side == "long" else "sell", qty, price, **args
                    )["filled"]
                )
                == qty
            )
        for who in [a, b]:
            assert (
                case.wallet(who, "futures") == 500
                and case.wallet(who, "futures", field="held") == 0
            )
        audit = f.api("/staff/ledger/audit", lab.admin)
        assert (
            audit["mismatches"] == 0
            and audit["leverageBatches"] == 4
            and audit["leverageAdjustments"] == 8
        )
        for name in (
            "audit-funding",
            "audit-wallets",
            "audit-perp-closes",
            "audit-trade-fees",
        ):
            f.cli(name)
        print(
            "Both client number systems, signed handoff, retries, all eight close-outs and both original balances verified."
        )


if __name__ == "__main__":
    run()
