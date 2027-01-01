"""Measure legitimate device-verification traffic alongside live matching on a funded ledger."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from decimal import Decimal
from threading import Barrier
import json
import secrets
import time

from load_market import stats
from run_insurance_settlements import FundedExchange
from test_auth_admission import LIMITS, leave_time_for_batch
from test_c2c_incoming import second_service
from test_ledger_recovery import command


def main():
    owners, traders, readers, rounds = 16, 8, 8, 64
    with ExitStack() as stack:
        exchange = FundedExchange(stack, capacity=owners+traders+3)
        f, case = exchange.f, exchange.case
        people = []
        for i in range(owners):
            token, uid, credentials = case.user("admission-customer-"+str(i))
            exchange.deposit(token, 100)
            case.move(token, "spot", 100)
            order = case.order(token, "buy", ".01", 1900)
            people.append((token, uid, credentials, secrets.token_hex(32), order["id"]))
        maker, _, _ = exchange.trader("admission-maker")
        exchange.order(maker, "sell", Decimal(".1")*traders*rounds, 100)
        customers = [exchange.trader("admission-trader-"+str(i))[0] for i in range(traders)]
        peer = stack.enter_context(second_service(f))
        leave_time_for_batch(50)
        def network_usage():
            r = f.api(LIMITS, exchange.admin)
            return r["startMs"], next(row["admitted"] for row in r["items"] if row["scope"]=="password_source")
        start, prior = network_usage()
        gate = Barrier(owners*2+traders+readers)
        def check(i):
            _, _, credentials, device, _ = people[i//2]
            gate.wait()
            timings = []
            for j in range(16):
                at = time.monotonic()
                result = (f,peer)[(i+j)%2].api("/login", data=credentials, device=device, want=(200,429))
                accepted = result.get("step") == "verify_device"
                assert accepted or result.get("code")=="AUTH_RETRY_LATER"
                timings.append((accepted, (time.monotonic()-at)*1000))
            return timings
        def read(i):
            gate.wait()
            samples = []
            for j in range(rounds):
                token, uid, _, _, _ = people[(i+j)%owners]
                at = time.monotonic()
                page = (f,peer)[j%2].api("/auth/security", token)
                assert page["owner"] == uid
                samples.append((time.monotonic()-at)*1000)
            return samples
        def trade(i):
            gate.wait()
            for j in range(rounds):
                order = (f,peer)[j%2].cmd(customers[i], "order", venue="perp", symbol="SOL", side="buy",
                                          type="limit", price="100", quantity=".1", leverage=10)
                assert order["state"] == "filled"
        with ThreadPoolExecutor(gate.parties) as pool:
            credentials = [pool.submit(check,i) for i in range(owners*2)]
            views = [pool.submit(read,i) for i in range(readers)]
            orders = [pool.submit(trade,i) for i in range(traders)]
            results = [v for job in credentials for v in job.result()]
            read_times = [v for job in views for v in job.result()]
            for job in orders:
                job.result()
        allowed = [ms for good,ms in results if good]
        delayed = [ms for good,ms in results if not good]
        assert len(allowed) == 100-prior and len(allowed)+len(delayed)==512
        assert network_usage() == (start,100)
        for token, uid, _, _, oid in people:
            assert case.wallet(token, "spot", field="held")==19
            assert f.api("/orders/receipt?order="+oid, token)["detail"]["state"]=="open"
            assert f.api("/auth/security",token)["owner"]==uid
        assert command(f,"audit-wallets")["mismatches"]==0
        print(json.dumps({"clients":gate.parties,"services":2,"credentialChecks":512,"accepted":len(allowed),
            "deferred":len(delayed),"priorNetworkUsage":prior,"realFills":traders*rounds,"privateReads":len(read_times),
            "reservedUSDT":19*owners,"acceptedLatency":stats(allowed),"deferredLatency":stats(delayed),
            "readLatency":stats(read_times),"mismatches":0}))


if __name__ == "__main__":
    main()
