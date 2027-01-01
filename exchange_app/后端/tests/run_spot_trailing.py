"""Verify privately funded spot trailing orders, cross-version fills and signed offline restoration."""

from contextlib import ExitStack, closing
from decimal import Decimal
import json
import os
from pathlib import Path
import sqlite3
import uuid
from unittest.mock import patch

from run_insurance_settlements import FundedExchange
from run_spot_deliveries import c2c_funded_traders
from run_trade_commissions import publish
from test_c2c_incoming import second_service
from test_ledger_recovery import command
from test_spot_pegs import ticket, terms
from test_spot_trailing import trail


def state(f):
    tables = (
        'orders',
        'fills',
        'wallets',
        'movements',
        'commands',
        'spot_plans',
        'spot_order_lists',
        'spot_trail_bands',
        'spot_trail_legs',
        'spot_trail_hits',
        'spot_trail_resolutions',
        'spot_trail_list_activations',
        'spot_condition_peg_samples',
    )
    with closing(sqlite3.connect(f.db.as_uri() + '?mode=ro', uri=True)) as db:
        db.execute('BEGIN')
        return tuple(frozenset(db.execute('SELECT * FROM ' + name)) for name in tables)


def retry(f, old, owner, body):
    nonce = uuid.uuid4().hex
    if old:
        before = state(f)
        old.cmd(owner, 'order', nonce=nonce, **body, want=(422, 500))
        assert state(f) == before
    accepted = f.cmd(owner, 'order', nonce=nonce, **body)
    if old:
        assert old.cmd(owner, 'order', nonce=nonce, **body) == accepted
    return accepted


def verify_archive(f, name, expected):
    key = f.path / (name + '.agekey')
    authority = command(f, 'ledger-backup-authority')['authority']
    recipient = command(f, 'ledger-recovery-key', key)['recipient']
    bundle = f.path / (name + '-backup')
    review = f.path / (name + '-review')
    command(f, 'backup-ledger', recipient, bundle)
    assert command(f, 'restore-ledger', bundle, authority, key, review)['state'] == 'review'
    assert command(f, 'audit-spot-trailing', db=review / 'exchange.sqlite3') == expected
    for check in (
        'audit-spot-pegs',
        'audit-condition-pegs',
        'audit-wallets',
        'audit-spot-settlements',
        'audit-order-limits',
        'audit-spot-lists',
        'audit-trade-fees',
    ):
        assert command(f, check)['mismatches'] == 0
        assert command(f, check, db=review / 'exchange.sqlite3') == command(f, check)
    report = command(f, 'audit-c2c', db=review / 'exchange.sqlite3')['summary']
    assert all(n == 0 for k, n in report.items() if k.endswith('Differences'))


def verify_previous_archive(binary):
    with ExitStack() as stack:
        with patch('fixture.BIN', Path(binary)), patch('test_ledger_recovery.BIN', Path(binary)):
            e = FundedExchange(stack)
            f = e.f
            buyer, uid, _ = e.case.user('pre-trailing-archive')
            e.deposit(buyer, 30)
            e.case.move(buyer, 'spot', 30)
            order = e.case.order(buyer, 'buy', '.01', 1900)['id']
            assert e.case.wallet(buyer, 'spot', field='held') == 19
            key, bundle, review = (f.path / name for name in ('old.agekey', 'old-backup', 'old-review'))
            authority = command(f, 'ledger-backup-authority')['authority']
            recipient = command(f, 'ledger-recovery-key', key)['recipient']
            command(f, 'backup-ledger', recipient, bundle)
        restored = command(f, 'restore-ledger', bundle, authority, key, review)
        assert restored['state'] == 'review' and restored['mismatches'] == 0
        db = review / 'exchange.sqlite3'
        assert command(f, 'audit-spot-trailing', db=db) == dict(
            available=False, legs=0, tracking=0, bands=0, crossings=0, listActivations=0, mismatches=0
        )
        assert command(f, 'audit-wallets', db=db)['mismatches'] == 0
        with closing(sqlite3.connect(db.as_uri() + '?mode=ro', uri=True)) as restored:
            assert restored.execute(
                "SELECT free,held FROM wallets WHERE uid=? AND wallet='spot' AND asset='USDT'", (uid,)
            ).fetchone() == (11 * 10**8, 19 * 10**8)
            assert restored.execute(
                "SELECT state,remaining,reserve FROM orders WHERE id=? AND uid=?", (order, uid)
            ).fetchone() == ('open', 10**6, 19 * 10**8)


def main():
    previous = os.environ.get('EXCHANGE_PREVIOUS_SERVER')
    if previous:
        verify_previous_archive(previous)
    with ExitStack() as stack:
        e = FundedExchange(stack)
        f, c, m, b, owner = c2c_funded_traders(e)
        publish(e, 'spot', 'ETH', 500, 1000)
        d, _, _ = c.user('trailing-print')
        e.deposit(d, 70)
        c.move(d, 'spot', 70)
        c.order(m, 'sell', '.003', 2000)
        c.order(b, 'buy', '.003', 2000)
        body = dict(
            wallet='spot',
            symbol='ETH',
            side='buy',
            quantity='.01',
            stopLoss=trail(price=None, **terms(offset=1)),
        )
        old = None
        if previous:
            with patch('fixture.BIN', Path(previous)):
                old = stack.enter_context(second_service(f))
            before = state(f)
            old.cmd(b, 'spot_trailing_condition', want=422, **body)
            assert state(f) == before
        ack = f.cmd(b, 'spot_trailing_condition', **body)
        assert ack['reserved'] == '20' and c.wallet(b, 'spot', field='held') == 20
        for price in (1990, 1980):
            c.order(m, 'sell', '.003', price)
            (old or f).cmd(d, 'order', **ticket(qty='.003', price=str(price)))

        def current_plan():
            return f.api('/spot/conditions?id=' + ack['id'], b)['items'][0]

        t = current_plan()['trailing']['stopLoss']
        assert (
            t['start']['price'] == '1990' and t['extreme']['price'] == '1980' and t['stopPrice'] == '1999.8'
        )
        active = dict(
            available=True, legs=1, bands=1, tracking=1, crossings=0, listActivations=0, mismatches=0
        )
        verify_archive(f, 'active', active)
        for price, qty in [(2002, '.01'), (2010, '.01'), (2000, '.003')]:
            c.order(m, 'sell', qty, price)
        driver = retry(f, old, d, ticket(qty='.003', price='2000'))
        seq = f.api('/orders/receipt?order=' + driver['id'], d)['items'][0]['seq']
        row = current_plan()
        track = row['trailing']['stopLoss']
        assert row['owner'] == owner and row['state'] == 'filled' and track['crossing']['seq'] == seq
        assert (
            row['executionPricing']['fill'] == seq
            and row['executionPricing']['quote']['peggedPrice'] == '2010'
        )
        oid = row['order']['id']
        fills = f.api('/orders/receipt?order=' + oid, b)['items']
        assert len(fills) == 1 and fills[0]['price'] == '2002'
        posted = f.api('/spot/settlements/receipt?order=' + oid + '&fill=' + fills[0]['seq'], b)
        assert posted['incoming']['available'] == '0.00999' and posted['outgoing']['spent'] == '20.02'
        assert (
            c.wallet(b, 'spot'),
            c.wallet(b, 'spot', 'ETH'),
            c.wallet(m, 'merchant_bond', field='held'),
        ) == (Decimal('9.98'), Decimal('.012987'), 100)
        parent = f.cmd(
            d,
            'spot_trailing_list',
            **ticket(qty='.003', price='1970', followUp=dict(sizing='net', stopLoss=trail(price='1850'))),
        )
        retry(f, old, m, ticket('sell', qty='.003', price='1970'))
        group = f.api('/spot/order-lists?id=' + parent['id'], d)['items'][0]
        assert group['state'] == 'armed'
        child = f.api('/spot/conditions?id=' + group['plan'], d)['items'][0]
        assert child['trailing']['stopLoss']['status'] == 'waiting'
        f.cmd(d, 'cancel_spot_condition', id=child['id'])
        expected = dict(
            available=True, legs=2, tracking=0, crossings=1, bands=0, listActivations=1, mismatches=0
        )
        assert f.api('/spot/conditions/trailing/audit', e.admin) == expected
        verify_archive(f, 'settled', expected)
        c.tearDown()
        print(
            json.dumps(
                dict(
                    rails=3,
                    usdtBond=100,
                    purchasedUSDT=36,
                    lowest='1980',
                    reboundLine='1999.8',
                    observed='2000',
                    limit='2010',
                    filledAt='2002',
                    spent='20.02',
                    netETH='0.00999',
                    remainingUSDT='9.98',
                    activeAndSettledRestores=2,
                    previousArchiveRestored=bool(previous),
                    previousWriter=bool(old),
                    mismatches=0,
                )
            )
        )


if __name__ == '__main__':
    main()
