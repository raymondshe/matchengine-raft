import test from 'node:test'
import assert from 'node:assert/strict'
import {
  validDropPage,
  validDropReceipt,
  averageHeld,
  sharePercent,
  verifySpans,
  dropPeriod,
  holdingTime
} from '../utils/xlanDrops.js'
import { receiptFromRoute, receiptQuantity } from '../utils/support.js'

const startMs = 1700000000000,
  endMs = startMs + 3600000,
  owner = 'customer1'
const id = 'a6604688-11a4-47a9-ab26-d827911fe13c',
  campaign = '089b74c1-92cd-41c1-8371-163c791a1782'
const common = {
  asset: 'USDT',
  budget: '10.00000001',
  cap: '0.5',
  startMs,
  endMs,
  commitment: 'a'.repeat(64),
  totalWeight: '750000000'
}
const receipt = {
  ...common,
  id,
  campaign,
  owner,
  seq: '1',
  createdMs: endMs + 400,
  amount: '3.33333333',
  opening: '0',
  closing: '0.0025',
  changes: 1,
  weight: '250000000',
  credit: '23',
  state: 'credited',
  wallet: 'spot'
}
const terms = {
  ...common,
  through: '20',
  holders: 2,
  recipients: 2,
  planned: '10',
  refund: '0.00000001',
  largest: '6.66666667'
}
const round = {
  id: campaign,
  seq: '2',
  terms,
  createdMs: endMs + 100,
  completedMs: endMs + 400,
  state: 'completed',
  paid: '10',
  done: 2,
  mine: receipt
}
const page = { owner, scope: 'mine', serverMs: endMs + 500, available: '0.0025', items: [round], next: null }
const span = {
  source: 'dcc8e13a-9ae5-4a83-bdb0-621a5b54eb03',
  startMs: endMs - 1000,
  endMs,
  balance: '0.0025',
  eligible: '0.0025',
  weight: '250000000'
}
const proof = { owner, id, offset: 0, next: null, count: 1, weight: receipt.weight, items: [span] }

test('持币空投按最小单位向下分配，尾差独立核对', () => {
  assert.ok(validDropPage(page, owner, { asset: 'USDT' }))
  assert.ok(validDropReceipt({ ...receipt, weight: '500000000', amount: '6.66666667' }, owner))
  assert.equal(sharePercent(receipt), '33.333333%')
  assert.equal(averageHeld(receipt), '0.00000069')
  assert.equal(dropPeriod(receipt), '近 1 小时')
  assert.equal(holdingTime(3670000), '1 小时 1 分 10 秒')
  assert.equal(holdingTime(1), '0.001 秒')
  for (const changed of [
    { amount: '3.33333334' },
    { amount: '3.333333331' },
    { credit: null },
    { state: 'dust' },
    { wallet: 'funding' },
    { cap: '0.00000001' },
    { asset: 'XLAN' }
  ])
    assert.equal(validDropReceipt({ ...receipt, ...changed }, owner), false)
  for (const changed of [
    { refund: '0' },
    { planned: '10.00000001' },
    { holders: 1 },
    { commitment: 'b'.repeat(64) },
    { through: '0' }
  ])
    assert.equal(
      validDropPage({ ...page, items: [{ ...round, terms: { ...terms, ...changed } }] }, owner),
      false
    )
})

test('待发放、非参与人与结算完毕的状态分开校验', () => {
  const paying = { ...round, completedMs: null, state: 'paying', done: 1, paid: receipt.amount }
  const check = (row) => validDropPage({ ...page, items: [row] }, owner)
  assert.ok(check(paying))
  assert.ok(check({ ...round, mine: null }))
  for (const bad of [
    { ...paying, done: 2 },
    { ...paying, paid: '11' },
    { ...round, done: 0 },
    { ...round, paid: '9' },
    { ...round, completedMs: null },
    { ...round, mine: { ...receipt, campaign: id } },
    { ...round, mine: { ...receipt, createdMs: endMs + 500 } }
  ])
    assert.equal(check(bad), false)
})

test('只认本人的空投回执、原始业务编号与所选资产', () => {
  const mine = { ...page, items: [receipt] }
  assert.ok(validDropPage(mine, owner, { mine: true, reference: id }))
  assert.ok(validDropPage(page, owner, { reference: id }))
  assert.equal(validDropPage(mine, 'another', { mine: true }), false)
  assert.equal(validDropPage(mine, owner, { mine: true, reference: campaign }), false)
  assert.equal(validDropPage(page, owner, { asset: 'ETH' }), false)
  assert.equal(validDropPage({ ...page, scope: 'platform' }, owner), false)
  assert.equal(validDropPage({ ...page, items: [{ ...round, mine: null }] }, owner, { reference: id }), false)
  const key = receiptFromRoute({ receiptType: 'xlan_drop', reference: id })
  assert.deepEqual(key, { type: 'xlan_drop', id })
  assert.equal(receiptFromRoute({ receiptType: 'xlan_drop', reference: id + '&uid=1' }), null)
  assert.equal(receiptQuantity({ ...receipt, key }), '现货到账 3.33333333 USDT')
  assert.equal(receiptQuantity({ ...receipt, key, amount: '0' }), '未产生入账')
})

test('30 天满额积分超过安全整数且最小份额可以仅有凭证', () => {
  const totalWeight = '25920000000000000000000000'
  const large = {
    ...receipt,
    cap: '100000000',
    endMs: startMs + 720 * 3600000,
    createdMs: startMs + 720 * 3600000 + 3,
    totalWeight,
    weight: totalWeight,
    opening: '100000000',
    closing: '100000000',
    amount: receipt.budget
  }
  assert.ok(validDropReceipt(large, owner))
  assert.equal(dropPeriod(large), '近 30 天')
  assert.equal(averageHeld(large), '100000000')
  const dust = { ...large, weight: '1', state: 'dust', credit: null, amount: '0' }
  assert.ok(validDropReceipt(dust, owner))
  assert.equal(averageHeld(dust), '< 0.00000001')
  assert.equal(sharePercent(dust), '< 0.000001%')
  assert.equal(validDropReceipt({ ...dust, credit: '1' }, owner), false)
  assert.equal(validDropReceipt({ ...large, totalWeight: '25920000000000000000000001' }, owner), false)
})

test('翻页顺序与游标按十进制序号比较，拒绝重复或错位页面', () => {
  const items = Array.from({ length: 20 }, (_, i) => ({
    ...receipt,
    id: id.slice(0, -2) + String(99 - i),
    seq: String(9007199254740999n - BigInt(i))
  }))
  const p = { ...page, items, next: items.at(-1).seq }
  const read = (data) => validDropPage(data, owner, { mine: true })
  assert.ok(read(p))
  assert.equal(read({ ...p, next: items[0].seq }), false)
  assert.equal(read({ ...p, items: items.slice(1) }), false)
  assert.equal(read({ ...p, items: [items[0], ...items.slice(0, 19)], next: null }), false)
  assert.equal(read({ ...p, items: [items[1], items[0], ...items.slice(2)] }), false)
})

test('分段明细跨页累加，并按个人上限核对实际权重', () => {
  assert.deepEqual(verifySpans(proof, receipt), { through: endMs, sum: receipt.weight, next: null })
  const one = {
    ...span,
    startMs: endMs - 2000,
    endMs: endMs - 1998,
    balance: '10',
    eligible: '0.5',
    weight: '100000000'
  }
  const two = { ...span, startMs: endMs - 600, weight: '150000000' }
  const a = { ...proof, count: 2, next: 1, items: [one] }
  const b = { ...proof, count: 2, offset: 1, items: [two] }
  const step = verifySpans(a, receipt)
  assert.deepEqual(verifySpans(b, receipt, step.next, step.through, step.sum), {
    through: endMs,
    sum: receipt.weight,
    next: null
  })
  assert.throws(() => verifySpans(b, receipt), /回执/)
  assert.throws(() => verifySpans(b, receipt, 1, endMs - 599, step.sum), /区间/)
  assert.throws(() => verifySpans(b, receipt, 1, step.through, '99999999'), /合计/)
  assert.throws(() => verifySpans({ ...a, items: [{ ...one, eligible: '10' }] }, receipt), /区间/)
  for (const changed of [
    { source: 'invalid' },
    { weight: '250000001' },
    { eligible: '0.0024' },
    { startMs: endMs },
    { endMs: endMs + 1 }
  ])
    assert.throws(() => verifySpans({ ...proof, items: [{ ...span, ...changed }] }, receipt), /区间/)
  for (const changed of [{ id: campaign }, { owner: 'other' }, { next: 1 }, { count: 0 }, { weight: '1' }])
    assert.throws(() => verifySpans({ ...proof, ...changed }, receipt), /回执/)
})
