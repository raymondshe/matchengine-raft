import test from 'node:test'
import assert from 'node:assert/strict'
import {
  label,
  duration,
  initialMargin,
  limitFromMark,
  stepFor,
  portions,
  validQuote,
  validPending,
  validReply,
  quoteBody,
  validList,
  validEvents,
  validPlan
} from '../utils/twap.js'
import { receiptNames, receiptFromRoute, receiptQuantity } from '../utils/support.js'
import { validTerms, validReceipt } from '../utils/tradeCooling.js'
import sha256 from 'js-sha256'
const owner = 'customer'
const id = 'aaaaaaaa-bbbb-cccc-dddd-000000000001',
  second = 'aaaaaaaa-bbbb-cccc-dddd-000000000002'
const at = Date.UTC(2026, 0, 5, 9)
const spec = {
  market: 'spot',
  symbol: 'ETH',
  side: 'buy',
  price: '2000',
  quantity: '0.0201',
  parts: 2,
  interval: 10,
  delay: 0,
  carry: true,
  autoRepay: false,
  contract: null,
  leverage: 1
}
const terms = {
  id,
  owner,
  previewMs: at,
  expiresMs: at + 60000,
  spec,
  step: '0.0001',
  minimum: '0.01',
  maximum: '0.0101',
  notional: '40.2',
  fees: { makerPpm: 500, takerPpm: 1000, revision: '1' },
  funds: { asset: 'USDT', required: '40.2', available: '250', mark: null }
}
const q = { terms, stamp: 'a'.repeat(64), serverMs: at }
const body = quoteBody(q)
const pending = { owner, body, key: 'key1', nonce: 'recovery_nonce_001' }
const plan = {
  id,
  owner,
  terms,
  seq: '9007199254740993',
  createdMs: at + 1,
  updatedMs: at + 50,
  nextMs: at + 10001,
  state: 'running',
  revision: 1,
  filled: '0.004',
  remaining: '0.0161',
  attempts: 1,
  done: 1,
  missed: '0',
  amount: '7.96',
  average: '1990',
  scheduled: '0.0161',
  reason: '限价内部分成交'
}
const list = { scope: 'mine', owner, minimumSeconds: 20, serverMs: at + 900, items: [plan], next: null }
const event = {
  seq: '8',
  revision: 1,
  atMs: at + 50,
  dueMs: at + 1,
  action: 'slice',
  first: 1,
  count: 1,
  order: second,
  quantity: '0.01',
  filled: '0.004',
  average: '1990',
  amount: '7.96',
  note: '限价内部分成交'
}
const events = { scope: 'mine', owner, plan, serverMs: at + 900, items: [event], next: null }
test('交易对数量步长、普通和隔离联调的时间下限、每期最小名义金额', () => {
  assert.equal(stepFor('margin', 'BTC'), '0.00001')
  assert.equal(stepFor('spot', 'SOL'), '0.001')
  assert.equal(stepFor('futures', 'SOL'), '0.0001')
  assert.deepEqual(portions(spec), { step: '0.0001', minimum: '0.01', maximum: '0.0101', notional: '40.2' })
  assert.equal(portions(spec, 300), null)
  assert.ok(portions({ ...spec, parts: 5, interval: 60 }, 300))
  assert.ok(portions({ ...spec, quantity: '0.005' }))
  for (const diff of [
    { price: '2000.001' },
    { parts: 0 },
    { quantity: '0.0049' },
    { quantity: '0.02001' },
    { autoRepay: true },
    { contract: second },
    { interval: 15 },
    { delay: 1 },
    { delay: 604801 },
    { parts: 1441 },
    { interval: 900, parts: 97 }
  ])
    assert.equal(portions({ ...spec, ...diff }), null)
  assert.equal(duration(3600), '1 小时')
  assert.equal(duration(30), '30 秒')
})
test('只减仓按指定合约和方向展示，允许小额逐期平仓', () => {
  const close = { ...spec, market: 'futures', contract: id, quantity: '0.0002', side: 'sell' }
  assert.equal(label(close), '平多')
  assert.equal(label({ ...close, side: 'buy' }), '平空')
  assert.equal(portions(close).minimum, '0.0001')
  assert.equal(portions({ ...close, contract: null }), null)
  assert.equal(portions({ ...close, leverage: 5 }), null)
  assert.ok(portions({ ...spec, market: 'margin', autoRepay: true }))
})
test('策略签名前核对份额、价格、费率、余额与申请时效', () => {
  assert.equal(validQuote(q, owner, spec), true)
  for (const diff of [
    { id: 'a' },
    { owner: 'other' },
    { maximum: '0.0100' },
    { step: '0.00001' },
    { notional: '40.21' },
    { expiresMs: at + 60100 },
    { funds: { ...terms.funds, required: '40' } },
    { funds: { ...terms.funds, available: '39.99' } },
    { fees: { ...terms.fees, takerPpm: -1 } }
  ])
    assert.equal(validQuote({ ...q, terms: { ...terms, ...diff } }, owner, spec), false)
  for (const diff of [{ side: 'sell' }, { carry: false }, { delay: 60 }, { quantity: '0.025' }])
    assert.equal(validQuote(q, owner, { ...spec, ...diff }), false)
  assert.equal(validQuote({ ...q, stamp: '' }, owner, spec), false)
})
test('历史列表和执行明细拒绝其他账户、错单、错页和虚构成交', () => {
  assert.equal(validList(list, owner), true)
  assert.equal(validEvents(events, owner, id), true)
  for (const diff of [{ next: '3' }, { scope: 'platform' }, { items: [plan, plan] }, { owner: 'other' }])
    assert.equal(validList({ ...list, ...diff }, owner), false)
  for (const diff of [
    { done: 3 },
    { attempts: 2 },
    { scheduled: '0.02' },
    { remaining: '0.0162' },
    { missed: '0.02' },
    { id: second },
    { state: 'filled' }
  ])
    assert.equal(validPlan({ ...plan, ...diff }, owner), false)
  for (const diff of [
    { order: null },
    { revision: 2 },
    { filled: '0.015' },
    { action: 'invalid' },
    { first: 0 }
  ])
    assert.equal(validEvents({ ...events, items: [{ ...event, ...diff }] }, owner, id), false)
  assert.equal(validEvents(events, owner, second), false)
})
test('网络中断时仅认可同一用户、策略、操作、版本和时间的原回执', () => {
  const ack = {
    kind: 'twap',
    id,
    owner,
    revision: 0,
    atMs: at + 5,
    nextMs: at + 5,
    state: 'running',
    action: 'create'
  }
  assert.ok(validPending(pending, owner))
  assert.ok(validReply(ack, pending))
  for (const diff of [
    { id: second },
    { revision: 1 },
    { action: 'cancel' },
    { owner: 'other' },
    { nextMs: at + 6 },
    { state: 'filled' }
  ])
    assert.equal(validReply({ ...ack, ...diff }, pending), false)
  const pause = { ...pending, body: { kind: 'twap_control', id, action: 'pause', revision: 1 } }
  const r = { ...ack, action: 'pause', state: 'paused', revision: 2, nextMs: at + 7 * 86400000 }
  assert.ok(validReply(r, pause))
  assert.equal(validReply({ ...r, revision: 1 }, pause), false)
  assert.equal(validPending({ ...pause, nonce: '' }, owner), false)
})
test('冷静期预览与回执必须指向完全一致的待结束开仓计划', () => {
  const impact = {
    orders: 0,
    conditions: 0,
    release: '0',
    fingerprint: sha256('[]'),
    twap: [[id, 'SOL', 'buy', 0]]
  }
  const approval = { owner, market: 'futures', days: 1, previewMs: at, expiresMs: at + 60000, impact }
  const receipt = {
    owner,
    id: second,
    kind: 'trade_cooling',
    market: 'futures',
    days: 1,
    startedMs: at + 5,
    untilMs: at + 5 + 86400000,
    movement: null,
    impact
  }
  assert.ok(validReceipt(receipt, owner, approval))
  for (const arr of [[], [[id, 'ETH', 'bad', 0]], [[id, 'BTC', 'buy', -1]], [...impact.twap, ...impact.twap]])
    assert.equal(validTerms({ ...approval, impact: { ...impact, twap: arr } }, owner), false)
  assert.equal(
    validReceipt({ ...receipt, impact: { ...impact, twap: [[id, 'SOL', 'buy', 1]] } }, owner, approval),
    false
  )
})
test('分时委托咨询只携带计划编号', () => {
  const key = receiptFromRoute({ receiptType: 'twap', reference: id })
  assert.deepEqual(key, { id, type: 'twap' })
  assert.equal(receiptNames.twap, '分时委托凭证')
  assert.equal(receiptQuantity({ key, amount: '0.02', asset: 'ETH' }), '0.02 ETH')
})
test('标记价填入买单向下取整，填入卖单向上取整，保护原限价方向', () => {
  assert.equal(limitFromMark('123.456', 'sell'), '123.46')
  assert.equal(limitFromMark('123.456', 'buy'), '123.45')
  assert.equal(limitFromMark('0.001', 'buy'), '')
  assert.equal(limitFromMark(null, 'sell'), '')
})
test('按每期和最小交易单位向上取整，合约预览须与保证金和预留同时匹配', () => {
  const s = { ...spec, market: 'futures', leverage: 3 }
  const required = initialMargin(s, terms.fees)
  assert.equal(required, '13.44020001')
  const v = {
    ...q,
    terms: { ...terms, spec: s, funds: { asset: 'USDT', mark: '2000', required, available: '15' } }
  }
  assert.ok(validQuote(v, owner, s))
  v.terms.funds.required = '13.4402'
  assert.equal(validQuote(v, owner, s), false)
  assert.equal(initialMargin({ ...s, contract: id, leverage: 1 }, terms.fees), null)
})
