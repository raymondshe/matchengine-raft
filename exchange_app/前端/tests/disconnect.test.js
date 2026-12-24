import test from 'node:test'
import assert from 'node:assert/strict'
import {
  remainingSeconds,
  validBeat,
  validGuard,
  validOrders,
  validPreview,
  lockedTotals
} from '../utils/disconnect.js'

const start = 1800000000123
const id = '8275f93b-2ff0-47c5-8ef5-1c3fa23dec82'
const oid = 'd742249d-0b07-42fe-9a9a-a6372443efb4'
const o = {
  id: oid,
  wallet: 'margin:ETH',
  market: 'spot',
  symbol: 'ETH',
  side: 'buy',
  price: '1900',
  asset: 'USDT',
  quantity: '0.1',
  remaining: '0.1',
  filled: '0',
  reserved: '190',
  repayCap: '90',
  iceberg: '0',
  goodTillMs: null,
  revision: '0'
}
const preview = {
  terms: { id, owner: 'u', atMs: start, expiresMs: start + 60000, seconds: 15, orders: [o] },
  stamp: 'a'.repeat(64)
}
const result = {
  applied: true,
  state: 'cancelled',
  filled: '0.04',
  remaining: '0.06',
  released: '114',
  repaid: '70.00000001',
  movement: '12',
  repayment: id
}
const row = {
  id,
  owner: 'u',
  state: 'fired',
  startMs: start,
  lastMs: start + 5000,
  deadlineMs: start + 20000,
  seconds: 15,
  beat: 1,
  size: 1,
  cancelled: 1,
  endMs: start + 20010,
  renewable: false,
  orders: [{ ...o, result }]
}
test('保护范围必须属于本人，核对预览价格、版本、币种及剩余量', () => {
  assert.ok(validPreview(preview, 'u', 15, [o]))
  assert.equal(validPreview(preview, 'u', 30, [o]), false)
  assert.equal(validPreview(preview, 'other', 15, [o]), false)
  for (const diff of [
    { revision: '1' },
    { remaining: '0.09' },
    { symbol: 'BTC' },
    { side: 'sell' },
    { price: '2000' },
    { reserved: '100' }
  ]) {
    assert.equal(validPreview(preview, 'u', 15, [{ ...o, ...diff }]), false)
  }
  assert.equal(validOrders([o, o]), false)
  assert.equal(validOrders([{ ...o, repayCap: '190.00000001' }]), false)
  assert.equal(validOrders([{ ...o, wallet: 'futures' }]), false)
  assert.equal(validOrders([{ ...o, side: 'sell' }]), false)
})
test('逐币种汇总冻结与实际还款，拒绝超额、跨单及漏记的回执', () => {
  assert.ok(validGuard(row, 'u', true))
  assert.deepEqual(lockedTotals([o, { ...o, asset: 'ETH', reserved: '0.00000001', repayCap: '0' }]), [
    { asset: 'USDT', held: '190', repay: '90' },
    { asset: 'ETH', held: '0.00000001', repay: '0' }
  ])
  assert.deepEqual(lockedTotals(row.orders), [{ asset: 'USDT', held: '114', repay: '70.00000001' }])
  for (const patch of [
    { deadlineMs: start },
    { endMs: start },
    { owner: 'other' },
    { state: 'stopped' },
    { cancelled: 0 },
    { orders: [] }
  ]) {
    assert.equal(validGuard({ ...row, ...patch }, 'u', true), false)
  }
  for (const patch of [
    { repaid: '90.00000001' },
    { repayment: null },
    { movement: null },
    { filled: '0.04000001' },
    { applied: false },
    { released: '191' }
  ]) {
    assert.equal(
      validGuard({ ...row, orders: [{ ...o, result: { ...result, ...patch } }] }, 'u', true),
      false
    )
  }
})
test('心跳重放、跨账户、过期后补发均不能伪造新的截止时间', () => {
  const job = { id, owner: 'u', seconds: 15, deadlineMs: start + 15000, beat: 0 }
  const ack = { ...job, serverMs: start + 5000, deadlineMs: start + 20000, beat: 1 }
  assert.ok(validBeat(job, ack))
  assert.ok(validBeat(job, { ...ack, serverMs: start + 17000 }))
  for (const diff of [
    { beat: 0 },
    { beat: 2 },
    { id: oid },
    { owner: 'other' },
    { serverMs: start + 20000 },
    { deadlineMs: start + 30000, serverMs: start + 15000 },
    { seconds: 30 },
    { deadlineMs: start + 20001 }
  ]) {
    assert.equal(validBeat(job, { ...ack, ...diff }), false)
  }
})
test('页面每半秒刷新，心跳刚更新时倒计时不能超出保护时长', () => {
  assert.equal(remainingSeconds(15, start + 15000, start - 499), 15)
  assert.equal(remainingSeconds(15, start + 15000, start + 14001), 1)
  assert.equal(remainingSeconds(15, start + 15000, start + 15000), 0)
  assert.equal(remainingSeconds(15, start + 15000, start + 15001), 0)
})
