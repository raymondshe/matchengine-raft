import test from 'node:test'
import assert from 'node:assert/strict'
import { validDelivery } from '../utils/spotDelivery.js'

const expected={owner:'owner',order:'order',fill:'9007199254740993'}
const change=(seq,kind,asset,freeDelta,heldDelta,freeBefore,freeAfter,heldBefore,heldAfter)=>({
  seq,kind,asset,freeDelta,heldDelta,balance:{freeBefore,freeAfter,heldBefore,heldAfter}
})
function filled() {
  return {...expected,evidence:'posted',side:'buy',symbol:'ETH',wallet:'margin:ETH',role:'taker',precision:'ms',atMs:1800000000123,
    price:'1900',quantity:'0.1',quoteAmount:'190',repaymentComplete:true,
    incoming:{asset:'ETH',gross:'0.1',fee:'0.0001',net:'0.0999',repaid:'0',available:'0.0999'},
    outgoing:{asset:'USDT',spent:'190',fromHeld:'200',released:'10',repaid:'10',available:'0'},
    movements:[change('9907199254740993','买入成交扣款','USDT','10','-200','1','11','200','0'),
      change('9907199254740994','买入成交交割','ETH','0.1','0','0','0.1','0','0'),
      change('9907199254740995','成交手续费','ETH','-0.0001','0','0.1','0.0999','0','0'),
      change('9907199254740996','逐仓还款','USDT','-10','0','11','1','0','0')],
    repayments:[{event:'17',movement:'9907199254740996',source:'price_improvement',asset:'USDT',amount:'10',principal:'9.99',interest:'0.01'}]}
}
test('OPO wallet evidence separates fee from existing free balance and received asset',()=>{
  for(const fromBalance of [false,true]){
    const r=filled(), locked=fromBalance?'0.1':'0.0999'
    r.wallet='spot';r.repayments=[];r.outgoing.repaid='0';r.outgoing.available='10';r.incoming.available='0'
    r.movements=r.movements.slice(0,3)
    if(fromBalance){
      r.movements[1].balance.freeBefore='1';r.movements[1].balance.freeAfter='1.1'
      r.movements[2].balance.freeBefore='1.1';r.movements[2].balance.freeAfter='1.0999'
    }
    r.proceeds={locked,feeFromBalance:fromBalance?'0.0001':'0',feeFromProceeds:fromBalance?'0':'0.0001',movement:'42'}
    r.movements.push(change('42','组合委托锁定成交所得','ETH','-'+locked,locked,fromBalance?'1.0999':'0.0999',fromBalance?'0.9999':'0','0',locked))
    assert(validDelivery(r,{...expected,movement:'42'}))
    assert(!validDelivery({...r,proceeds:{...r.proceeds,movement:'41'}},expected))
    assert(!validDelivery({...r,incoming:{...r.incoming,available:locked}},expected))
    assert(!validDelivery({...r,proceeds:null},expected))
  }
})
test('links all owned movements without rounding large sequence numbers',()=>{
  const r=filled()
  assert(validDelivery(r,expected))
  for(const m of r.movements)assert(validDelivery(r,{owner:'owner',movement:m.seq}))
  assert(!validDelivery(r,{...expected,movement:'9907199254740999'}))
  assert(!validDelivery(r,{...expected,owner:'counterparty'}))
})
test('verifies the price improvement, fee, before/after balances and interest independently',()=>{
  for(const mutate of [
    r=>r.incoming.net='0.1',r=>r.incoming.available='0.1',r=>r.quoteAmount='191',r=>r.outgoing.fromHeld='190',
    r=>r.repayments[0].interest='0.02',r=>r.repayments[0].source='fill',
    r=>r.movements[0].balance.heldBefore='190',r=>r.movements[1].balance=undefined,
    r=>r.movements[2].asset='USDT',r=>r.movements.pop(),r=>r.movements.push(r.movements[0]),
    r=>r.repayments.push(r.repayments[0]),r=>r.fill=Number(r.fill)]) {
    const r=filled();mutate(r);assert.equal(validDelivery(r,expected),false)
  }
})
test('legacy receipts distinguish verified trade money, incomplete debt history and absent source journals',()=>{
  const r=filled()
  r.evidence='feeJournal';r.repaymentComplete=false;r.incoming.available=null;r.outgoing.available=null
  assert(validDelivery(r,expected))
  r.outgoing.available='0'
  assert(!validDelivery(r,expected))
  r.evidence='legacyUnlinked';r.movements=[];r.repayments=[];delete r.incoming;delete r.outgoing
  assert(validDelivery(r,expected))
  assert(!validDelivery(r,{...expected,movement:'12'}))
  r.price='0'; r.quoteAmount='0'
  assert(!validDelivery(r,expected))
})
test('validates zero fee sell receipts and a fee consuming the entire incoming asset',()=>{
  const r=filled();r.side='sell';r.role='maker';r.wallet='spot';r.repayments=[]
  r.incoming={asset:'USDT',gross:'190',fee:'0',net:'190',repaid:'0',available:'190'}
  r.outgoing={asset:'ETH',spent:'0.1',fromHeld:'0.1',released:'0',repaid:'0',available:'0'}
  r.movements=[change('1','卖出成交交割','ETH','0','-0.1','1','1','0.1','0'),change('2','卖出成交到账','USDT','190','0','0','190','0','0')]
  assert(validDelivery(r,expected))
  r.incoming.fee='190';r.incoming.net='0';r.incoming.available='0'
  r.movements.push(change('3','成交手续费','USDT','-190','0','190','0','0','0'))
  assert(validDelivery(r,expected))
})

test('逐仓先收原币，随后从现货扣 BNB 并返还原逐仓，两个流水均可回查',()=>{
  const r=filled()
  r.incoming.afterRefundAvailable='0.1'
  r.bnbDiscount={state:'applied',reason:'',standardAsset:'ETH',standard:'0.0001',quotedBnb:'0.000375',discountPercent:25,
    wallet:'spot',assetRate:'2000',bnbRate:'400',rateBasis:'USDT',assetObservedMs:r.atMs-1000,bnbObservedMs:r.atMs-900,
    atMs:r.atMs,settledMs:r.atMs+800,preference:'7',paymentMovement:'97',refundMovement:'98'}
  r.bnbMovements=[
    {...change('97','BNB抵扣成交手续费','BNB','-0.000375','0','1','0.999625','0','0'),wallet:'spot'},
    {...change('98','逐仓返还成交手续费','ETH','0.0001','0','0','0.0001','0','0'),wallet:'margin:ETH'}]
  for (const movement of ['97','98']) assert(validDelivery(r,{...expected,movement}))
  for(const mutate of [
    x=>x.bnbMovements[1].wallet='spot', x=>x.bnbDiscount.bnbRate='450', x=>x.incoming.afterRefundAvailable='0.0999',
    x=>x.bnbMovements.pop(), x=>x.bnbDiscount.paymentMovement='98',
    x=>x.bnbMovements[0].balance.freeAfter='1',x=>x.bnbDiscount.standard='0.00005'
  ]){const copy=structuredClone(r);mutate(copy);assert.equal(validDelivery(copy,expected),false)}
})
