import test from 'node:test'
import assert from 'node:assert/strict'
import {
  refundTerms,
  refundRecovery,
  sameRefund,
  matchesRefund,
  validRefundPreview,
  validRefundChallenge
} from '../utils/payRefund.js'
import { validPayments, unreturned, validPayment } from '../utils/walletPay.js'
const owner = '23e45072-7c3c-40b9-881a-05b549970e5a'
const sender = '31ed3668-acc3-44a9-a897-14eade51983c'
const id = '69c5e322-1a2a-44d5-98c2-f1ce2b6ffffc'
const refundId = 'f1a12260-bab9-4c2d-b256-29703dcffbc6'
const original = {
  id,
  owner,
  sender,
  recipient: owner,
  asset: 'ETH',
  amount: '12.3456789',
  returned: '12.34567889',
  state: 'received',
  movement: '8',
  seq: '45',
  created: 866001,
  fee: '0'
}
const q = {
  original: id,
  sender: owner,
  recipient: sender,
  asset: 'ETH',
  total: original.amount,
  prior: original.returned,
  amount: '0.00000001'
}
const item = {
  ...original,
  id: refundId,
  state: 'sent',
  sender: owner,
  recipient: sender,
  returned: undefined,
  amount: q.amount,
  refund: { original: id, prior: q.prior, total: q.total, cumulative: q.total, remaining: '0' }
}
const nonce = 'refund-case-unit-023'
test('从原收款生成反向条款，支持精确退清最后一单位', () => {
  assert.equal(unreturned(original), q.amount)
  assert.deepEqual(refundTerms(original, owner, '.00000001'), q)
  for (const input of ['0', '.00000002', '1', '-1', '1e-8', '0.000000001'])
    assert.equal(refundTerms(original, owner, input), null)
  for (const r of [
    item,
    { ...original, returned: q.total },
    { ...original, returned: '14' },
    { ...original, state: 'sent' }
  ])
    assert.equal(refundTerms(r, owner, q.amount), null)
  assert.equal(refundTerms(original, sender, q.amount), null)
  const huge = { ...original, amount: '1000000000', returned: '999999999.99999999' }
  assert.equal(unreturned(huge), '0.00000001')
})
test('预览与确认复核收款方向、原单、已退金额、余额和有效期', () => {
  const v = {
    owner,
    terms: q,
    available: '0.00000001',
    serverNow: 999,
    remaining: '0',
    sufficient: true,
    whitelist: false,
    holdUntil: 0
  }
  const c = {
    ...v,
    email: 'a***@example.test',
    delivery: 'local-mailbox',
    challenge: refundId,
    authenticatorRequired: true,
    expires: 1599,
    resendAt: 1044
  }
  assert.ok(validRefundPreview(v, q))
  assert.ok(validRefundChallenge(c, q))
  for (const patch of [
    { recipient: owner },
    { original: refundId },
    { sender },
    { prior: '0' },
    { total: '12' },
    { asset: 'USDT' },
    { amount: '0.00000002' }
  ]) {
    const changed = { ...q, ...patch }
    assert.ok(!sameRefund(changed, q))
    assert.ok(!validRefundPreview({ ...v, terms: changed }, q))
    assert.ok(!validRefundChallenge({ ...c, terms: changed }, q))
    assert.ok(!matchesRefund(item, changed))
  }
  for (const change of [{ available: '0' }, { sufficient: false }, { remaining: '0.01' }, { owner: sender }])
    assert.ok(!validRefundPreview({ ...v, ...change }, q))
  for (const change of [
    { expires: 1600 },
    { expires: 900 },
    { delivery: 'browser' },
    { authenticatorRequired: null }
  ])
    assert.ok(!validRefundChallenge({ ...c, ...change }, q))
})
test('回执区分原收款与退款，按原单筛选且金额必须闭合', () => {
  const page = { owner, serverNow: 987654, items: [item], next: null, pending: [] }
  assert.ok(matchesRefund(item, q))
  assert.ok(validPayments(page, owner, '', id))
  assert.ok(!validPayments(page, owner, '', refundId))
  assert.ok(!validPayments({ ...page, items: [original] }, owner, '', id))
  for (const patch of [
    { cumulative: '0' },
    { remaining: '1' },
    { prior: '0' },
    { total: '0' },
    { original: refundId }
  ])
    assert.ok(!validPayment({ ...item, refund: { ...item.refund, ...patch } }, owner))
  for (const patch of [{ state: 'received' }, { fee: '1' }, { returned: '1' }, { id }, { owner: sender }])
    assert.ok(!matchesRefund({ ...item, ...patch }, q))
  assert.ok(
    !validPayment(item, owner, {
      id: refundId,
      recipient: sender,
      asset: q.asset,
      amount: q.amount,
      expires: item.created + 10
    })
  )
})
test('断线核对只保存本账户的条款和操作编号，剔除验证码与会话字段', () => {
  const recovery = refundRecovery(
    owner,
    { ...q, challenge: refundId, code: 'discard', authenticatorCode: 'discard', token: 'discard' },
    nonce
  )
  assert.deepEqual(recovery, { owner, terms: q, nonce })
  assert.equal(refundRecovery(sender, q, nonce), null)
  assert.equal(refundRecovery(owner, q, 'bad'), null)
  assert.equal(refundRecovery(owner, { ...q, amount: '1' }, nonce), null)
})
