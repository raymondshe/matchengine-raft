import test from 'node:test'
import assert from 'node:assert/strict'
import {
  messageEndVisible,
  receiptGroups,receiptNames,receiptQuantity,
  receiptFromRoute,
  sameReceipt,
  confirmedThrough,
  validInbox
} from '../utils/support.js'

test('客服中心的选择器覆盖每一种可关联回执，零资金变动的杠杆调整不显示为转账',()=>{
  const keys=Object.values(receiptGroups).flatMap(group=>Object.keys(group))
  assert.deepEqual(keys.sort(),Object.keys(receiptNames).sort())
  for(const key of keys){
    const route = key==='deposit_check' ? {receiptType:key,reference:'BTC:BTC:'+'c'.repeat(64)} : {receiptType:key,reference:'one',entry:'0',network:'ERC20'}
    assert.equal(receiptFromRoute(route).type,key)
  }
  assert.equal(receiptQuantity({key:{type:'position_leverage'},amount:'0'}),'保证金保持不变')
  assert.equal(receiptQuantity({key:{type:'position_leverage'},amount:'0.25'}),'保证金变动 0.25 USDT')
})

test('a deposit receipt retains its chain and index through app navigation', () => {
  const route = { receiptType: 'deposit', reference: '0x123', network: 'ERC20', entry: '0' }
  const key = receiptFromRoute(route)
  assert.equal(receiptFromRoute({ ...route, entry: '-1' }).index, -1)
  assert.deepEqual(key, { type: 'deposit', id: '0x123', network: 'ERC20', index: 0 })
  for (const p of [
    { entry: '-1', network: 'BTC' },
    { entry: '-2' },
    { entry: '01' },
    { entry: '9007199254740992' },
    { network: 'wrong' },
    { receiptType: 'constructor' }
  ])
    assert.equal(receiptFromRoute({ ...route, ...p }), null)
  assert.equal(sameReceipt(key, { ...key, index: 1 }), false)
  assert.equal(sameReceipt(key, { ...key, network: 'TRC20' }), false)
  assert.deepEqual(receiptFromRoute({ receiptType: 'transfer', reference: 'ledger-1' }), {
    type: 'transfer',
    id: 'ledger-1'
  })
})
test('private inbox and pinned conversation must both belong to the signed-in customer', () => {
  const selected = { uid: 'a', id: 't' },
    r = { scope: 'mine', owner: 'a', lane: 'open', items: [selected], next: 'cursor', selected }
  assert.ok(validInbox(r, 'a', 'open', 't'))
  for (const patch of [
    { scope: 'staff' },
    { owner: 'b' },
    { lane: 'closed' },
    { items: [{ uid: 'b', id: 't' }] },
    { selected: { uid: 'a', id: 'old' } },
    { next: 1 }
  ])
    assert.equal(validInbox({ ...r, ...patch }, 'a', 'open', 't'), false)
})
test('read markers are monotone across string sequence numbers beyond the JS integer precision limit', () => {
  assert.ok(confirmedThrough('9007199254740992', '9007199254740993'))
  assert.equal(confirmedThrough('9007199254740993', '9007199254740992'), false)
  assert.ok(confirmedThrough('99', '100'))
  assert.equal(confirmedThrough('123', '0'), false)
  assert.equal(confirmedThrough('1', '+8'), false)
})

test('a message hidden by scrolling or the lower screen edge stays unread', () => {
  const room = { top: 50, bottom: 620, height: 570 }
  assert.ok(messageEndVisible(room, { height: 40, bottom: 200 }, 600))
  for (const end of [50, 610, 670])
    assert.equal(messageEndVisible(room, { height: 300, bottom: end }, 600), false)
  assert.equal(messageEndVisible(null, { height: 20, bottom: 100 }, 600), false)
})
