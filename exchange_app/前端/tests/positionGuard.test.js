import test from 'node:test'
import assert from 'node:assert/strict'
import { validSnapshot, proposal, validAck, validGuardEvent, validPage } from '../utils/positionGuard.js'
import { accountSnapshot, accountUpdate } from '../utils/accountUpdates.js'
import { receiptQuantity, receiptFromRoute } from '../utils/support.js'
import { validAlertReference } from '../utils/priceAlerts.js'

const contract = 'cb64a0be-5fa5-4420-b83a-7fac22fcc221'
const id = '3b1244b3-37e5-4db3-8f34-9533865840a3'
const rule = '7f5a3390-07bd-4f8b-a599-73e5548a0d9b'
const base = { contract, owner: 'a', symbol: 'SOL', side: 'long', quantity: '1', entry: '100', leverage: 10 }
const stamp = 'b'.repeat(64)
const at = 1797104014123
const policy = {
  mode: 'off',
  cap: '0',
  keepFree: '0',
  spent: '0',
  remaining: '0',
  revision: '0',
  revoked: false,
  stamp
}
const snapshot = {
  ...base,
  policy,
  margin: '10',
  free: '190',
  blocked: null,
  mark: { atMs: at, price: '90.75', fresh: true },
  ownTrigger: '90.4522613',
  warningPrice: '90.9090909',
  risk: {
    equity: '0.75',
    maintenance: '0.45375',
    warningEquity: '0.9075',
    ratioPercent: '60.50',
    level: 'warning'
  }
}
const event = {
  ...base,
  id,
  seq: '2',
  authorization: rule,
  markAt: at,
  createdMs: at + 90,
  asset: 'USDT',
  state: 'added',
  mode: 'auto',
  mark: '90.3',
  amount: '8.73',
  equity: '0.3',
  maintenance: '0.4515',
  ratioPercent: '150.50',
  freeBefore: '190',
  freeAfter: '181.27',
  keepFree: '100',
  marginBefore: '10',
  marginAfter: '18.73',
  triggerBefore: '90.4522613',
  triggerAfter: '81.67839195',
  cap: '9',
  spent: '8.73',
  remaining: '0.27',
  read: false,
  movement: '42'
}

test('保护页只接受本人、当前仓位、同一标记价复算出的逐仓权益和保证金率', () => {
  assert.ok(validSnapshot(snapshot, 'a', contract))
  for (const v of [
    { owner: 'b' },
    { quantity: '2' },
    { side: 'short' },
    { leverage: 99 },
    { contract: id },
    { warningPrice: '-1' },
    { risk: { ...snapshot.risk, ratioPercent: '60.51' } },
    { policy: { ...policy, stamp: 'none' } }
  ])
    assert.equal(validSnapshot({ ...snapshot, ...v }, 'a', contract), false)
  const stale = {
    ...snapshot,
    risk: null,
    mark: null,
    blocked: '请等待新行情',
    policy: { ...policy, mode: 'auto', cap: '5', remaining: '5' }
  }
  assert.ok(validSnapshot(stale, 'a', contract))
  assert.throws(() => proposal(stale, 'alert'), /等待/)
  assert.equal(proposal(stale, 'off').body.cap, '0')
})
test('自动追加按原仓累计，保留余额精确到一亿分之一，旧仓只能提醒', () => {
  const s = { ...snapshot, policy: { ...policy, spent: '8.73', revision: '9007199254740992' } }
  const x = proposal(s, 'auto', '9.00', '189.99999999')
  assert.equal(x.funds, '0.00000001')
  assert.equal(x.room, '0.27')
  assert.deepEqual(x.body, {
    contract,
    kind: 'position_guard',
    mode: 'auto',
    cap: '9',
    keepFree: '189.99999999',
    stamp
  })
  assert.equal(proposal(s, 'auto', '9', '199').funds, '0')
  for (const cap of ['', '8.73', '9.000000001', '1000000000.01', '12e0', '-1', '0', 9])
    assert.throws(() => proposal(s, 'auto', cap, '0'))
  for (const keep of ['', '-1', '1e4', '1.000000001']) assert.throws(() => proposal(s, 'auto', '10', keep))
  assert.throws(() => proposal({ ...s, leverage: null }, 'auto', '10', '0'))
  assert.equal(proposal({ ...s, leverage: null }, 'alert', '10', '8').body.keepFree, '0')
  const ack = {
    id: rule,
    owner: s.owner,
    contract,
    mode: 'auto',
    cap: '9',
    keepFree: '189.99999999',
    spent: '8.73',
    createdMs: at,
    revision: '9007199254740993'
  }
  assert.ok(validAck(ack, x.body, s))
  for (const change of [
    { cap: '10' },
    { owner: 'b' },
    { contract: id },
    { revision: s.policy.revision },
    { spent: '0' }
  ])
    assert.equal(validAck({ ...ack, ...change }, x.body, s), false)
})
test('自动追加回执校验可用与保证金两边、触发状态、价格时效和授权额度', () => {
  assert.ok(validGuardEvent(event, 'a'))
  for (const patch of [
    { movement: null },
    { mode: 'alert' },
    { read: 1 },
    { mark: '90.4' },
    { freeAfter: '181.26' },
    { marginAfter: '19' },
    { createdMs: at + 90001 },
    { state: 'warning' },
    { remaining: '0' },
    { keepFree: '182' },
    { cap: '8.7', remaining: '0' },
    { asset: 'BTC' },
    { amount: '8.72' }
  ])
    assert.equal(validGuardEvent({ ...event, ...patch }, 'a'), false)
  const gap = {
    ...event,
    mark: '90',
    equity: '0',
    maintenance: '0.45',
    ratioPercent: null,
    amount: '0',
    state: 'depleted',
    freeAfter: '190',
    marginAfter: '10',
    triggerAfter: event.triggerBefore,
    movement: null,
    spent: '0',
    remaining: '9'
  }
  assert.ok(validGuardEvent(gap, 'a'))
  assert.equal(validGuardEvent({ ...gap, movement: '1' }, 'a'), false)
})
test('历史分页与授权范围不串户，流水只能打开相符的合约保护回执', () => {
  const page = { owner: 'a', scope: 'mine', unread: true, items: [event], next: null }
  assert.ok(validPage(page, 'a', { unread: true, reference: id }))
  assert.equal(validPage(page, 'a', { reference: rule }), false)
  assert.equal(validPage(page, 'b'), false)
  assert.equal(validPage({ ...page, items: [event, event] }, 'a'), false)
  assert.equal(validPage({ ...page, next: '1' }, 'a'), false)
  const action = {
    ...base,
    id: rule,
    seq: '7',
    active: true,
    lotState: 'open',
    cap: '9',
    keepFree: '50',
    mode: 'auto',
    usedAtChange: '0',
    spent: '8.73',
    createdMs: at,
    revokedMs: null
  }
  const active = (x) => validPage({ ...page, items: [x] }, 'a', { settings: true, active: true })
  assert.ok(active(action))
  assert.equal(active({ ...action, revokedMs: at + 1 }), false)
  assert.equal(active({ ...action, lotState: 'closed' }), false)
  const key = receiptFromRoute({ receiptType: 'position_guard', reference: id })
  assert.deepEqual(key, { type: 'position_guard', id })
  assert.equal(receiptQuantity({ key, asset: 'SOL', amount: '90.3' }), 'SOL/USDT · 标记价 90.3')
})
test('迟到的 HTTP 快照不能抹掉新合约通知，已读不改变逐仓杠杆提醒', () => {
  const cursor = { orders: '0', fills: '0', movements: '0', risk: '0' }
  const start = {
    user: { id: 'a' },
    marginCallUnread: true,
    positionGuardUnread: false,
    accountStream: { owner: 'a', cursor, executions: [], latestOrder: null }
  }
  const msg = {
    event: 'update',
    owner: 'a',
    from: cursor,
    cursor: { ...cursor, risk: '1' },
    marginCallUnread: true,
    positionGuardUnread: true
  }
  const newer = accountUpdate(start, msg)
  assert.equal(accountSnapshot(newer, { ...start }, start).positionGuardUnread, true)
  const read = accountUpdate(newer, {
    ...msg,
    from: msg.cursor,
    cursor: { ...cursor, risk: '2' },
    positionGuardUnread: false
  })
  assert.equal(read.positionGuardUnread, false)
  assert.equal(read.marginCallUnread, true)
  assert.throws(() => accountUpdate(start, { ...msg, positionGuardUnread: 'true' }))
})
test('合约复盘锚点使用触线所在分钟的站内标记价', () => {
  const symbol = 'SOLUSDT'
  const anchor = {
    symbol,
    source: 'venue-mark',
    interval: '1m',
    eventKind: 'margin-call',
    eventTime: at,
    openTime: Math.floor(at / 60000) * 60000,
    price: '90.3',
    label: '触线标记价'
  }
  assert.ok(validAlertReference(anchor, symbol))
  assert.equal(validAlertReference({ ...anchor, source: 'venue-spot' }, symbol), false)
  assert.equal(validAlertReference({ ...anchor, eventTime: at + 60000 }, symbol), false)
})
