import test from 'node:test'
import assert from 'node:assert/strict'
import {conditionTicket, followUpTerms, newCondition} from '../utils/spotConditions.js'
import {conditionSample, spotPegTerms} from '../utils/spotPeg.js'
import {matchesMarginCondition} from '../utils/marginConditions.js'
import {matchesTradingAck} from '../utils/tradingRequests.js'
import {requestedSlots, quotaAck} from '../utils/orderLimits.js'
import {reductionPreview} from '../utils/conditionReductions.js'

const primary=spotPegTerms('PRIMARY_PEG',1), market=spotPegTerms('MARKET_PEG',2)
const at=1777000000531
const ask={source:'venue-spot',symbol:'ETH',side:'buy',bookSide:'sell',...market,
  level:2,levels:['2020','2030'],peggedPrice:'2030',atMs:at,bookRevision:'43'}
const bid={source:'venue-spot',symbol:'ETH',side:'buy',bookSide:'buy',...primary,
  level:1,levels:['1980'],peggedPrice:'1980',atMs:at,bookRevision:'35'}
const order={venue:'spot',wallet:'spot',symbol:'ETH',side:'buy',type:'limit',price:'2000',quantity:'0.01'}
function stop() {
  const d=newCondition()
  d.mode='stopLoss'
  d.quantity='0.01'
  Object.assign(d.stopLoss,{trigger:'2010',price:'9999',pegMode:'MARKET_PEG',pegRank:'2'})
  return d
}
function make(d,opts={}) {
  return conditionTicket({draft:d,side:'buy',symbol:'ETH',wallet:'spot',last:'2000',...opts})
}

test('trigger pegging records only the authorized fields and reserves from a separate price',()=>{
  const d=stop()
  const t=make(d)
  assert.equal(t.body.kind,'spot_peg_condition')
  assert.deepEqual(t.body.stopLoss,{execution:'limit',...market,trigger:'2010',timeInForce:'GTC'})
  assert.equal(t.reserved,'20.1')
  d.stopLoss.nominal='2040.50'
  const explicit=make(d)
  assert.equal(explicit.body.stopLoss.price,'2040.5')
  assert.equal(explicit.reserved,'20.405')
  for(const policy of ['IOC','FOK']) {
    d.stopLoss.timeInForce=policy
    assert.equal(make(d).body.stopLoss.timeInForce,policy)
    d.stopLoss.pegMode='PRIMARY_PEG'
    assert.throws(()=>make(d))
    d.stopLoss.pegMode='MARKET_PEG'
  }
  d.stopLoss.execution='market'
  assert.throws(()=>make(d))
})
test('a maker uses its admitted price for funds and independently proves the conditional leg',()=>{
  const d=stop()
  d.mode='oco'
  Object.assign(d.takeProfit,{pegMode:'PRIMARY_PEG',pegRank:'1',nominal:'1950'})
  assert.throws(()=>make(d))
  const t=make(d,{makerQuote:bid})
  const ack={id:'plan',state:'armed',asset:'USDT',reserved:'20.1',pegLegs:{takeProfit:{...primary,price:'1950'},stopLoss:market},
    makerPricing:{...bid,submittedPrice:'1950'}}
  assert.ok(matchesMarginCondition(ack,t.body))
  for(const broken of [{reserved:'19.5'},{makerPricing:bid},{pegLegs:{takeProfit:primary}},{makerPricing:{...bid,bookSide:'sell'}}])
    assert.equal(matchesMarginCondition({...ack,...broken},t.body),false)
  const copy=newCondition(t.body)
  assert.equal(copy.takeProfit.nominal,'1950')
  assert.equal(copy.stopLoss.pegRank,'2')
})
test('a pending maker prices on final fill even if the pre-fill parent estimate is below the child minimum',()=>{
  const d=stop()
  d.mode='oco'
  d.quantity='0.003'
  Object.assign(d.takeProfit,{pegMode:'PRIMARY_PEG',pegRank:'101'})
  Object.assign(d.stopLoss,{trigger:'1490',pegMode:'',price:'1800'})
  const follow=followUpTerms({...order,quantity:'0.02',price:'1500'},d,'fixed')
  assert.deepEqual(follow.takeProfit,{execution:'maker',...spotPegTerms('PRIMARY_PEG',101)})
  assert.equal(follow.stopLoss.price,'1800')
})
test('fixed or pegged working orders verify both pending terms and reserved order slots',()=>{
  const pending={sizing:'net',takeProfit:{execution:'maker',...primary},stopLoss:{execution:'limit',trigger:'1900',timeInForce:'GTC',...market}}
  const b={...order,kind:'spot_peg_list',followUp:pending}
  const add={orders:3,algo:1,lists:1}
  const proof={kind:'spot_order_list',revision:'0',wallet:'spot',symbol:'ETH',scope:'spot',immediateClose:false,
    usedBefore:{orders:0,algo:0,lists:0},maximum:{orders:100,algo:20,lists:10},additional:add}
  const result={id:'parent',state:'open',timeInForce:'GTC',remaining:'0.01',filled:'0',orderCapacity:proof,
    followUp:{id:'parent',owner:'buyer',...pending}}
  assert.deepEqual(requestedSlots(b),add)
  assert.ok(quotaAck(b,result))
  assert.ok(matchesTradingAck(b,result,'buyer'))
  assert.equal(matchesTradingAck(b,{...result,followUp:{...result.followUp,takeProfit:null}},'buyer'),false)
  assert.equal(matchesTradingAck(b,result,'other'),false)
  assert.equal(matchesTradingAck(b,{...result,orderCapacity:{...proof,additional:{...add,algo:0}}},'buyer'),false)
  const pegged={...b,...market}
  delete pegged.price
  assert.ok(matchesTradingAck(pegged,{...result,spotPeg:ask},'buyer'))
  assert.equal(matchesTradingAck(pegged,result,'buyer'),false)
})
test('chart accepts only the reference print for maker admission or the winning trigger print for a stop',()=>{
  const d=stop(),t=make(d)
  const price={leg:'stopLoss',atMs:at,fill:'17',reason:'',quote:ask}
  const r={symbol:'ETH',side:'buy',winner:'stopLoss',observedSeq:'17',observedAt:at-1,stopLoss:t.body.stopLoss,executionPricing:price}
  assert.equal(conditionSample(r),price)
  for(const change of [{winner:'takeProfit'},{observedSeq:'16'},{observedAt:at+1},{side:'sell'},{symbol:'BTC'}])
    assert.equal(conditionSample({...r,...change}),null)
  const missing={...price,quote:null,reason:'可用盘口只有 1 档'}
  assert.equal(conditionSample({...r,executionPricing:missing}),missing)
  assert.equal(conditionSample({...r,executionPricing:{...missing,reason:''}}),null)
  const m={leg:'takeProfit',atMs:at,fill:'10',quote:bid,reason:''}
  assert.equal(conditionSample({...r,referenceAt:at-100,referenceSeq:'10',takeProfit:{execution:'maker',...primary},executionPricing:m}),m)
})
test('reducing an armed order uses the registered reserve price even without a nominal limit',()=>{
  const r={id:'plan',symbol:'ETH',side:'buy',wallet:'spot',state:'armed',asset:'USDT',quantity:'0.1',
    stopLoss:{execution:'limit',...market,price:null,trigger:'2010',reservePrice:'2010'},
    reductionTerms:{state:'armed',quantity:'0.1',remaining:'0.1',filled:'0',prevented:'0',orderId:null,orderReserve:'0',conditionReserve:'201'}}
  assert.equal(reductionPreview(r,'0.05').released,'100.5')
})
