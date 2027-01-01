import test from 'node:test'
import assert from 'node:assert/strict'
import {
  validTerms,
  validPreview,
  validReceipt,
  validPending,
  validPage,
  commandBody,
  accountTotals,
  amountInput,
  outstanding,
  specMatches
} from '../utils/walletRepay.js'
import { receiptFromRoute, receiptQuantity } from '../utils/support.js'

const id = '4e6f9c4d-594d-4e35-8174-93d4c93bca11',
  owner = 'owner',
  asset = 'USDT',
  sources = ['margin', 'spot', 'funding']
const spec = {
  sources,
  items: [
    { symbol: 'ETH', asset, amount: 'all' },
    { symbol: 'SOL', asset, amount: '20' }
  ]
}
const draw = (wallet, free, amount, limit = amount) => ({ wallet, free, amount, limit })
const quotedMs = 1710000000150
const t = {
  id,
  owner,
  spec,
  quotedMs,
  expiresMs: quotedMs + 60000,
  revision: '1'.repeat(64),
  covered: true,
  rows: [
    {
      symbol: 'ETH',
      asset,
      principal: '100',
      interest: '0',
      interestCap: '0.00001142',
      amount: '100',
      limit: '100.00001142',
      shortfall: '0',
      draws: [
        draw('margin:ETH', '20', '20'),
        draw('spot', '90', '80'),
        draw('funding', '100', '0', '0.00001142')
      ]
    },
    {
      symbol: 'SOL',
      asset,
      principal: '30',
      interest: '0',
      interestCap: '0.00000342',
      amount: '20',
      limit: '20',
      shortfall: '0',
      draws: [draw('margin:SOL', '10', '10'), draw('spot', '90', '10'), draw('funding', '100', '0')]
    }
  ]
}
const q = { terms: t, stamp: 'a'.repeat(64), serverMs: quotedMs + 10 }
const part = (wallet, amount, debit = null, credit = null, limit = amount) => ({
  wallet,
  amount,
  debit,
  credit,
  limit
})
const receipt = {
  id,
  owner,
  seq: '8',
  atMs: quotedMs + 1000,
  quotedMs,
  sources,
  cleared: 1,
  items: [
    {
      symbol: 'ETH',
      asset,
      target: 'all',
      principal: '100',
      interest: '0.00000019',
      principalAfter: '0',
      interestAfter: '0',
      limit: '100.00001142',
      paid: '100.00000019',
      parts: [
        part('margin:ETH', '20'),
        part('spot', '80', '1', '2'),
        part('funding', '0.00000019', '3', '4', '0.00001142')
      ],
      movement: '5',
      repayment: id.replace(/11$/, '12')
    },
    {
      symbol: 'SOL',
      asset,
      target: '20',
      principal: '19.99999995',
      interest: '0.00000005',
      principalAfter: '10.00000005',
      interestAfter: '0',
      limit: '20',
      paid: '20',
      parts: [part('margin:SOL', '10'), part('spot', '10', '7', '8'), part('funding', '0')],
      movement: '9',
      repayment: id.replace(/11$/, '13')
    }
  ]
}
test('原币输入保留最小单位，负债按逐仓与币种分开', () => {
  assert.equal(amountInput('.00000001', '0.00000001'), '0.00000001')
  assert.equal(amountInput('001.2300000', '1.23'), '1.23')
  for (const v of ['0', '-2', '1.000000001', '1e-4', '1.23000001']) assert.equal(amountInput(v, '1.23'), '')
  const holding = { free: '100', owed: '100.00000001', principal: '100', interest: '0.00000001' }
  const accounts = {
    ETH: { assets: { USDT: holding, ETH: { ...holding, owed: '0' } } },
    SOL: { assets: { USDT: holding } }
  }
  assert.deepEqual(
    outstanding(accounts, 'SOL').map((x) => x.symbol),
    ['SOL', 'ETH']
  )
  assert.equal(specMatches(spec, { ...spec, sources: ['spot', 'margin', 'funding'] }), false)
  assert.equal(specMatches(spec, { ...spec, items: spec.items.slice().reverse() }), false)
})
test('两笔共用现货余额，优先为本息分配，利息上限只占用剩余额度', () => {
  assert.equal(validPreview(q, owner, spec), true)
  const totals = accountTotals(t.rows)
  assert.equal(totals.find((x) => x.wallet === 'spot').amount, '90')
  assert.equal(totals.find((x) => x.wallet === 'funding').limit, '0.00001142')
  for (const change of [
    (x) => (x.rows[0].draws[1].free = '91'),
    (x) => (x.rows[0].draws[0].wallet = 'margin:SOL'),
    (x) => (x.rows[0].draws[1].amount = '79'),
    (x) => (x.rows[1].draws[1].amount = '10.00000001'),
    (x) => (x.rows[1].interestCap = '1'),
    (x) => (x.rows[1].principal = '0'),
    (x) => (x.spec.sources[1] = 'futures'),
    (x) => x.spec.items.reverse(),
    (x) => x.rows[0].draws.pop(),
    (x) => (x.rows[0].limit = '100')
  ]) {
    const y = structuredClone(t)
    change(y)
    assert.equal(validTerms(y, owner, spec), false)
  }
  assert.equal(validPreview({ ...q, serverMs: t.expiresMs }, owner, spec), false)
})
test('不足时只展示缺口，提交请求须与账户、试算和恢复编号匹配', () => {
  const y = structuredClone(t)
  for (const row of y.rows) row.draws[2] = draw('funding', '0', '0')
  y.rows[0].shortfall = '0.00001142'
  y.covered = false
  assert.equal(validPreview({ ...q, terms: y, stamp: null }, owner, spec), true)
  assert.equal(validPreview({ ...q, terms: y }, owner, spec), false)
  const p = { owner, key: 'wallet', nonce: 'b'.repeat(16), body: commandBody(q) }
  assert.equal(validPending(JSON.parse(JSON.stringify(p)), owner), true)
  assert.equal(validPending({ ...p, body: { ...p.body, terms: y } }, owner), false)
  assert.equal(validPending({ ...p, body: { ...p.body, kind: 'repay' } }, owner), false)
  assert.equal(validPending(p, 'other'), false)
})
test('实收利息与本金分离，确认范围内的扣款也不能换账户或关联其他还款号', () => {
  assert.equal(validReceipt(receipt, owner, t), true)
  assert.equal(accountTotals(receipt.items, true).find((x) => x.wallet === 'funding').amount, '0.00000019')
  for (const mutate of [
    (r) => (r.atMs = t.expiresMs),
    (r) => (r.atMs = t.quotedMs),
    (r) => (r.cleared = 2),
    (r) => (r.owner = 'other'),
    (r) => (r.items[0].parts[2].debit = '1'),
    (r) => (r.items[0].parts[0].credit = '20'),
    (r) => (r.items[1].principalAfter = '10'),
    (r) => (r.items[1].repayment = r.items[0].repayment),
    (r) => (r.items[0].interest = '0.0000002'),
    (r) => (r.items[0].parts[0].amount = '19')
  ]) {
    const r = structuredClone(receipt)
    mutate(r)
    assert.equal(validReceipt(r, owner, t), false)
  }
})
test('整批、单笔索引、筛选和客服凭证仅匹配本人记录', () => {
  const p = { owner, scope: 'mine', items: [receipt], next: null }
  assert.equal(validPage(p, owner, id), true)
  assert.equal(validPage(p, owner, receipt.items[0].repayment, 'ETH'), true)
  assert.equal(validPage(p, owner, '', 'BNB'), false)
  assert.equal(validPage(p, owner, 'unknown'), false)
  assert.equal(validPage({ ...p, scope: 'platform' }, owner), false)
  assert.equal(validPage({ ...p, next: '8' }, owner), false)
  assert.equal(validPage({ ...p, items: [receipt, receipt] }, owner), false)
  const key = receiptFromRoute({ receiptType: 'wallet_repay', reference: id })
  assert.deepEqual(key, { type: 'wallet_repay', id })
  assert.equal(receiptQuantity({ key, amount: '2', asset: 'MULTI' }), '2 笔还款')
})
