import test from 'node:test'
import assert from 'node:assert/strict'
import { conditionalTerms, conditionalSamples, validConditional } from '../utils/perpConditions.js'
import { checkTradingReceipt, matchesTradingAck } from '../utils/tradingRequests.js'
import { referenceForFrame } from '../utils/orderTicket.js'
import { bucketStart } from '../utils/chart.js'
const t = Date.UTC(2024, 1, 29, 23, 59, 59, 998)
const m = {
  rules: { conditionalOpen: { ruleRevision: '7', protectionBps: 100 } },
  mark: { price: '100', fresh: true },
  fills: [{ price: '101' }]
}
const draft = { source: 'mark', price: '102.00', direction: 'above', protect: true }
const body = {
  kind: 'perp_conditional',
  symbol: 'SOL',
  venue: 'perp',
  side: 'buy',
  priceMatch: 'OPPONENT',
  type: 'limit',
  quantity: '0.5',
  leverage: 5,
  feeRevision: '2',
  timeInForce: 'IOC',
  ...conditionalTerms(draft, m)
}
const base = {
  id: 'P',
  owner: 'owner',
  symbol: 'SOL',
  side: 'buy',
  workingType: 'mark',
  quantity: '0.5',
  direction: 'above',
  triggerPrice: '102',
  type: 'limit',
  price: null,
  priceMatch: 'OPPONENT',
  timeInForce: 'IOC',
  goodTillDate: null,
  leverage: 5,
  protectionBps: 100,
  ruleRevision: '7',
  feeRevision: '2',
  reference: { price: '100', atMs: t - 100, fillSeq: null },
  createdMs: t - 50,
  updatedMs: t - 50,
  termsDigest: 'a'.repeat(64),
  state: 'armed',
  observation: null,
  child: null
}
const triggered = {
  ...base,
  state: 'triggered',
  updatedMs: t + 30,
  child: {
    id: 'order',
    price: '102.40',
    quantity: '0.5',
    filled: '0.2',
    remaining: '0.3',
    prevented: '0',
    state: 'expired'
  },
  observation: {
    source: 'contract',
    mark: { atMs: t, price: '102.00123456' },
    contract: { atMs: t + 10, price: '102.40', fillSeq: '108' }
  }
}
test('limits respect selected actual source, tick direction, and confirmed price protection', () => {
  assert.equal(body.triggerPrice, '102')
  assert.equal(body.ruleRevision, '7')
  assert.throws(() => conditionalTerms({ ...draft, price: '101.001' }, m))
  assert.throws(() => conditionalTerms(draft, { ...m, mark: { ...m.mark, fresh: false } }))
  assert.throws(() => conditionalTerms({ ...draft, source: 'contract', price: '101' }, m))
  assert.equal(
    conditionalTerms({ ...draft, direction: 'below', price: '99', protect: false }, m).ruleRevision,
    undefined
  )
})
test('an uncertain acknowledgement must bind owner, source, quantity, BBO, fee and protection revisions', () => {
  assert.ok(matchesTradingAck(body, { id: 'P', conditional: base }, 'owner'))
  for (const d of [
    { owner: 'other' },
    { priceMatch: 'QUEUE' },
    { quantity: '1' },
    { workingType: 'contract' },
    { feeRevision: '3' },
    { ruleRevision: '8' },
    { direction: 'below' }
  ]) {
    assert.equal(matchesTradingAck(body, { id: 'P', conditional: { ...base, ...d } }, 'owner'), false)
  }
  const cancel = { owner: 'owner', nonce: 'A', body: { kind: 'cancel_perp_conditional', id: 'P' } }
  const receipt = {
    owner: 'owner',
    operation: 'A',
    status: 'posted',
    item: { ok: true, owner: 'owner', id: 'P' }
  }
  assert.equal(checkTradingReceipt(receipt, cancel), receipt)
  assert.throws(() => checkTradingReceipt({ ...receipt, item: { ...receipt.item, id: 'another' } }, cancel))
})
test('price-source timestamps survive leap day, different sources, buckets and independent target/observed levels', () => {
  assert.ok(validConditional(triggered))
  const samples = conditionalSamples(triggered)
  assert.deepEqual(
    samples.map((s) => s.key),
    ['observed', 'threshold', 'companion', 'reference']
  )
  const [actual, threshold, companion] = samples.map((s) => s.point)
  assert.equal(actual.price, '102.00123456')
  assert.equal(threshold.price, '102')
  assert.equal(companion.sampleSeq, '108')
  assert.equal(actual.openTime, bucketStart(t, '1m'))
  assert.equal(companion.openTime, bucketStart(t + 10, '1m'))
  assert.notEqual(actual.openTime, companion.openTime)
  assert.equal(referenceForFrame(actual, 'venue-mark', '1M').openTime, Date.UTC(2024, 1, 1))
  assert.equal(referenceForFrame(companion, 'venue-perp', '1M').openTime, Date.UTC(2024, 2, 1))
  assert.equal(referenceForFrame(actual, 'venue-perp', '1M'), null)
})
test('history rejects missing primary evidence, inconsistent totals and thresholds outside approved spread', () => {
  const o = triggered.observation
  for (const p of [
    { ...triggered, child: null },
    { ...triggered, observation: null },
    { ...triggered, child: { ...triggered.child, filled: '0.6' } },
    { ...triggered, observation: { ...o, contract: { ...o.contract, price: '105' } } },
    { ...triggered, observation: { ...o, mark: { ...o.mark, price: '100' } } },
    { ...triggered, protectionBps: null, ruleRevision: null }
  ]) {
    assert.equal(validConditional(p), false)
    assert.deepEqual(conditionalSamples(p), [])
  }
})
