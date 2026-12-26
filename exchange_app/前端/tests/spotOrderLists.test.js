import test from 'node:test'
import assert from 'node:assert/strict'
import { newCondition, followUpTerms, validProceedsList } from '../utils/spotConditions.js'
import { matchesTradingAck } from '../utils/tradingRequests.js'
import { makeOrderTicket } from '../utils/orderTicket.js'

function primary(side = 'buy', wallet = 'spot') {
  return makeOrderTicket({
    symbol: 'ETH',
    venue: 'spot',
    wallet,
    side,
    type: 'limit',
    policy: 'GTC',
    price: '2000',
    quantity: '.1'
  })
}
function draft(side = 'buy') {
  const d = newCondition()
  d.quantity = '.05'
  d.takeProfit.price = side === 'buy' ? '2200' : '1800'
  d.stopLoss.price = side === 'buy' ? '1850' : '2150'
  d.stopLoss.trigger = side === 'buy' ? '1900' : '2100'
  return d
}
test('net OCO preserves both execution legs and leaves sizing to actual receipts', () => {
  const p = primary(),
    d = draft(),
    r = followUpTerms(p, d, 'net')
  assert.equal(r.sizing, 'net')
  assert.ok(!('quantity' in r))
  assert.deepEqual(r.takeProfit, { execution: 'maker', price: '2200' })
  assert.deepEqual(r.stopLoss, { execution: 'limit', trigger: '1900', price: '1850', timeInForce: 'GTC' })
  assert.equal(d.quantity, '.05')
})
test('target relation is based on the working quote for either side', () => {
  assert.equal(followUpTerms(primary('sell'), draft('sell'), 'fixed').quantity, '0.05')
  assert.throws(() => followUpTerms(primary('sell'), draft('sell'), 'net'))
  const wrong = draft()
  wrong.stopLoss.trigger = '2000'
  assert.throws(() => followUpTerms(primary(), wrong, 'net'), /主单限价/)
})
test('only priced spot and isolated entries can arm a follow-up, with fee-basis constraints', () => {
  const d = draft()
  assert.throws(() => followUpTerms({ ...primary(), venue: 'perp' }, d, 'net'))
  assert.throws(() => followUpTerms({ ...primary(), type: 'market' }, d, 'net'))
  assert.throws(() => followUpTerms({ ...primary(), wallet: 'margin', sideEffectType: 'AUTO_REPAY' }, d, 'net'))
  assert.equal(followUpTerms({ ...primary(), type: 'limit_maker' }, d, 'fixed').quantity, '0.05')
  assert.throws(() => followUpTerms(primary(), { ...d, quantity: '0.00001' }, 'fixed'))
})

test('proceeds-funded tickets bind entry, each exit price and the reported allocation',()=>{
  const parent=primary(), followUp=followUpTerms(parent,draft(),'proceeds')
  assert.equal(followUp.quantity,undefined)
  assert.throws(()=>followUpTerms(primary('sell'),draft('sell'),'proceeds'))
  assert.throws(()=>followUpTerms(primary('buy','margin'),draft(),'proceeds'))
  const body={...parent,kind:'spot_order_list',followUp}, working={side:'buy',filled:'0.04'}
  const list={...followUp,working,id:'o',owner:'u',wallet:'spot',symbol:'ETH',side:'sell',specified:null,actual:null,
    activation:'waiting',proceeds:{asset:'ETH',secured:'0.039948',feeFromProceeds:'0.000052',held:'0.039948',assigned:'0',returned:'0',releaseMovement:null}}
  const ack={id:'o',state:'open',remaining:'0.06',filled:'0.04',followUp:list,timeInForce:'GTC',selfTradePreventionMode:body.selfTradePreventionMode}
  assert(validProceedsList(list))
  assert(matchesTradingAck(body,ack,'u'))
  assert(!matchesTradingAck(body,{...ack,followUp:{...list,stopLoss:{...list.stopLoss,price:'1849'}}},'u'))
  assert(!matchesTradingAck(body,{...ack,followUp:{...list,sizing:'net'}},'u'))
  assert(!validProceedsList({...list,proceeds:{...list.proceeds,returned:'0.01'}}))
  const resolved={...list,working:{side:'buy',filled:'0.1'},activation:'activated',actual:'0.0998',
    proceeds:{asset:'ETH',secured:'0.09987',feeFromProceeds:'0.00013',held:'0',assigned:'0.0998',returned:'0.00007',releaseMovement:'42'}}
  assert(validProceedsList(resolved))
  assert(!validProceedsList({...resolved,actual:'0.0999'}))
  assert(!validProceedsList({...resolved,proceeds:{...resolved.proceeds,releaseMovement:null}}))
})

test('OPO waits for final quantity to check exit notional',()=>{
  const d=draft()
  d.mode='stopLoss';d.stopLoss.price='900';d.stopLoss.trigger='1000'
  const working={...primary(),quantity:'0.003'}
  assert.equal(followUpTerms(working,d,'proceeds').stopLoss.price,'900')
  assert.throws(()=>followUpTerms(working,d,'net'),/至少 5 USDT/)
})
