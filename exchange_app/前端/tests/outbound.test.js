import test from 'node:test'
import assert from 'node:assert/strict'
import {
  coins,
  normalize,
  intent,
  validTerms,
  validSummary,
  validItem,
  validEvent,
  validChallenge,
  effective,
  usageRate,
  title,
  time
} from '../utils/outbound.js'
import { receiptQuantity } from '../utils/support.js'
const owner = 'b61dc3b9-ff96-4ada-933b-aa1ffaf8029d',
  id = 'b50bce40-3885-4b32-8a6a-67d20ea433b5'
const q = { action: 'limit', asset: 'USDT', amount: '1.5', revision: '0', days: 0 },
  now = 1735689600
const item = {
  action: 'limit',
  asset: 'USDT',
  id,
  owner,
  seq: '1',
  revision: '1',
  amount: '1.5',
  prior: null,
  starts: now,
  created: now,
  ends: 0,
  authenticator: false
}
const nonce = 'open-first-change'
test('限额精度与零限额，取消需要明确操作', () => {
  for (const [a, b] of [
    ['.10', '0.1'],
    [' 0.00 ', '0'],
    ['0.00000001', '0.00000001'],
    ['1000000000.0', '1000000000']
  ])
    assert.equal(normalize(a), b)
  for (const n of ['', true, '.', '0.000000001', '-1', '1e6', '0x2', '+0', '1000000000.00000001', '1,234'])
    assert.equal(normalize(n), '')
  assert.equal(validTerms({ ...q, amount: '' }), false)
  assert.equal(validTerms({ ...q, amount: '0' }), true)
  assert.equal(validTerms({ ...q, amount: 'none' }), true)
  assert.match(effective({ ...q, amount: 'none' }, '1'), /24 小时/)
  assert.match(effective(q, '2'), /立即/)
  assert.equal(time(now), '2025-01-01 08:00:00')
})
test('回执核对只保存操作内容，设备与验证码不进入存储', () => {
  const op = intent(owner, nonce, { ...q, code: '00001234', authenticatorCode: '123456', challenge: id })
  assert.deepEqual(op, { owner, nonce, terms: q })
  assert.equal(intent(owner, '', q), null)
  const r = {
    owner,
    terms: q,
    serverNow: now,
    challenge: id,
    resendAt: now + 45,
    expires: now + 600,
    description: '设置限额',
    authenticatorRequired: true
  }
  assert.ok(validChallenge(r, op))
  for (const v of [
    { owner: id },
    { terms: { ...q, asset: 'ETH' } },
    { terms: { ...q, revision: '1' } },
    { expires: now + 601 }
  ])
    assert.ok(!validChallenge({ ...r, ...v }, op))
})
test('核对币种、版本、立即生效和延迟 24 小时的边界', () => {
  assert.ok(validItem(item, owner, q))
  const change = { ...item, prior: '0' }
  assert.ok(!validItem(change, owner, q))
  assert.ok(validItem({ ...change, starts: now + 86400 }, owner, q))
  assert.equal(title({ ...change, starts: now + 86400 }), '调高限额')
  for (const v of [{ owner: id }, { revision: '2' }, { amount: null }, { asset: 'BTC' }, { starts: now + 1 }])
    assert.ok(!validItem({ ...item, ...v }, owner, q))
  const action = { ...q, action: 'lock', amount: '', days: 3, asset: 'ALL' }
  assert.ok(validTerms(action))
  assert.ok(
    validItem({ ...item, action: 'lock', asset: 'ALL', amount: null, ends: now + 3 * 86400 }, owner, action)
  )
  assert.ok(!validTerms({ ...action, days: 0 }))
  assert.ok(!validTerms({ ...action, days: 8 }))
  assert.ok(!validTerms({ ...action, asset: 'BTC' }))
})
test('余额精度独立核验，待结算超过新限额时可转出为零', () => {
  const s = {
    revision: '2',
    uid: owner,
    lockedUntil: 0,
    assets: coins.map((asset) => ({
      asset,
      held: '0',
      settled: '0',
      remaining: null,
      limit: null,
      pending: null,
      nextExpiry: null
    }))
  }
  assert.ok(validSummary(s, owner, now))
  const a = s.assets[0]
  Object.assign(a, {
    held: '0.3',
    settled: '1.2',
    limit: '1.50000001',
    remaining: '0.00000001',
    nextExpiry: now + 1
  })
  assert.ok(validSummary(s, owner, now))
  assert.ok(usageRate(a) < 100)
  a.remaining = '0'
  assert.ok(!validSummary(s, owner, now))
  a.limit = '1'
  assert.ok(validSummary(s, owner, now))
  assert.equal(usageRate(a), 100)
  a.pending = { limit: '2', starts: now + 30 }
  assert.ok(validSummary(s, owner, now))
  a.pending.starts = now
  assert.ok(!validSummary(s, owner, now))
  assert.ok(!validSummary(s, id, now))
})
test('业务明细区分占用与结算，客服数量仅展示变更次序', () => {
  const r = {
    id,
    owner,
    seq: '7',
    at: now,
    quantity: '0.03',
    asset: 'USDT',
    kind: 'pay',
    phase: 'settled',
    active: true
  }
  assert.ok(validEvent(r, owner, 'USDT'))
  for (const v of [
    { owner: id },
    { kind: 'other' },
    { asset: 'ETH' },
    { phase: 'hold' },
    { phase: 'released', kind: 'withdrawal' }
  ])
    assert.ok(!validEvent({ ...r, ...v }, owner, 'USDT'))
  assert.equal(
    receiptQuantity({ key: { type: 'outbound' }, amount: '12', asset: 'ALL' }),
    '全部币种 · 第 12 次变更'
  )
})
