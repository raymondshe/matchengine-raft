"""Follow BSC and Ethereum deposits through signed fee elections, fills and staff receipts."""
from contextlib import ExitStack, closing
from decimal import Decimal
import sqlite3
import time
from urllib.parse import urlencode

from run_evm_withdrawals import LocalChain
from run_insurance_settlements import FundedExchange
from run_trade_commissions import publish, spot_traders


def prepare(stack, host=None):
    e = FundedExchange(stack, host=host)
    chain = LocalChain(56)
    stack.callback(chain.close)
    f = e.f
    f.stop()
    f.env['BSC_RPC_URL'] = chain.url
    f.start()
    buyer, uid, credentials, seller, _ = spot_traders(e)
    address = chain.accounts[5].lower()
    f.cli('add-address', 'BSC', address)
    assert f.cmd(buyer, 'address', network='BSC')['address'].lower() == address
    before = int(chain.call('eth_getBalance', address, 'latest'), 16)
    stamp = int(chain.call('eth_getBlockByNumber', 'latest', False)['timestamp'], 16)
    chain.call('evm_setNextBlockTimestamp', max(stamp + 1, int(time.time())))
    tx = chain.send_asset('BNB', address, 1)
    chain.finalize()
    assert int(chain.call('eth_getTransactionReceipt', tx)['status'], 16) == 1
    assert int(chain.call('eth_getBalance', address, 'latest'), 16) - before == 10**18
    assert Decimal(f.verify(buyer, 'BSC', tx)['amount']) == 1
    e.case.move(buyer, 'spot', 1, 'BNB')
    e.case.move(buyer, 'margin:ETH', 400, source='spot')
    publish(e, 'spot', 'ETH', 500, 1000)
    bids = [e.case.order(buyer, 'buy', '.1', 2000, wallet=wallet)['id'] for wallet in ('spot', 'margin')]
    ticket = f.cmd(buyer, 'ticket', receipt={'type': 'order', 'id': bids[1]}, body='请核实逐仓成交手续费的币种及返还')['id']
    return e, dict(user=buyer, uid=uid, credentials=credentials, peer=seller, bids=bids, ticket=ticket)


def match_and_check(e, case):
    f = e.f
    for _ in case['bids']:
        e.case.order(case['peer'], 'sell', '.1', 2000)
    audit = lambda: f.api('/fees/audit', e.admin)
    e.case.wait_for(lambda: audit()['bnbDiscounts']['applied'] == 2)
    assert audit()['mismatches'] == 0
    ledger = f.api('/fees/entries?venue=spot&symbol=ETH', e.admin)['items']
    assert len(ledger) == 4
    service = f.api('/login', data=f.staff['客服坐席'])['token']
    f.cmd(service, 'claim_ticket', id=case['ticket'])
    for n, order in enumerate(case['bids']):
        line = next(r for r in ledger if r['order'] == order)
        assert (line['paid'], line['asset'], line['role']) == ('0.0001875', 'BNB', 'maker')
        q = dict(order=order, fill=line['fill'])
        route = '/spot/settlements/receipt?'
        receipt = f.api(route + urlencode(dict(q, scope='platform')), e.admin)
        proof = receipt['bnbDiscount']
        assert (proof['state'], proof['standard'], proof['standardAsset']) == ('applied', '0.00005', 'ETH')
        assert receipt['incoming']['fee'] == ('0.00005' if n else '0')
        assert receipt['bnbMovements'][0]['freeDelta'] == '-0.0001875'
        card = f.api(route + urlencode(dict(q, ticket=case['ticket'])), service, want=200 if n else 403)
        if n:
            assert receipt['bnbMovements'][1]['freeDelta'] == '0.00005'
            assert receipt['incoming']['afterRefundAvailable'] == '0.1'
            assert card['bnbDiscount'] == proof
            assert all('balance' not in m for m in card['bnbMovements'])
    with closing(sqlite3.connect(f.db.as_uri() + '?mode=ro', uri=True)) as db:
        wallets = {(w, a): free for w, a, free in db.execute('SELECT wallet,asset,free FROM wallets WHERE uid=?', (case['uid'],))}
        assert wallets['spot', 'BNB'] == 99_962_500
        assert wallets['spot', 'ETH'] == wallets['margin:ETH', 'ETH'] == 10_000_000
    for audit_name in ('audit-trade-fees', 'audit-spot-settlements', 'audit-wallets', 'audit-support'):
        f.cli(audit_name)


if __name__ == '__main__':
    with ExitStack() as stack:
        exchange, case = prepare(stack)
        exchange.f.cmd(case['user'], 'set_bnb_fee', enabled=True, expected='0')
        match_and_check(exchange, case)
        print('BSC and Ethereum deposits, both fills, linked customer support, balances and four audits reconciled.')
