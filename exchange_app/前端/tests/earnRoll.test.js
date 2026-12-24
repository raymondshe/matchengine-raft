import test from 'node:test'
import assert from 'node:assert/strict'
import { earnMatches, rollBody, rollLimit, rollModel, validEarnReceipt } from '../utils/earn.js'
import { earnRollModel } from '../../shared/security/earn-reinvest.js'
import { matchesRepayment, repaymentAnchor } from '../utils/walletJournal.js'
const id = 'd543735e-29ec-4fba-8115-cf10692f7522'
const product = 'e41cd43c-522c-458f-a1a2-df0ca465007c'
const position = { principal: '5', pending: '0.01234567', available: '0.01' }
const off = { latest: '9007199254740998', id: null, state: 'off', used: '0', left: '0', limit: '0' }
const p = { product, personal: '10', asset: 'USDT', state: 'open', revision: 3, roll: off, position }
const t = 1800000000
const rule = {
  product,
  id,
  state: 'auto',
  asset: 'USDT',
  owner: 'u',
  enabled: true,
  limit: '0.7',
  revision: 3,
  latest: off.latest,
  previous: null,
  created: t,
  ends: t + 18000,
  seq: '9007199254740999'
}
const manual = {
  product,
  id,
  created: t,
  through: t,
  asset: 'USDT',
  owner: 'u',
  seq: '91',
  state: 'collect',
  bps: 100,
  start: t - 1000,
  ends: t + 8000,
  account: 'spot',
  principalAfter: '5.01',
  paidAfter: '0.01234567',
  amount: '0.01234567',
  reward: '0.01234567',
  rewardCredit: '9007199254740998',
  debit: '9007199254740999',
  credit: '9007199254741000',
  roll: { amount: '0.01', spot: '0.00234567', reason: 'manual' }
}
test('only the pending reward and unoccupied capacity may be invested', () => {
  assert.equal(rollLimit(p, 'reinvest'), '0.01')
  const request = rollBody(p, 'reinvest', '0.0100')
  assert.deepEqual(request, {
    kind: 'earn_reinvest',
    product,
    latest: off.latest,
    revision: 3,
    amount: '0.01'
  })
  assert.ok(earnMatches(manual, 'u', request))
  for (const amount of ['0.01000001', '0', '-1', '0.000000001', '1e-4', '0.00000001x'])
    assert.equal(rollBody(p, 'reinvest', amount), null)
  assert.equal(rollLimit({ ...p, position: { ...position, available: '5' } }, 'reinvest'), position.pending)
  assert.equal(rollBody({ ...p, state: 'settling' }, 'reinvest', '0.01'), null)
  assert.equal(earnMatches(manual, 'u', { kind: 'earn_collect', product }), false)
  assert.equal(earnMatches(manual, 'v', request), false)
  assert.equal(earnMatches(manual, 'u', { ...request, amount: '0.009' }), false)
  assert.equal(validEarnReceipt({ ...manual, roll: null }, 'u'), false)
})
test('instructions bind to latest receipt, account and exact limit including deactivation', () => {
  const intent = rollBody(p, 'auto', '0.70000000')
  assert.deepEqual(intent, {
    kind: 'earn_auto',
    product,
    limit: '0.7',
    enabled: true,
    latest: off.latest,
    revision: 3,
    previous: null
  })
  assert.ok(earnMatches(rule, 'u', intent))
  for (const patch of [
    { enabled: false },
    { limit: '0.71' },
    { previous: id },
    { revision: 2 },
    { latest: '90' },
    { product: id }
  ])
    assert.equal(earnMatches(rule, 'u', { ...intent, ...patch }), false)
  for (const patch of [{ state: 'paused' }, { position: { ...position, principal: '0' } }, { roll: null }])
    assert.equal(rollBody({ ...p, ...patch }, 'auto', '2'), null)
  assert.equal(rollBody(p, 'auto', '10.1'), null)
  assert.deepEqual(
    rollBody(
      { ...p, state: 'paused', roll: { ...off, id, state: 'enabled', limit: '2', left: '1', used: '1' } },
      'auto',
      '1'
    ),
    { kind: 'earn_auto', product, limit: '0', enabled: false, previous: id, latest: off.latest, revision: 3 }
  )
})
for (const [label, model] of [
  ['mobile', rollModel],
  ['desk', earnRollModel()]
]) {
  test(label + ' preserves reward at eight decimals and requires ordered postings', () => {
    assert.ok(model.entry(manual))
    for (const patch of [
      { debit: manual.rewardCredit },
      { credit: manual.debit },
      { state: 'subscribe' },
      { reward: '0.01234566' },
      { principalAfter: '0' },
      { account: 'funding' }
    ])
      assert.equal(model.entry({ ...manual, ...patch }), false)
    for (const patch of [
      { spot: '0.00234566' },
      { amount: '0.01000001' },
      { reason: 'limit' },
      { reason: 'constructor' }
    ])
      assert.equal(model.entry({ ...manual, roll: { ...manual.roll, ...patch } }), false)
    const skip = {
      ...manual,
      state: 'reward',
      debit: null,
      credit: null,
      roll: { amount: '0', spot: manual.reward, reason: 'restricted' }
    }
    assert.ok(model.entry(skip))
    assert.equal(model.entry({ ...skip, credit: '12' }), false)
    const partial = { ...manual, state: 'reward', roll: { ...manual.roll, reason: 'capacity' } }
    assert.ok(model.entry(partial))
    assert.equal(model.entry({ ...partial, roll: { ...partial.roll, reason: 'applied' } }), false)
  })
  test(label + ' verifies cumulative limit and rules list ownership', () => {
    const active = { ...off, id, state: 'enabled', limit: '0.7', used: '0.69999999', left: '0.00000001' }
    assert.ok(model.overview({ ...p, roll: active }))
    for (const patch of [
      { left: '0' },
      { state: 'limit' },
      { limit: '0.70000001' },
      { used: '0.7' },
      { id: null }
    ])
      assert.equal(model.overview({ ...p, roll: { ...active, ...patch } }), false)
    const r = { owner: 'u', scope: 'mine', items: [{ ...rule, used: '0.001' }], next: null }
    assert.ok(model.history(r, 'mine', 'u'))
    assert.equal(model.history(r, 'mine', 'v'), false)
    assert.equal(model.history({ ...r, items: [{ ...rule, used: '0.70000001' }] }, 'mine', 'u'), false)
    const s = { ...r, owner: 'admin', scope: 'platform' }
    assert.ok(model.history(s, 'platform', 'admin', 'u', product))
    assert.equal(model.history(s, 'platform', 'admin', 'bogus', product), false)
    assert.equal(model.history(s, 'platform', 'admin', 'u', id), false)
    assert.equal(model.history(s, 'platform', 'admin', 'u', product, rule.seq), false)
  })
}
test('only the exact wallet leg of a reinvestment receipt can be opened', () => {
  for (const [key, wallet, reason] of [
    ['roll', 'earn', '活期奖励复投'],
    ['resub', 'spot', '活期奖励复投'],
    ['payout', 'spot', '活期奖励到账']
  ]) {
    const a = repaymentAnchor(manual.credit, key + '-' + id, wallet, 'USDT')
    assert.equal(a.before, '9007199254741001')
    const entry = { seq: manual.credit, wallet, asset: 'USDT', reason, ref: id }
    assert.ok(matchesRepayment({ items: [entry] }, a))
    for (const patch of [
      { ref: product },
      { seq: manual.debit },
      { asset: 'BTC' },
      { wallet: 'funding' },
      { reason: '活期申购' }
    ])
      assert.equal(matchesRepayment({ items: [{ ...entry, ...patch }] }, a), false)
    assert.equal(repaymentAnchor(manual.credit, key + '-' + id, 'funding', 'USDT'), null)
  }
})
