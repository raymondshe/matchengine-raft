import test from 'node:test'
import assert from 'node:assert/strict'
import {
  allowed,
  coverAmount,
  validGrant,
  validOverview,
  validOffer,
  validPending,
  validAck
} from '../utils/fundingCover.js'
import { matchesRepayment, repaymentAnchor } from '../utils/walletJournal.js'
import { receiptFromRoute, receiptQuantity } from '../utils/support.js'
const owner = 'customer',
  symbol = 'SOL',
  id = 'a2422332-8324-445b-8a91-a5be7acc6466',
  endsMs = 28800000 * 60500
const spec = { symbol, endsMs, source: 'funding', keep: '0.99', cap: '1', previous: '' }
const terms = { owner, id, generation: 3, issuedMs: endsMs - 5000, expiresMs: endsMs, spec }
const stamp = 'a'.repeat(64)
const grant = {
  id,
  owner,
  symbol,
  endsMs,
  source: 'funding',
  asset: 'USDT',
  seq: '9007199254740993',
  keep: spec.keep,
  cap: '1',
  state: 'armed',
  amount: '0',
  armedMs: endsMs - 3000,
  closedMs: null,
  expected: null,
  mark: null,
  ratePercent: null,
  period: null,
  periodState: null,
  sourceBefore: null,
  futuresBefore: null,
  remaining: null,
  debit: null,
  credit: null
}
const partial = {
  ...grant,
  state: 'partial',
  amount: '0.01',
  closedMs: endsMs + 1,
  expected: '0.03',
  mark: '100',
  ratePercent: '-0.03',
  period: '9007199254740996',
  periodState: 'settled',
  sourceBefore: '1',
  futuresBefore: '0.01',
  remaining: '0.01',
  debit: '9007199254740993',
  credit: '9007199254740994'
}

test('single period quotes respect the source floor and expire at the earlier of 60 seconds and cutoff', () => {
  for (const v of ['0', '0.000000001', '-1', '10e8', '1000000001', '1,25']) assert.equal(coverAmount(v), '')
  assert.equal(coverAmount('.00000001'), '0.00000001')
  assert.equal(coverAmount(0, true), '0')
  assert.equal(allowed('1', '0.99', '0.9'), '0')
  assert.equal(allowed('1', '0.99', '100'), '1')
  const quote = { terms, stamp, serverMs: terms.issuedMs, free: '1', usable: '0.01' }
  assert.ok(validOffer(quote, spec, owner))
  for (const bad of [
    { serverMs: endsMs },
    { terms: { ...terms, expiresMs: endsMs + 1 } },
    { usable: '1' },
    { stamp: 'x' }
  ])
    assert.equal(validOffer({ ...quote, ...bad }, spec, owner), false)
  for (const bad of [{ source: 'spot' }, { keep: '0' }, { symbol: 'ETH' }, { previous: id }])
    assert.equal(validOffer(quote, { ...spec, ...bad }, owner), false)
})
test('authorization response must match the persisted operation, user, market and period', () => {
  const p = {
    owner,
    id,
    symbol,
    endsMs,
    key: 'request',
    nonce: id,
    body: { kind: 'funding_cover', terms, stamp }
  }
  assert.ok(validPending(p, owner))
  assert.equal(validPending(p, 'other'), false)
  assert.equal(validPending({ ...p, symbol: 'BTC' }, owner), false)
  const ack = { owner, cover: id, operation: 'funding_cover', symbol, endsMs, atMs: endsMs - 3000 }
  assert.ok(validAck(ack, p))
  for (const bad of [
    { owner: 'other' },
    { cover: 'other' },
    { atMs: endsMs },
    { atMs: endsMs - 6000 },
    { operation: 'stop_funding_cover' }
  ])
    assert.equal(validAck({ ...ack, ...bad }, p), false)
  const stop = { ...p, body: { kind: 'stop_funding_cover', owner, cover: id } }
  assert.ok(validPending(stop, owner))
  assert.ok(validAck({ ...ack, operation: stop.body.kind }, stop))
})
test('gross estimated payables exclude incoming funds and foreign authorizations', () => {
  const overview = {
    owner,
    symbol,
    endsMs,
    serverMs: endsMs - 2000,
    possible: true,
    restricted: false,
    previous: id,
    active: { ...grant, deviceChanged: false },
    free: { funding: '2', spot: '0', futures: '0.01' },
    long: '4',
    short: '1',
    capPercent: '0.75',
    samples: 5500,
    required: 5184,
    ratePercent: '-0.03',
    mark: '100',
    atCap: '3',
    estimate: { due: '0.03', incoming: '0.12', gap: '0.02' }
  }
  assert.ok(validOverview(overview, owner, symbol))
  for (const bad of [
    { active: { ...overview.active, owner: 'foreign' } },
    { previous: '' },
    { estimate: { ...overview.estimate, gap: '0' } },
    { possible: false },
    { samples: 6000 },
    { ratePercent: '0.76' }
  ])
    assert.equal(validOverview({ ...overview, ...bad }, owner, symbol), false)
})
test('validate actual draws, unused grants, exact remaining gap and consecutive transfer IDs', () => {
  assert.ok(validGrant(grant, owner, symbol))
  assert.ok(validGrant(partial, owner, symbol))
  assert.ok(
    validGrant({ ...partial, state: 'covered', remaining: '0', sourceBefore: '1.01', amount: '0.02' }, owner)
  )
  assert.ok(
    validGrant(
      {
        ...grant,
        state: 'waived',
        closedMs: endsMs,
        expected: '0',
        period: '4',
        periodState: 'coverage',
        remaining: '0',
        sourceBefore: '10',
        futuresBefore: '0'
      },
      owner
    )
  )
  for (const bad of [
    { state: 'covered' },
    { owner: 'other' },
    { credit: partial.debit },
    { debit: null },
    { remaining: '0' },
    { amount: '0.02', remaining: '0' },
    { cap: '0.009' },
    { source: 'futures' },
    { closedMs: endsMs - 1 }
  ])
    assert.equal(validGrant({ ...partial, ...bad }, owner), false)
})
test('funding journal links bind both sides to the same grant and exact wallet', () => {
  for (const wallet of ['funding', 'spot', 'futures']) {
    const inbound = wallet === 'futures',
      seq = inbound ? partial.credit : partial.debit
    const line = {
      wallet,
      asset: 'USDT',
      seq,
      ref: id,
      reason: inbound ? '资金费补足划入' : '资金费补足划出'
    }
    const a = repaymentAnchor(seq, 'cover-' + id, wallet, 'USDT')
    assert.ok(matchesRepayment({ items: [line] }, a))
    for (const bad of [{ ref: 'x' }, { seq: '0' }, { reason: '永续资金费收入' }, { wallet: 'margin:SOL' }])
      assert.equal(matchesRepayment({ items: [{ ...line, ...bad }] }, a), false)
    assert.equal(repaymentAnchor(seq, 'cover-' + id, wallet, 'SOL'), null)
  }
  assert.deepEqual(receiptFromRoute({ receiptType: 'funding_cover', reference: id }), {
    type: 'funding_cover',
    id
  })
  assert.equal(receiptQuantity({ ...partial, key: { type: 'funding_cover' } }), '合约补足 · 0.01 USDT')
})
