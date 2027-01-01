import test from 'node:test'
import assert from 'node:assert/strict'
import {
  mergeActivity,
  currentTakerSlots,
  observePayment,
  paymentWindow,
  countdown,
  orderActivity,
  validInbox
} from '../utils/c2cActivity.js'
import { accountSnapshot, accountUpdate, cursorAtMost } from '../utils/accountUpdates.js'

const id = (n) => 'b17ac100-2000-4000-b000-' + String(n).padStart(12, '0')
const state = (revision, unreadChats = 0) => ({ revision: String(revision), unreadChats })
const order = { state: 'pending', deadline: 30000, cancel_due: null }
const anchor = (serverTime = 29996000, start = 1600, end = 1900, revision = '12') =>
  observePayment({ serverTime, activityRevision: revision }, start, end)

test('付款使用服务端时间并计入整次网络耗时，时限在截止毫秒收口', () => {
  // The local elapsed clock can have any origin, including a whole week ahead or behind.
  for (const start of [1250, 1700000000000 - 7 * 86400000, 1700000000000 + 7 * 86400000]) {
    const s = anchor(29996000, start, start + 300)
    assert.equal(paymentWindow(order, s, start + 300, '12').remaining, 3700)
    const last = paymentWindow(order, s, start + 3999, '11')
    assert.equal(last.payable, true)
    assert.equal(countdown(last.remaining), '0:01')
    assert.equal(paymentWindow(order, s, start + 4000, '12').expired, true)
    assert.equal(paymentWindow(order, s, start + 4000, '12').payable, false)
  }
  assert.equal(countdown(60001), '1:01')
})

test('付款和取消均按最早适用时限，过期、失联和旧版本不能授权', () => {
  const s = anchor(),
    cancel = { ...order, cancel_due: 29997000 }
  assert.equal(paymentWindow(cancel, s, 2599, '12').cancelOpen, true)
  assert.equal(paymentWindow(cancel, s, 2600, '12').payable, false)
  assert.equal(paymentWindow(cancel, s, 2600, '12').cancelOpen, false)
  assert.equal(paymentWindow({ ...order, cancel_due: 30001000 }, s, 5600, '12').payable, false)
  assert.equal(paymentWindow({ ...order, state: 'paid' }, s, 1900).payable, false)
  assert.equal(paymentWindow(order, s, 2000, '13').verified, false)
  for (const now of [1599, 16600, Infinity, NaN])
    assert.equal(paymentWindow({ ...order, deadline: 41000 }, s, now).verified, false)
  for (const s of [anchor(0), anchor(30000, 9, 8), anchor(30000, 1, 2, '01'), null])
    assert.equal(paymentWindow(order, s, 1900).payable, false)
})

test('大量活动只保留最近128个订单，逐单和整页重读都保留递增下界', () => {
  let view = mergeActivity(null, state(0), '0')
  for (let start = 1; start <= 129; start += 64) {
    const end = Math.min(start + 63, 129)
    const rows = Array.from({ length: end - start + 1 }, (_, i) => ({
      id: id(start + i),
      revision: String(start + i)
    }))
    view = mergeActivity(view, { ...state(end, 9), changed: rows }, String(end), true)
  }
  assert.equal(Object.keys(view.orders).length, 128)
  assert.equal(view.floor, '1')
  assert.equal(orderActivity(view, id(1)), '1')
  assert.equal(orderActivity(view, id(129)), '129')
  view = mergeActivity(view, { ...state(131, 5), changed: [] }, '131', true)
  assert.equal(orderActivity(view, id(129)), '129')
  view = mergeActivity(view, { ...state(250, 20), changed: null }, '250', true)
  assert.deepEqual(view.orders, {})
  assert.equal(orderActivity(view, id(1)), '250')
  assert.throws(() =>
    mergeActivity(view, { ...state(252), changed: [{ id: id(7), revision: '253' }] }, '252', true)
  )
})

test('漏读分页核对当前账户和消息格式，快照与四维推送不能回退未读和待放币状态', () => {
  const owner = 'buyer',
    cur = { orders: '0', movements: '0', fills: '0' }
  const item = {
    id: id(1),
    revision: '2',
    role: 'buyer',
    kind: 'chat',
    state: 'paid',
    peer: '对方',
    unread: true,
    atMs: 1001,
    quantity: '1',
    fiat: '7',
    lastMessage: { seq: '12', mine: false, preview: '已付款' }
  }
  const page = { owner, scope: 'unread', summary: state(2, 1), items: [item] }
  assert.equal(validInbox(page, owner, 'unread'), true)
  assert.equal(validInbox(page, 'other', 'unread'), false)
  assert.equal(validInbox({ ...page, items: [{ ...item, role: 'support' }] }, owner, 'unread'), false)
  const snap = (n) => ({
    user: { id: owner },
    wallets: [],
    releaseAttention: false,
    orders: [],
    movements: [],
    accountStream: {
      owner,
      cursor: { ...cur, c2c: String(n) },
      latestOrder: null,
      executions: [],
      c2cActivity: state(n)
    }
  })
  const base = accountSnapshot(null, snap(1), null),
    next = accountUpdate(base, {
      event: 'update',
      owner,
      from: base.accountStream.cursor,
      cursor: { ...cur, c2c: '2' },
      c2cActivity: {
        ...state(2, 1),
        changed: [{ id: id(1), revision: '2' }],
        releaseAttention: true,
        appealAttention: false,
        cancellation: { owner }
      }
    })
  assert.equal(next.wallets, base.wallets)
  const late = accountSnapshot(next, { ...snap(1), supportUnread: 8 }, base)
  assert.equal(late.supportUnread, 8)
  assert.equal(late.releaseAttention, true)
  assert.equal(late.accountStream.c2cActivity.unreadChats, 1)
  assert.equal(cursorAtMost(cur, late.accountStream.cursor), false)
  assert.equal(cursorAtMost(late.accountStream.cursor, cur), false)
  const outsider = snap(2)
  outsider.user.id = outsider.accountStream.owner = 'other'
  const fresh = accountSnapshot(next, outsider, next)
  assert.equal(orderActivity(fresh.accountStream.c2cActivity, id(1)), '2')
  assert.deepEqual(fresh.accountStream.c2cActivity.orders, {})
})

test('主动下单名额随同一账户订单更新，旧快照不能重新占用已释放的名额', () => {
  const full={used:2,limit:2,remaining:0}, freed={used:1,limit:2,remaining:1}
  const before={takerSlots:full,takerSlotRevision:'8'}
  const live=mergeActivity(null,{...state(9),changed:[],takerSlots:freed},'9',true)
  assert.deepEqual(currentTakerSlots(before,live),freed)
  assert.deepEqual(currentTakerSlots({...before,takerSlotRevision:'10'},live),full)
  assert.deepEqual(currentTakerSlots(before,null),full)
  assert.throws(()=>mergeActivity(null,{...state(9),takerSlots:{...full,remaining:2}},'9'))
  const legacy={used:4,limit:2,remaining:0}
  assert.deepEqual(mergeActivity(null,{...state(4),takerSlots:legacy},'4').takerSlots,legacy)
})
