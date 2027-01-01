import test from 'node:test'
import assert from 'node:assert/strict'
import {authorizeSlots,immediateClose,quotaAck,quotaPath,readQuotaPage,requestedSlots,validQuotaReceipt,validQuotaRule} from '../utils/orderLimits.js'

const counts=(orders,algo=0,lists=0)=>({orders,algo,lists})
const body={kind:'order',venue:'spot',wallet:'spot',symbol:'ETH',type:'limit',side:'buy',orderLimitRevision:'17'}
function page(used=counts(2,1),maximum=counts(4,2,2)){
  return {owner:'buyer',wallet:'spot',symbol:'ETH',atMs:123,rule:{scope:'spot',symbol:'ETH',revision:'17',maximum},used,
    available:Object.fromEntries(Object.entries(maximum).map(([key,n])=>[key,Math.max(0,n-used[key])]))}
}
function proof(order,p){
  return {wallet:p.wallet,...p.rule,usedBefore:p.used,kind:order.kind,additional:requestedSlots(order),immediateClose:immediateClose(order)}
}
test('private limits bind identity, wallet, trading pair, revision and arithmetic',()=>{
  const p=page()
  assert.equal(readQuotaPage(p,'buyer','spot','ETH'),p)
  for(const args of [['other','spot','ETH'],['buyer','margin:ETH','ETH'],['buyer','spot','BTC']])
    assert.throws(()=>readQuotaPage(p,...args))
  for(const changes of [{available:counts(4,1,2)},{used:counts(1,2)},{atMs:'123'},{rule:{...p.rule,revision:'01'}}])
    assert.throws(()=>readQuotaPage({...p,...changes},'buyer','spot','ETH'))
  assert.equal(validQuotaRule({...p.rule,symbol:'UNKNOWN'},'spot','UNKNOWN'),false)
  assert.equal(quotaPath('margin:ETH','ETH'),'/orders/limits?wallet=margin%3AETH&symbol=ETH')
})
test('OTOCO and attached futures protection price every leg at placement',()=>{
  const bracket={...body,kind:'spot_order_list',followUp:{takeProfit:{execution:'maker'},stopLoss:{execution:'limit'}}}
  assert.deepEqual(requestedSlots(bracket),counts(3,1,1))
  assert.throws(()=>authorizeSlots(bracket,page()),/活动委托/)
  assert.deepEqual(authorizeSlots(bracket,page(counts(1,1))),counts(3,1,1))
  bracket.followUp.takeProfit.execution='market'
  assert.deepEqual(requestedSlots(bracket),counts(3,2,1))
  assert.throws(()=>authorizeSlots(bracket,page(counts(1,1))),/条件委托/)
  assert.deepEqual(requestedSlots({...bracket,followUp:{stopLoss:{}}}),counts(2,1,1))
  assert.deepEqual(requestedSlots({...body,kind:'perp_entry_order',entryExit:{stopLoss:'99',takeProfit:'101'}}),counts(3,2))
  assert.deepEqual(requestedSlots({...body,kind:'perp_conditional'}),counts(1,1))
})
test('only immediately executable reduce-only futures tickets are exempt',()=>{
  const close={...body,venue:'perp',intent:'close'}
  for(const terms of [{type:'market'},{timeInForce:'IOC'},{timeInForce:'FOK'}]){
    const ticket={...close,...terms}
    assert.equal(immediateClose(ticket),true)
    assert.deepEqual(authorizeSlots(ticket,page(counts(8,5,2))),counts(0))
    assert.equal(immediateClose({...ticket,intent:'open'}),false)
    assert.equal(immediateClose({...ticket,venue:'spot'}),false)
  }
  for(const timeInForce of ['GTC','GTD','GTX'])assert.equal(immediateClose({...close,timeInForce}),false)
})
test('a lower published ceiling floors available slots and preserves original proof',()=>{
  const original=proof(body,page()),updated=page(counts(5,3,2),counts(2,1,1))
  updated.rule.revision='18'
  assert.deepEqual(readQuotaPage(updated,'buyer','spot','ETH').available,counts(0))
  assert.throws(()=>authorizeSlots(body,updated),/当前可用 0/)
  assert.equal(quotaAck(body,{orderCapacity:original}),true)
  assert.equal(quotaAck({...body,orderLimitRevision:'18'},{orderCapacity:original}),false)
})
test('receipts bind cost, market and version and retain legacy unversioned submissions',()=>{
  const r=proof(body,page())
  const {orderLimitRevision:_,...legacy}=body
  assert.equal(quotaAck(legacy,{}),true)
  assert.equal(quotaAck(body,{}),false)
  for(const changes of [{symbol:'BTC'},{wallet:'margin:ETH'},{usedBefore:counts(1,3)},{additional:counts(0)},
    {additional:counts(3)},{kind:'position_exit'},{immediateClose:true},{revision:'-1'}])
    assert.equal(quotaAck(body,{orderCapacity:{...r,...changes}}),false)
  const isolated={...r,scope:'margin',wallet:'margin:ETH'}
  assert.equal(quotaAck({...body,wallet:'margin'},{orderCapacity:isolated}),true)
  assert.equal(validQuotaReceipt(isolated,'margin:BTC','BTC'),false)
})
