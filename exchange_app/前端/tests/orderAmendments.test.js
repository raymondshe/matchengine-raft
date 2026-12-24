import test from 'node:test'
import assert from 'node:assert/strict'
import { reviewAmendment, sameOrder, validAmendment } from '../utils/orderAmendments.js'
const old = {
  id: 'abc',
  uid: 'alice',
  symbol: 'ETH',
  price: '2000',
  quantity: '0.2',
  remaining: '0.12',
  reserve: '240',
  venue: 'spot',
  wallet: 'spot',
  side: 'buy',
  state: 'open',
  kind: 'limit',
  edit_revision: '0',
  intent: 'open',
  lev: 1,
  contract_id: ''
}
test('现货减量保序、换单和跨档改单以新的未成交数量核对冻结', () => {
  const k = reviewAmendment(old, old, '2000.00', '.08')
  assert.equal(k.method, 'keep')
  assert.equal(k.quantity, '0.16')
  assert.equal(k.change, '-80')
  assert.equal(k.filledBefore, '0.08')
  assert.deepEqual(k.command.expected, { revision: '0', price: '2000', quantity: '0.2', remaining: '0.12' })
  const r = reviewAmendment(old, old, '2005', '.08')
  assert.equal(r.method, 'replace')
  assert.equal(r.reserve, '160.4')
  assert.equal(r.quantity, '0.08')
  assert.equal(reviewAmendment(old, old, '2000', '.13').method, 'replace')
  const sell = { ...old, side: 'sell', reserve: '.12', wallet: 'margin:ETH' }
  assert.equal(reviewAmendment(sell, sell, '2000', '.09').asset, 'ETH')
  assert.equal(reviewAmendment(sell, sell, '2000', '.09').change, '-0.03')
})
test('永续改量保留既有成交，保证金向上取整，只减仓占用仓位', () => {
  const f = { ...old, venue: 'perp', wallet: 'futures', reserve: '80', lev: 3 }
  const result = reviewAmendment(f, f, '2000.01', '.019')
  assert.equal(result.method, 'requeue')
  assert.equal(result.quantity, '0.099')
  assert.equal(result.reserve, '12.66673')
  const g = reviewAmendment(f, f, '2001', '.02')
  assert.equal(g.reserve, '13.34')
  const fractional = reviewAmendment(f, f, '2000.02', '.0101')
  assert.equal(fractional.reserve, '6.73340067')
  const close = { ...f, intent: 'close', contract_id: 'lot', reserve: '0' }
  assert.equal(reviewAmendment(close, close, '2000', '.0001').reserve, '0')
})
test('成交、账户变化、重复或不合报价档位的修改都需要重新核对', () => {
  for (const delta of [
    { uid: 'other' },
    { remaining: '.11' },
    { price: '2001' },
    { edit_revision: '9007199254740993' },
    { state: 'cancelled' }
  ]) {
    assert.equal(sameOrder(old, { ...old, ...delta }), false)
    assert.throws(() => reviewAmendment(old, { ...old, ...delta }, '2002', '.08'), /变化/)
  }
  for (const [p, q] of [
    ['2000', '0.12'],
    ['2000', '1e-3'],
    ['2000', '.00001'],
    ['2000.001', '.01'],
    ['0', '.01'],
    ['2005', '.0001']
  ]) {
    assert.throws(() => reviewAmendment(old, old, p, q))
  }
})
test('改单回报按原单成交、回报委托编号和本次成交数量交叉核对', () => {
  const r = {
    revision: '9007199254740993',
    createdMs: 1770000000000,
    originalId: 'a',
    id: 'b',
    method: 'replace',
    wallet: 'spot',
    venue: 'spot',
    symbol: 'ETH',
    side: 'buy',
    intent: 'open',
    state: 'open',
    price: '2005',
    oldPrice: '2000',
    oldTotal: '0.2',
    oldRemaining: '.12',
    requestedRemaining: '.08',
    quantity: '.08',
    filledBefore: '.08',
    filled: '.02',
    remaining: '.06',
    reserveBefore: '240',
    reserveAfter: '120.3'
  }
  assert.equal(validAmendment(r), true)
  assert.equal(validAmendment({ ...r, fillDetails: true }), true)
  for (const delta of [
    { id: 'a' },
    { quantity: '.2' },
    { remaining: '.08' },
    { filledBefore: '.02' },
    { method: 'unknown' },
    { wallet: 'futures' },
    { reserveAfter: '-2' },
    { fillDetails: 'true' },
    { fillDetails: true, filled: '0', remaining: '.08' }
  ])
    assert.equal(validAmendment({ ...r, ...delta }), false)
})

test('逐笔回报逐项校验成交额，保留八位定点精度、毫秒和原始序号', async () => {
  const { validOrderFill } = await import('../utils/tradeActivity.js')
  const row = { seq: '9007199254740993', atMs: 1770000000101, role: 'taker',
    price: '2001', quantity: '0.02', amount: '40.02' }
  assert.ok(validOrderFill(row))
  assert.ok(validOrderFill({ ...row, role: null, price: '0.12345678', quantity: '0.12345678', amount: '0.01524157' }))
  for (const change of [{ role: 'buy' }, { seq: 5 }, { seq: '-1' }, { atMs: NaN }, { quantity: '0' }, { amount: '40.01999999' }])
    assert.equal(validOrderFill({ ...row, ...change }), false)
})

test('拖委托标签保留落指偏移，离开范围或途中改变委托版本时放弃拟价', async () => {
  const {OrderLineDrag}=await import('../components/chart/orderLineDrag.js')
  const d=Object.create(OrderLineDrag.prototype),events=[]
  const pane={getBoundingClientRect:()=>({left:0,top:10,width:300,height:200}),setPointerCapture(){},hasPointerCapture(){return false}}
  const packet={version:1,orderEpoch:4}
  d.guide={style:{}};d.label={};d.pane=pane
  d.view={settings:{accountMarks:true},data:{view:{kind:'latest'}},accountPacket:packet,accountLayer:{packet,hit:()=>({kind:'ownOrders',side:'buy',price:'2000'})},key:1,
    visibleWindow:()=>({to:1}),chart:{getDataList:()=>[1],convertToPixel:()=>({y:100}),convertFromPixel:({y})=>({value:2000+(100-y)/10})},notify:e=>events.push(e)}
  const event=(y,x=200)=>({isPrimary:true,button:0,pointerId:2,clientX:x,clientY:y,cancelable:true,preventDefault(){},stopImmediatePropagation(){}})
  d.start(event(115));d.move(event(105));assert.equal(d.label.textContent,'拟改价 2001.00');d.end(event(105))
  assert.deepEqual(events[0],{kind:'amendLevel',version:1,epoch:4,side:'buy',price:'2000',picked:'2001.00'})
  d.start(event(115));d.end(event(116));assert.equal(events[1].kind,'ownOrders')
  d.start(event(115));d.end(event(-20));assert.equal(events.length,2)
  d.start(event(115));packet.orderEpoch++;d.end(event(103));assert.equal(events.length,2)
  d.start(event(115));d.start({...event(114),isPrimary:false,pointerId:3});d.end(event(100));assert.equal(events.length,2)
})
