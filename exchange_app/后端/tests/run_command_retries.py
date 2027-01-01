"""Carry funded orders through an old/new writer, simultaneous retries, and two signed restores."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing, nullcontext
from decimal import Decimal
from pathlib import Path
from unittest.mock import patch
import json
import os
import sqlite3

from run_insurance_settlements import FundedExchange
from run_spot_deliveries import c2c_funded_traders
from test_c2c_incoming import second_service
from test_command_retries import held_writer, key, until
from test_ledger_recovery import command
from test_trading_queue import buy


def main():
    previous = os.environ.get('EXCHANGE_PREVIOUS_SERVER')

    def old_binary():
        return patch('fixture.BIN', Path(previous)) if previous else nullcontext()

    with ExitStack() as stack:
        with old_binary():
            e = FundedExchange(stack)
            f, case, shop, customer, buyer_id = c2c_funded_traders(e)
            ad = case.ad(shop, '7', stock='5', high='5', rails=('bank',))
            reserve = {'kind': 'p2p_order', 'ad': ad, 'channel': 'bank', 'quantity': '2'}
            create_number = key()
            booked = f.api('/command', customer, reserve, create_number)
            payment = dict(
                kind='p2p_step', step='paid', id=booked['id'], payerReference='LOCAL-' + booked['id']
            )
            pay_number = key()
            paid = f.api('/command', customer, payment, pay_number)
            resting_number = key()
            resting = f.api('/command', customer, buy('1000'), resting_number)
            case.order(shop, 'sell', '.01', 2000)
            assert case.wallet(customer, 'spot') == 26 and case.wallet(customer, 'spot', field='held') == 10
            identity = f.path / 'recovery-key'
            recipient = command(f, 'ledger-recovery-key', identity)['recipient']
            authority = command(f, 'ledger-backup-authority')['authority']
            initial = f.path / 'previous-archive'
            command(f, 'backup-ledger', recipient, initial)
        f.stop()
        f.start()

        def restored(archive, destination, buys):
            review = f.path / destination
            result = command(f, 'restore-ledger', archive, authority, identity, review)
            assert result['mismatches'] == 0 and result['state'] == 'review'
            db = review / 'exchange.sqlite3'
            assert command(f, 'audit-c2c', db=db)['summary']['mismatches'] == 0
            assert command(f, 'audit-wallets', db=db)['mismatches'] == 0
            with closing(sqlite3.connect(db.as_uri() + '?mode=ro', uri=True)) as c:
                assert c.execute('SELECT count(*) FROM fills').fetchone() == (buys,)
                assert not c.execute('pragma foreign_key_check').fetchall()
            return db

        restored(initial, 'prior-review', 0)
        with old_binary():
            older = stack.enter_context(second_service(f))
        body = {**buy('2000'), 'timeInForce': 'IOC'}
        nonce = key()
        with ThreadPoolExecutor(14) as pool:
            with held_writer(f):
                leader = pool.submit(f.api, '/command', customer, body, nonce)
                until(lambda: f.api('/staff/trading-queue', case.admin), lambda q: q['inFlight'] == 1)
                retries = [pool.submit(f.api, '/command', customer, body, nonce) for _ in range(8)]
                until(lambda: f.api('/staff/trading-queue', case.admin), lambda q: q['waitingReplays'] == 8)
                rolling = pool.submit(older.api, '/command', customer, body, nonce)
                assert pool.submit(f.api, '/command', customer, payment, pay_number).result(timeout=2) == paid
                assert (
                    pool.submit(f.api, '/command', customer, reserve, create_number).result(timeout=2)
                    == booked
                )
                assert (
                    pool.submit(f.api, '/command', customer, buy('1000'), resting_number).result(timeout=2)
                    == resting
                )
                for path in ('/staff/ledger/audit', '/c2c/reconciliation'):
                    detail = f.api(path, case.admin)
                    assert detail.get('summary', detail)['mismatches'] == 0
            ack = leader.result()
            assert all(j.result() == ack for j in [*retries, rolling]) and ack['filled'] == '0.01'
        cancel_number = key()
        cancel = dict(kind='cancel_order', id=resting['id'])
        done = f.api('/command', customer, cancel, cancel_number)
        assert older.api('/command', customer, cancel, cancel_number) == done
        release_number = key()
        release = dict(kind='p2p_step', id=booked['id'], step='release')
        proof = f.release_proof(shop, booked['id'], release_number)
        settlement = f.api('/command', shop, {**release, 'verification': proof}, release_number)
        with held_writer(f), ThreadPoolExecutor(2) as pool:
            assert (
                pool.submit(f.api, '/command', shop, release, release_number).result(timeout=2) == settlement
            )
        assert older.api('/command', shop, release, release_number) == settlement
        # Stop only the disposable worker before it can acquire the ledger. A
        # second process must distinguish a missing receipt from a committed one.
        retry_body = {**buy('1000'), 'quantity': '0.005'}
        retry_number = key()
        with second_service(f) as restarted, ThreadPoolExecutor(3) as pool:
            with held_writer(f):
                lost = [
                    pool.submit(restarted.api, '/command', customer, retry_body, retry_number)
                    for _ in range(3)
                ]
                until(
                    lambda: restarted.api('/staff/trading-queue', case.admin),
                    lambda q: q['waitingReplays'] == 2,
                )
                restarted.process.kill()
                restarted.process.wait(timeout=5)
                assert all(isinstance(job.exception(timeout=4), OSError) for job in lost)
                missing = f.api('/orders/requests/receipt', customer, retry_body, retry_number)
                assert missing['status'] == 'missing' and missing['item'] is None
            restarted.start()
            placed = restarted.api('/command', customer, retry_body, retry_number)
            assert (
                placed['state'] == 'open' and f.api('/command', customer, retry_body, retry_number) == placed
            )
            assert case.wallet(customer, 'spot', field='held') == 5
            f.cmd(customer, 'cancel_order', id=placed['id'])
        assert case.wallet(customer, 'funding') == 2 and case.wallet(customer, 'spot') == 16
        assert (
            case.wallet(customer, 'spot', field='held') == 0
            and case.wallet(shop, 'merchant_bond', field='held') == 100
        )
        credited = case.wallet(customer, 'spot', 'ETH')
        assert credited > 0 and credited <= Decimal('.01')
        assert f.api('/c2c/orders/' + booked['id'], customer)['state'] == 'filled'
        final = f.path / 'completed-archive'
        command(f, 'backup-ledger', recipient, final)
        copy = restored(final, 'completed-review', 1)
        with closing(sqlite3.connect(copy)) as db:
            (raw,) = db.execute(
                'SELECT result FROM commands WHERE uid=? AND nonce=?', (buyer_id, nonce)
            ).fetchone()
            assert json.loads(raw) == ack
        q = f.api('/staff/trading-queue', case.admin)
        assert q['waitingReplays'] == q['inFlight'] == 0 and q['joined'] == 8
        case.tearDown()
        print(
            json.dumps(
                dict(
                    previousWriter=bool(previous),
                    c2cOrders=4,
                    bondUSDT=100,
                    cashUSDT=2,
                    spotUSDT=16,
                    netETH=str(credited),
                    newFills=1,
                    joined=8,
                    restartedBeforeCommit=True,
                    signedRestores=2,
                    mismatches=0,
                )
            )
        )


if __name__ == '__main__':
    main()
