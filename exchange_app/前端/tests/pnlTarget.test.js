import test from 'node:test'
import assert from 'node:assert/strict'
import {
  normalize,
  threshold,
  distance,
  validReview,
  validList,
  validPending,
  validReply,
  validRow,
  summary
} from '../utils/pnlTarget.js'
import { receiptFromRoute, receiptQuantity, receiptGroups } from '../utils/support.js'
const owner = '10000000-0000-0000-0000-000000000001'
const id = '10000000-0000-0000-0000-000000000002'
const batch = '10000000-0000-0000-0000-000000000003'
const t = Date.UTC(2026, 10, 25)
const spec = { source: 'mark', days: 7, profit: '3', loss: '2', previous: null }
const pending = { orders: 1, conditions: 0, twap: 0, reserve: '7.6' }
const fees = { SOL: { makerPpm: 100, takerPpm: 500, revision: '2' } }
const initial = {
  atMs: t,
  lots: 1,
  total: '0',
  items: [
    {
      symbol: 'SOL',
      side: 'long',
      quantity: '1',
      lots: 1,
      margin: '20',
      pnl: '0',
      price: '100',
      atMs: t,
      mark: '100',
      markMs: t,
      bound: '90',
      fill: null
    }
  ]
}
const trigger = {
  atMs: t + 50,
  lots: 1,
  total: '4',
  items: [
    { ...initial.items[0], price: '104', mark: '104', pnl: '4', bound: '93.6', atMs: t + 50, markMs: t + 50 }
  ]
}
const terms = {
  id,
  owner,
  spec,
  snapshot: { revision: 'a'.repeat(64), positions: 'c'.repeat(64), fees, frame: initial, pending },
  previewMs: t,
  expiresMs: t + 60000
}
const review = { terms, serverMs: t, stamp: 'a'.repeat(64) }
const plan = {
  ...spec,
  id,
  owner,
  initial,
  trigger,
  batch,
  state: 'profit',
  createdMs: t,
  expiresMs: t + 7 * 86400000,
  finishedMs: t + 70,
  replacement: null,
  execution: 'done',
  release: '7.6',
  orders: 1,
  conditions: 0,
  residual: 1,
  reason: '止盈触发',
  fees
}
const status = {
  active: null,
  lots: 1,
  pending,
  mark: trigger,
  contract: null,
  missingMark: [],
  missingContract: ['SOL']
}
const page = { owner, actor: owner, scope: 'mine', status, items: [plan], next: null, serverMs: t + 100 }
test('金额精确到最小单位，可只设一侧，拒绝科学记数、负数和超限金额', () => {
  assert.deepEqual(normalize({ ...spec, profit: '000003.0000', loss: ' 2.0 ' }), spec)
  assert.equal(normalize({ ...spec, profit: '', loss: '.00000001' }).profit, null)
  assert.equal(normalize({ ...spec, profit: '1000000000', loss: '' }).loss, null)
  for (const profit of ['-1', '0', '-.01', '1e-7', 'NaN', '0.000000001', '1000000000.00000001', '+3'])
    assert.throws(() => normalize({ ...spec, profit }))
  for (const patch of [{ source: 'index' }, { previous: 'abc' }, { days: 8 }, { loss: '', profit: '' }])
    assert.throws(() => normalize({ ...spec, ...patch }))
  assert.equal(summary({ ...spec, profit: null }), '止损 −2')
})
test('精确比较两侧阈值及距离，止损以正数填写并与负盈亏比较', () => {
  assert.equal(threshold(spec, '3'), 'profit')
  assert.equal(threshold(spec, '2.99999999'), null)
  assert.equal(threshold(spec, '-2'), 'loss')
  assert.equal(threshold(spec, '-1.99999999'), null)
  assert.equal(threshold({ ...spec, loss: null }, '-5'), null)
  assert.deepEqual(distance(spec, '-1.99999999'), { profit: '4.99999999', loss: '0.00000001' })
  assert.equal(distance(spec, '5').profit, '0')
})
test('试算绑定持仓、计划、有效期和本人，报价缺失、过期或合计不符均拒绝', () => {
  assert.ok(validReview(review, owner, spec))
  assert.ok(!validReview(review, id, spec))
  assert.ok(!validReview(review, owner, { ...spec, previous: batch }))
  for (const change of [
    (r) => r.terms.expiresMs++,
    (r) => (r.terms.snapshot.frame.items[0].price = '82'),
    (r) => (r.terms.snapshot.frame.total = '-1'),
    (r) => (r.terms.snapshot.frame.items[0].bound = '89'),
    (r) => (r.terms.snapshot.frame.items[0].markMs -= 90001),
    (r) => (r.terms.snapshot.fees = {}),
    (r) => (r.terms.snapshot.pending.conditions = -1)
  ]) {
    const r = structuredClone(review)
    change(r)
    assert.equal(validReview(r, owner, spec), false)
  }
})
test('历史区分触发、执行、未平余量和只取消监控', () => {
  assert.ok(validRow(plan, owner))
  for (const patch of [
    { owner: id },
    { batch: null },
    { execution: null },
    { state: 'loss' },
    { residual: -2 },
    { source: 'contract' },
    { profit: '7' },
    { finishedMs: plan.expiresMs }
  ])
    assert.equal(validRow({ ...plan, ...patch }, owner), false)
  const altered = structuredClone(plan)
  altered.trigger.items[0].quantity = '3'
  assert.equal(validRow(altered, owner), false)
  const cancelled = { ...plan, batch: null, execution: null, state: 'cancelled', residual: 0, trigger: null }
  assert.ok(validRow(cancelled, owner))
  assert.equal(validRow({ ...cancelled, trigger }, owner), false)
})
test('最新成交价必须有成交序号和同步标记价，缺价不能把零当作盈亏', () => {
  assert.ok(validList(page, owner))
  assert.ok(!validList({ ...page, actor: batch }, owner))
  assert.ok(!validList({ ...page, scope: 'platform' }, owner))
  assert.ok(!validList(page, owner, batch))
  const r = structuredClone(page)
  r.status.missingContract = []
  r.status.contract = structuredClone(initial)
  assert.equal(validList(r, owner), false)
  r.status.contract.items[0].fill = '9007199254740997'
  assert.equal(validList(r, owner), true)
  r.status.contract.items[0].markMs -= 90001
  assert.equal(validList(r, owner), false)
})
test('中断核对拒绝其他账户、其他操作或篡改计划编号的回执', () => {
  for (const body of [
    { kind: 'pnl_target', terms, stamp: review.stamp },
    { kind: 'pnl_target_cancel', id }
  ]) {
    const saved = { owner, key: 'localRequest', nonce: 'deviceNonce00001', body }
    const ack = { owner, id, kind: body.kind, atMs: t }
    assert.ok(validPending(saved, owner) && validReply(ack, saved))
    assert.ok(!validPending(saved, batch))
    for (const patch of [{ owner: batch }, { id: batch }, { kind: 'position_close_all' }])
      assert.equal(validReply({ ...ack, ...patch }, saved), false)
  }
})
test('盈亏全平咨询保留计划号，凭证不把业务数量显示为资产', () => {
  const key = receiptFromRoute({ receiptType: 'pnl_target', reference: id })
  assert.deepEqual(key, { type: 'pnl_target', id })
  assert.equal(receiptQuantity({ key, asset: '份', amount: '1' }), 'U 本位合约 · 盈亏全平')
  assert.equal(receiptGroups.交易.pnl_target, '盈亏全平')
})
