"""Follow three funded C2C orders through both public reputation and an offline signed recovery."""

from contextlib import ExitStack, closing
from pathlib import Path
from unittest.mock import patch
import json
import os
import sqlite3
import uuid

from run_insurance_settlements import FundedExchange
from run_spot_deliveries import c2c_funded_traders
from test_c2c_feedback import Feedback
from test_c2c_incoming import second_service
from test_ledger_recovery import command


def main():
    previous = os.environ.get('EXCHANGE_PREVIOUS_SERVER')
    with ExitStack() as stack:
        exchange = FundedExchange(stack)
        f, business, merchant, buyer, uid = c2c_funded_traders(exchange)
        check = Feedback()
        check.f = f
        check.shop = merchant
        check.customer = buyer
        check.buyer_id = uid
        check.merchant_id = business.me(merchant)['user']['id']
        check.admin = exchange.admin
        check.support = f.api('/login', data=f.staff['客服坐席'])['token']

        def balances():
            with closing(sqlite3.connect(f.db.as_uri() + '?mode=ro', uri=True)) as db:
                return tuple(
                    tuple(db.execute('SELECT * FROM ' + t + ' ORDER BY rowid'))
                    for t in ('wallets', 'movements', 'p2p_orders', 'ads')
                )

        prior = balances()
        with closing(sqlite3.connect(f.db)) as db:
            orders = [
                r[0]
                for r in db.execute(
                    "SELECT id FROM p2p_orders WHERE buyer=? AND state='filled' ORDER BY rowid", (uid,)
                )
            ]
        assert len(orders) == 3
        for i, o in enumerate(orders):
            check.rate(o, anonymous=i != 0, text='核对到账后卖家已放行订单')
        latest = check.mine(orders[-1])['mine']
        corrected = check.rate(
            orders[-1],
            expected=latest['expected'],
            rating='negative',
            tags=['slow_release'],
            text='放币前与对手确认原订单的时间比较久',
        )
        appeal = check.post(
            merchant,
            'appeal',
            feedback=corrected['feedback'],
            expected=corrected['revision'],
            reason='请核对原订单的沟通记录',
        )
        assert check.listing()['score'] == dict(positive=2, negative=1)
        key = f.path / 'feedback.agekey'
        recipient = command(f, 'ledger-recovery-key', key)['recipient']
        authority = command(f, 'ledger-backup-authority')['authority']

        def restore(name, expect):
            archive = f.path / (name + '-archive')
            review = f.path / (name + '-restore')
            command(f, 'backup-ledger', recipient, archive)
            assert command(f, 'restore-ledger', archive, authority, key, review)['mismatches'] == 0
            result = command(f, 'audit-c2c', db=review / 'exchange.sqlite3')['summary']
            assert (
                result['feedbackCount'],
                result['feedbackAppeals'],
                result['feedbackDifferences'],
                result['mismatches'],
            ) == (expect, 1, 0, 0)
            assert command(f, 'audit-wallets', db=review / 'exchange.sqlite3')['mismatches'] == 0
            with closing(sqlite3.connect(review / 'exchange.sqlite3')) as db:
                assert (
                    tuple(
                        tuple(db.execute('SELECT * FROM ' + t + ' ORDER BY rowid'))
                        for t in ('wallets', 'movements', 'p2p_orders', 'ads')
                    )
                    == prior
                )

        restore('pending', 3)
        nonce = uuid.uuid4().hex
        args = dict(
            feedback=appeal['feedback'],
            appeal=appeal['revision'],
            expected=appeal['revision'],
            reason='复核原单后保留本次真实交易体验',
            evidenceHead='0',
        )
        if previous:
            with patch('fixture.BIN', Path(previous)):
                old = stack.enter_context(second_service(f))
            check.post(check.admin, 'keep', nonce=nonce, server=old, want=422, **args)
        verdict = check.post(check.admin, 'keep', nonce=nonce, **args)
        assert check.post(check.admin, 'keep', nonce=nonce, **args) == verdict
        if previous:
            assert check.post(check.admin, 'keep', nonce=nonce, server=old, **args) == verdict
        assert (
            balances() == prior
            and business.wallet(merchant, 'merchant_bond', field='held') == 100
            and business.wallet(buyer, 'spot') == 36
        )
        assert f.api('/c2c/feedback/appeals', merchant)['items'][0]['state'] == 'kept'
        restore('closed', 3)
        business.tearDown()
        print(
            json.dumps(
                dict(
                    rails=3,
                    purchasedUSDT=36,
                    bondUSDT=100,
                    positive=2,
                    negative=1,
                    heldRatings=1,
                    signedRestores=2,
                    previousWriter=bool(previous),
                    mismatches=0,
                )
            )
        )


if __name__ == '__main__':
    main()
